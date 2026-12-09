//! The host's side of notification delivery, end to end against a gateway double.
//!
//! Nothing here reaches a real gateway, a real provider or a real external destination. Section 16
//! is about what a host does before and after one of those answers, and a double is what makes
//! each answer reachable: a provider that queued it, one that refused the token, one that has not
//! answered at all.
//!
//! The rows these tests close are named in each test's own comment.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

mod net_support;
mod organisation_support;

use kr_controller::push::DeliveryModule;
use kr_controller::push::credentials::{CredentialRenewal, HeldCredentials};
use kr_controller::service::net::devices::DeviceRecord;
use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_delivery::destination::{
    DeliveryRule, Destination, DestinationId, DestinationKind, DestinationRecord,
    ExternalDestination, Idempotency, PreviewKeys, PushDestination,
};
use kr_delivery::external::{ExternalMessage, ExternalOutcome, ExternalSender};
use kr_delivery::journal::{DeliveryState, EventSource};
use kr_delivery::producer::{
    Audience, DEFAULT_NOTIFICATION_LIFETIME_MS, Notice, RecipientAuthority, RecipientScope,
};
use kr_delivery::push::{DeliveryStatus, PushSender, SendOutcome, SenderCredentials, StatusAnswer};
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
use kr_protocol::grant::{EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{
    AuthorityRevision, BuildId, DeviceId, DeviceKeyRevision, GrantId, InstallationId,
    NotificationId, PushSenderRecordId, SessionId,
};
use kr_protocol::pairing::{DeviceName, DevicePlatform};
use kr_protocol::push::{
    PushAlert, PushDeliveryAck, PushDeliveryCredential, PushDeliveryRequest, PushDeliveryState,
    PushUrgency,
};
use kr_protocol::scalars::{
    AuthorisationKey, CanonicalSet, EndpointKey, NotificationPreviewKey, Nullable, SecretBytes32,
    TimestampMs, Uuid,
};
use kr_worker::history_filter::ViewerScope;

const NOW: u64 = 1_700_000_000_000;

/// A gateway that answers whatever it was told to, and remembers what it was asked.
///
/// A scripted decision is about the notification the double is asked about, which is what an
/// honest gateway answers. An answer about another notification is exercised through the status
/// adapter's own transport instead.
#[derive(Debug)]
struct GatewayDouble {
    answers: Mutex<Vec<SendOutcome>>,
    sent: Mutex<Vec<PushDeliveryRequest>>,
    questions: Mutex<u64>,
}

impl GatewayDouble {
    fn answering(answers: Vec<SendOutcome>) -> Self {
        Self {
            answers: Mutex::new(answers),
            sent: Mutex::new(Vec::new()),
            questions: Mutex::new(0),
        }
    }

    fn queued() -> Self {
        Self::answering(Vec::new())
    }

    fn next(&self, request: &PushDeliveryRequest) -> SendOutcome {
        self.sent
            .lock()
            .expect("the double is not poisoned")
            .push(request.clone());
        let mut answers = self.answers.lock().expect("the double is not poisoned");
        if answers.is_empty() {
            return SendOutcome::Decided(Box::new(PushDeliveryAck {
                decided_at_ms: TimestampMs::new(NOW),
                notification_id: request.notification_id,
                state: PushDeliveryState::Queued,
                suppression: Nullable::null(),
            }));
        }
        about(answers.remove(0), request.notification_id)
    }

    fn sent(&self) -> Vec<PushDeliveryRequest> {
        self.sent
            .lock()
            .expect("the double is not poisoned")
            .clone()
    }

    /// How many status questions were put, rather than deliveries presented as new work.
    fn questions(&self) -> u64 {
        *self.questions.lock().expect("the double is not poisoned")
    }
}

impl PushSender for GatewayDouble {
    fn send(
        &self,
        _credential: &PushDeliveryCredential,
        request: &PushDeliveryRequest,
    ) -> SendOutcome {
        self.next(request)
    }
}

/// The status route, which answers from what the double recorded and never delivers anything.
///
/// It draws from the same queue of answers as the delivery route, so a test writes one script for
/// a notification whatever question happens to be put about it, and it records nothing in `sent`:
/// asking is not sending, and a test that could not tell them apart would prove nothing.
impl DeliveryStatus for GatewayDouble {
    fn status(
        &self,
        _credential: &PushDeliveryCredential,
        notification_id: NotificationId,
    ) -> StatusAnswer {
        *self.questions.lock().expect("the double is not poisoned") += 1;
        let answer = {
            let mut answers = self.answers.lock().expect("the double is not poisoned");
            if answers.is_empty() {
                None
            } else {
                Some(answers.remove(0))
            }
        };
        match answer.map(|answer| about(answer, notification_id)) {
            Some(SendOutcome::Decided(ack)) => StatusAnswer::Recorded(ack),
            Some(
                SendOutcome::NotDispatched { detail }
                | SendOutcome::Unknown { detail }
                | SendOutcome::Forbidden { detail },
            ) => StatusAnswer::Unanswered { detail },
            // The unscripted answer is the one the delivery route gives: the provider took it.
            None => StatusAnswer::Recorded(Box::new(PushDeliveryAck {
                decided_at_ms: TimestampMs::new(NOW),
                notification_id,
                state: PushDeliveryState::Queued,
                suppression: Nullable::null(),
            })),
        }
    }
}

/// Makes a scripted decision one about the notification that was asked about.
fn about(answer: SendOutcome, notification_id: NotificationId) -> SendOutcome {
    match answer {
        SendOutcome::Decided(mut ack) => {
            ack.notification_id = notification_id;
            SendOutcome::Decided(ack)
        }
        other => other,
    }
}

/// A gateway that answers no status question, which is what an unreachable one does.
#[derive(Debug)]
struct SilentStatus;

impl DeliveryStatus for SilentStatus {
    fn status(
        &self,
        _credential: &PushDeliveryCredential,
        _notification_id: NotificationId,
    ) -> StatusAnswer {
        StatusAnswer::Unanswered {
            detail: "the gateway did not answer".to_owned(),
        }
    }
}

/// An external destination that answers whatever it was told to.
#[derive(Debug)]
struct ExternalDouble {
    answers: Mutex<Vec<ExternalOutcome>>,
    sent: Mutex<Vec<ExternalMessage>>,
    endpoints: Mutex<Vec<String>>,
}

impl ExternalDouble {
    fn answering(answers: Vec<ExternalOutcome>) -> Self {
        Self {
            answers: Mutex::new(answers),
            sent: Mutex::new(Vec::new()),
            endpoints: Mutex::new(Vec::new()),
        }
    }

    fn sent(&self) -> Vec<ExternalMessage> {
        self.sent
            .lock()
            .expect("the double is not poisoned")
            .clone()
    }
}

impl ExternalDouble {
    /// The addresses this double was asked to send to, in order.
    fn endpoints(&self) -> Vec<String> {
        self.endpoints
            .lock()
            .expect("the double is not poisoned")
            .clone()
    }
}

impl ExternalSender for ExternalDouble {
    fn send(
        &self,
        destination: &ExternalDestination,
        _credential: Option<&kr_protocol::delivery::DestinationSecret>,
        message: &ExternalMessage,
    ) -> ExternalOutcome {
        self.endpoints
            .lock()
            .expect("the double is not poisoned")
            .push(destination.endpoint.clone());
        self.sent
            .lock()
            .expect("the double is not poisoned")
            .push(message.clone());
        let mut answers = self.answers.lock().expect("the double is not poisoned");
        if answers.is_empty() {
            return ExternalOutcome::Delivered;
        }
        answers.remove(0)
    }
}

/// A credential store whose renewal succeeds, which is what a host with a reachable gateway has.
#[derive(Debug)]
struct RenewingCredentials {
    held: PushDeliveryCredential,
    renewed: PushDeliveryCredential,
}

impl SenderCredentials for RenewingCredentials {
    fn current(&self, _sender_record_id: PushSenderRecordId) -> Option<PushDeliveryCredential> {
        Some(self.held.clone())
    }

    fn renew(
        &self,
        _held: &PushDeliveryCredential,
    ) -> Result<PushDeliveryCredential, kr_delivery::DeliveryError> {
        Ok(self.renewed.clone())
    }
}

/// One exchange a recording transport was asked to make.
#[derive(Clone, Debug)]
struct Asked {
    url: String,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

/// A transport that answers each exchange from a script and records what it was asked, which is
/// how a test sees exactly what an adapter put on the wire.
#[derive(Debug, Default)]
struct RecordingHttp {
    answers: Mutex<Vec<Scripted>>,
    asked: Mutex<Vec<Asked>>,
}

/// What a recording transport does with one exchange: answer it, or fail it with the class of
/// failure the managed transport reports.
type Scripted = Result<(u16, Vec<u8>), kr_protocol::error::ErrorCode>;

impl RecordingHttp {
    fn answering(answers: Vec<(u16, Vec<u8>)>) -> Self {
        Self::scripted(answers.into_iter().map(Ok).collect())
    }

    fn scripted(answers: Vec<Scripted>) -> Self {
        Self {
            answers: Mutex::new(answers),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked
            .lock()
            .expect("the recorder is not poisoned")
            .clone()
    }
}

impl kr_client::services::ServiceHttp for RecordingHttp {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [kr_client::services::ServiceHeader<'a>],
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::ServiceHttpAnswer> {
        self.asked
            .lock()
            .expect("the recorder is not poisoned")
            .push(Asked {
                url: url.to_owned(),
                body: body.to_vec(),
                headers: headers
                    .iter()
                    .map(|header| (header.name.to_owned(), header.value.to_owned()))
                    .collect(),
            });
        let answer = {
            let mut answers = self.answers.lock().expect("the recorder is not poisoned");
            (!answers.is_empty()).then(|| answers.remove(0))
        };
        Box::pin(async move {
            let (status, body) = answer
                .ok_or(kr_client::ClientError::ConnectionEnded)?
                .map_err(|code| {
                    kr_client::ClientError::Host(kr_protocol::error::ProtocolError::new(
                        code,
                        "the scripted failure",
                    ))
                })?;
            Ok(kr_client::services::ServiceHttpAnswer { status, body })
        })
    }
}

/// Every origin reached through one transport, which is how a test sees everything that left.
#[derive(Debug)]
struct OneTransport(Arc<dyn kr_client::services::ServiceHttp>);

impl kr_controller::push::transport::DeliveryTransports for OneTransport {
    fn to(
        &self,
        _origin: &kr_protocol::service::GatewayOrigin,
    ) -> Result<Arc<dyn kr_client::services::ServiceHttp>, String> {
        Ok(Arc::clone(&self.0))
    }

    fn outbound(&self) -> kr_controller::config::Outbound {
        kr_controller::config::Outbound::Direct
    }
}

/// The gateway's envelope around one recorded decision.
fn recorded(notification_id: NotificationId, state: PushDeliveryState) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "ok": true,
        "data": PushDeliveryAck {
            decided_at_ms: TimestampMs::new(NOW),
            notification_id,
            state,
            suppression: Nullable::null(),
        },
    }))
    .expect("an envelope")
}

/// A renewal that records what it was asked to renew and never reaches a gateway.
#[derive(Debug, Default)]
struct UnreachableRenewal {
    asked: Mutex<Vec<PushSenderRecordId>>,
}

impl UnreachableRenewal {
    fn asked(&self) -> Vec<PushSenderRecordId> {
        self.asked
            .lock()
            .expect("the double is not poisoned")
            .clone()
    }
}

impl CredentialRenewal for UnreachableRenewal {
    fn renew(&self, held: &PushDeliveryCredential) -> Result<PushDeliveryCredential, String> {
        self.asked
            .lock()
            .expect("the double is not poisoned")
            .push(held.sender_record_id);
        Err("the gateway could not be reached".to_owned())
    }
}

/// A credential store whose renewal fails a set number of times and then succeeds, which is what
/// a host sees while the gateway is briefly out of reach.
#[derive(Debug)]
struct FlakyRenewal {
    held: PushDeliveryCredential,
    renewed: PushDeliveryCredential,
    failures_left: Mutex<u32>,
}

impl SenderCredentials for FlakyRenewal {
    fn current(&self, _sender_record_id: PushSenderRecordId) -> Option<PushDeliveryCredential> {
        Some(self.held.clone())
    }

    fn renew(
        &self,
        _held: &PushDeliveryCredential,
    ) -> Result<PushDeliveryCredential, kr_delivery::DeliveryError> {
        let mut failures_left = self
            .failures_left
            .lock()
            .expect("the double is not poisoned");
        if *failures_left > 0 {
            *failures_left -= 1;
            return Err(kr_delivery::DeliveryError::Source(
                "the gateway could not be reached".to_owned(),
            ));
        }
        Ok(self.renewed.clone())
    }
}

/// Every grant the tests need, and no more.
#[derive(Debug)]
struct Granted(BTreeSet<SessionId>);

impl Granted {
    /// The scope these tests ask about: the owner's, over the sessions named, or over every session
    /// when none is.
    fn scope(&self) -> RecipientScope {
        RecipientScope {
            viewer: ViewerScope::owner(),
            sessions: if self.0.is_empty() {
                SessionSelector::Any
            } else {
                SessionSelector::These {
                    session_ids: self.0.iter().copied().collect(),
                }
            },
            rights: [
                kr_protocol::rights::ActionRight::SessionView,
                kr_protocol::rights::ActionRight::AutomationManage,
                kr_protocol::rights::ActionRight::HostManage,
            ]
            .into_iter()
            .collect(),
            grant_id: GrantId::new(uuid(9)),
            recipient: DeviceId::new(uuid(10)),
            history_from_ms: 0,
        }
    }
}

impl RecipientAuthority for Granted {
    fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
        Some(self.scope())
    }

    fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
        Some(self.scope())
    }
}

fn uuid(byte: u8) -> Uuid {
    Uuid::from_bytes([byte; 16])
}

fn session() -> SessionId {
    SessionId::new(uuid(1))
}

/// The gateway the daemon delivers through: the official one, which every host allows.
const GATEWAY: &str = kr_controller::push::OFFICIAL_GATEWAY_ORIGIN;

fn credential(expires_at_ms: u64) -> PushDeliveryCredential {
    PushDeliveryCredential {
        expires_at_ms: TimestampMs::new(expires_at_ms),
        gateway_origin: kr_protocol::service::GatewayOrigin::new(GATEWAY).expect("an origin"),
        installation_id: InstallationId::new(uuid(2)),
        issued_at_ms: TimestampMs::new(NOW - 1_000),
        revision: kr_protocol::ids::PushSenderRevision::new(1),
        secret: SecretBytes32::from_bytes([9; 32]),
        sender_record_id: PushSenderRecordId::new(uuid(3)),
    }
}

/// Where a test keeps external destinations' credentials: in memory, never in the person's own
/// credential store.
fn secrets() -> kr_controller::push::secrets::DestinationSecrets {
    kr_controller::push::secrets::DestinationSecrets::new(
        Arc::new(kr_crypto::store::MemoryStore::new()),
        kr_protocol::ids::EnvironmentId::new(uuid(0xee)),
    )
}

struct Environment {
    module: DeliveryModule,
    device_preview: kr_crypto::keys::NotificationPreviewKeyPair,
    /// The journal's directory, on the internal disk, kept alive for as long as the module is.
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
}

/// Opens a delivery module on the internal disk, which is where a test's runtime state belongs.
fn environment() -> Environment {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("delivery.sqlite3");
    let module = DeliveryModule::open_at(
        &path,
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    Environment {
        module,
        device_preview: kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        _directory: directory,
        path,
    }
}

fn push_destination(environment: &Environment, previews_enabled: bool) -> DestinationRecord {
    DestinationRecord {
        id: DestinationId::new("phone").expect("an identifier"),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(2)),
            sender_record_id: PushSenderRecordId::new(uuid(3)),
            preview_keys: PreviewKeys::only(*environment.device_preview.public(), 1),
            previews_enabled,
            mailbox_key: Some(
                *kr_crypto::keys::StoredEnvelopeKeyPair::generate()
                    .expect("a keypair")
                    .public(),
            ),
        })),
        rule: Some(DeliveryRule {
            name: "anything that wants a person".to_owned(),
            grant_id: None,
        }),
        enabled: true,
        configured_at_ms: TimestampMs::new(NOW),
    }
}

fn webhook(idempotency: Idempotency) -> DestinationRecord {
    DestinationRecord {
        id: DestinationId::new("hook").expect("an identifier"),
        destination: Destination::External(ExternalDestination {
            kind: DestinationKind::Webhook,
            endpoint: "https://example.invalid/hook".to_owned(),
            idempotency,
            credential: None,
        }),
        rule: Some(DeliveryRule {
            name: "on a failed command".to_owned(),
            grant_id: None,
        }),
        enabled: true,
        configured_at_ms: TimestampMs::new(NOW),
    }
}

fn notice(number: u64, summary: &str) -> Notice {
    Notice {
        event: kr_delivery::journal::EventKey::announcement(
            Some(session()),
            "attention.pending_approval/~abcdef",
            number,
        ),
        alert: PushAlert::ApprovalWaiting,
        urgency: PushUrgency::Attention,
        rule: "attention.pending_approval".to_owned(),
        summary: summary.to_owned(),
        session_id: Some(session()),
        environment_id: None,
        observed_at_ms: TimestampMs::new(NOW),
        collapse_group: "a-session/attention.pending_approval".to_owned(),
        expires_at_ms: TimestampMs::new(NOW + DEFAULT_NOTIFICATION_LIFETIME_MS),
        audience: Audience::Sessions {
            sessions: vec![session()],
            at_ms: NOW,
        },
        signal: None,
    }
}

fn take_and_produce(
    environment: &Environment,
    notice: &Notice,
    destinations: &[DestinationRecord],
    number: u64,
) -> kr_delivery::producer::Produced {
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(number).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], number, NOW)
                .expect("a page");
            Ok(producer
                .produce(notice, destinations, &Granted(BTreeSet::new()), &[], NOW)
                .expect("a decision"))
        })
        .expect("the producer")
}

/// A clock stopped at one instant, which is what makes a pass reproducible.
const fn at(now_ms: u64) -> impl Fn() -> u64 {
    move || now_ms
}

/// A clock that moves on after its first reading, which is what a pass that blocked looks like.
fn ticking(first: u64, rest: u64) -> impl Fn() -> u64 {
    let readings = std::sync::atomic::AtomicUsize::new(0);
    move || {
        if readings.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            first
        } else {
            rest
        }
    }
}

/// Claims the first delivery the outbox offers, the way a pass does.
fn claim_first(environment: &Environment, now_ms: u64) -> kr_delivery::journal::ClaimedDelivery {
    environment
        .module
        .with(|producer| {
            let selected = producer.journal().due(now_ms, 1).expect("a read");
            let notification_id = selected
                .first()
                .expect("the outbox is offering one")
                .notification_id;
            match producer
                .journal_mut()
                .claim(notification_id, now_ms)
                .expect("a claim")
            {
                kr_delivery::journal::Claim::Taken(claimed) => Ok(*claimed),
                other => panic!("the delivery was not claimable: {other:?}"),
            }
        })
        .expect("a claim")
}

fn held(expires_at_ms: u64) -> HeldCredentials {
    let credentials = HeldCredentials::new();
    credentials.hold(credential(expires_at_ms));
    credentials
}

/// KR-REQ-16.12: the host writes the underlying event first, and the store is what proves it.
#[test]
fn a_notification_cannot_exist_without_the_event_it_was_produced_from() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "an approval is waiting");

    let produced = environment.module.with(|producer| {
        Ok(producer.produce(
            &notice,
            std::slice::from_ref(&destination),
            &Granted(BTreeSet::new()),
            &[],
            NOW,
        ))
    });
    assert!(
        produced.expect("the producer").is_err(),
        "nothing is produced beside an event this journal has not taken"
    );
    environment
        .module
        .with(|producer| {
            assert!(producer.journal().deliveries().expect("a read").is_empty());
            Ok(())
        })
        .expect("a read");

    take_and_produce(&environment, &notice, std::slice::from_ref(&destination), 1);
    environment
        .module
        .with(|producer| {
            let records = producer.journal().deliveries().expect("a read");
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].event, notice.event);
            Ok(())
        })
        .expect("a read");
}

/// What the attention store says where a push that an agent's signal caused is to leave: the items
/// named still stand, as the occurrence first seen at `NOW`.
#[derive(Debug)]
struct StillWaiting(BTreeSet<String>);

impl kr_delivery::signal_limits::SignalStanding for StillWaiting {
    fn still_waits(&self, item: &str, first_seen_ms: u64) -> bool {
        first_seen_ms == NOW && self.0.contains(item)
    }
}

/// The notice of a waiting agent of one session, as the attention store announces it, first seen at
/// `NOW`.
fn waiting_notice(number: u64, item: &str, of: SessionId) -> Notice {
    waiting_notice_seen_at(number, item, of, NOW)
}

/// The notice of a waiting agent of one session whose item was first seen at `first_seen_ms`.
fn waiting_notice_seen_at(number: u64, item: &str, of: SessionId, first_seen_ms: u64) -> Notice {
    Notice {
        event: kr_delivery::journal::EventKey::announcement(Some(of), item, number),
        alert: PushAlert::SessionNeedsAttention,
        rule: "attention.agent_waiting".to_owned(),
        session_id: Some(of),
        collapse_group: "a-session/attention.agent_waiting/signal".to_owned(),
        audience: Audience::Sessions {
            sessions: vec![of],
            at_ms: first_seen_ms,
        },
        signal: Some(kr_delivery::signal_limits::SignalPush {
            item: item.to_owned(),
            session: of,
            first_seen_ms,
            class: kr_delivery::signal_limits::Class::Waiting,
        }),
        ..notice(number, "Claude Code")
    }
}

/// One pass of the outbox at `NOW`, every send answered as queued. Returns the gateway that saw
/// what left.
fn one_pass(environment: &Environment) -> GatewayDouble {
    one_pass_holding(environment, &held(NOW + 30 * 24 * 60 * 60 * 1000))
}

/// The same, delivering under the credentials that the caller holds.
fn one_pass_holding(environment: &Environment, credentials: &HeldCredentials) -> GatewayDouble {
    let gateway = GatewayDouble::queued();
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            credentials,
            &external,
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    gateway
}

/// How a notice's delivery stands, and what its record says.
fn standing_of(
    environment: &Environment,
    event: &kr_delivery::journal::EventKey,
) -> (DeliveryState, String) {
    environment
        .module
        .with(|producer| {
            let records = producer.journal().deliveries_for(event).expect("a read");
            assert_eq!(records.len(), 1, "one delivery for the one phone");
            Ok((
                records[0].state,
                records[0].detail.clone().unwrap_or_default(),
            ))
        })
        .expect("the producer")
}

/// A session's pushes for a waiting agent are limited where they leave, for the session and not for
/// the item: six waits of one session, decided and queued before any transport took them, go out
/// as three pushes in one pass and the other three are dropped unsent. The pushes counted are the
/// ones the gateway saw.
#[test]
fn six_queued_waits_of_one_session_leave_as_three_pushes() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    assert!(
        environment
            .module
            .attach_standing(Arc::new(StillWaiting(BTreeSet::from([
                "wait-item".to_owned()
            ]))))
    );
    let waits: Vec<Notice> = (1..=6)
        .map(|number| waiting_notice(number, "wait-item", session()))
        .collect();
    for (index, wait) in waits.iter().enumerate() {
        let number = u64::try_from(index).expect("a small index") + 1;
        // Each wait is decided in a pass of its own, so that the session's cap is met where the
        // pushes leave and not where they are produced.
        environment
            .module
            .observe_steady(NOW)
            .expect("a pass begins");
        take_and_produce(
            &environment,
            wait,
            std::slice::from_ref(&destination),
            number,
        );
    }
    let gateway = one_pass(&environment);
    let limit = kr_delivery::signal_limits::SHORT_LIMIT;
    assert_eq!(
        gateway.sent().len(),
        limit,
        "the session's pushes that leave are the limit and no more"
    );
    let dropped = waits
        .iter()
        .filter(|wait| standing_of(&environment, &wait.event).0 == DeliveryState::Cancelled)
        .count();
    assert_eq!(dropped, waits.len() - limit, "the rest are dropped unsent");
}

/// A push that an agent's signal caused is asked about again where it leaves. A wait that no
/// longer stands is dropped unsent and says so, a wait of another session that stands leaves, and
/// an approval is no signal's push and leaves whatever the store says.
#[test]
fn a_push_for_a_wait_that_no_longer_stands_is_dropped_where_it_would_leave() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    assert!(
        environment
            .module
            .attach_standing(Arc::new(StillWaiting(BTreeSet::from([
                "still-there".to_owned()
            ]))))
    );
    let other = SessionId::new(uuid(77));
    let dismissed = waiting_notice(1, "cleared-since", session());
    let standing = waiting_notice(2, "still-there", other);
    let approval = notice(3, "an approval is waiting");
    for (number, one) in [(1, &dismissed), (2, &standing), (3, &approval)] {
        take_and_produce(
            &environment,
            one,
            std::slice::from_ref(&destination),
            number,
        );
    }
    let gateway = one_pass(&environment);
    assert_eq!(
        gateway.sent().len(),
        2,
        "the wait that stands and the approval leave, and the dismissed wait does not"
    );
    let (state, detail) = standing_of(&environment, &dismissed.event);
    assert_eq!(state, DeliveryState::Cancelled);
    assert!(
        detail.contains("no longer stands"),
        "the record says why: {detail}"
    );
    assert_eq!(
        standing_of(&environment, &standing.event).0,
        DeliveryState::Accepted
    );
    assert_eq!(
        standing_of(&environment, &approval.event).0,
        DeliveryState::Accepted
    );
}

/// With nothing attached to say that a wait still stands, no push for a wait leaves: nothing says
/// that anybody still has to be told. An approval is not held to it.
#[test]
fn a_push_for_a_wait_leaves_only_where_something_says_the_wait_stands() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let wait = waiting_notice(1, "wait-item", session());
    let approval = notice(2, "an approval is waiting");
    for (number, one) in [(1, &wait), (2, &approval)] {
        take_and_produce(
            &environment,
            one,
            std::slice::from_ref(&destination),
            number,
        );
    }
    let gateway = one_pass(&environment);
    assert_eq!(gateway.sent().len(), 1, "only the approval leaves");
    assert_eq!(
        standing_of(&environment, &wait.event).0,
        DeliveryState::Cancelled
    );
}

/// One pass of the outbox at `now_ms` against a gateway double, every send answered as the double
/// is scripted to. Returns how many deliveries it attempted.
fn pass_of(environment: &Environment, gateway: &GatewayDouble, now_ms: u64) -> usize {
    environment
        .module
        .run_due(
            gateway,
            gateway,
            &held(now_ms + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(now_ms),
        )
        .expect("a pass")
}

/// A clock whose time of day and whose steady reading are each set by the test, which is what lets
/// a pass at a later steady reading find a delivery that is due only seconds after its time of day.
#[derive(Debug)]
struct Instants {
    wall_ms: u64,
    steady_ms: u64,
}

impl kr_controller::push::Clock for Instants {
    fn now_ms(&self) -> u64 {
        self.wall_ms
    }

    fn steady_ms(&self) -> u64 {
        self.steady_ms
    }
}

/// One pass of the outbox at `clock` against a gateway double. Returns how many deliveries it
/// attempted.
fn pass_with(environment: &Environment, gateway: &GatewayDouble, clock: &Instants) -> usize {
    environment
        .module
        .run_due(
            gateway,
            gateway,
            &held(clock.wall_ms + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            clock,
        )
        .expect("a pass")
}

/// The state and the reason of every delivery in the journal.
fn every_delivery(environment: &Environment) -> Vec<(DeliveryState, String)> {
    environment
        .module
        .with(|producer| {
            Ok(producer
                .journal()
                .deliveries()
                .expect("a read")
                .into_iter()
                .map(|record| (record.state, record.detail.unwrap_or_default()))
                .collect())
        })
        .expect("the producer")
}

/// A delivery module with one phone and the store `standing` attached to it.
fn environment_with_a_phone_and(
    standing: Arc<dyn kr_delivery::signal_limits::SignalStanding>,
) -> (Environment, DestinationRecord) {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    assert!(environment.module.attach_standing(standing));
    (environment, destination)
}

/// One wait of one session, number `number`, decided in a pass whose steady reading is `steady_ms`.
fn wait_decided_at(
    environment: &Environment,
    destination: &DestinationRecord,
    number: u64,
    steady_ms: u64,
) -> Notice {
    environment
        .module
        .observe_steady(steady_ms)
        .expect("a pass begins");
    let wait = waiting_notice(number, &format!("wait-{number}"), session());
    take_and_produce(
        environment,
        &wait,
        std::slice::from_ref(destination),
        number,
    );
    wait
}

/// `count` waits of one session, each decided in a pass of its own at `NOW`, so that every one of
/// them is queued before any push leaves.
fn waits_of_one_session(
    environment: &Environment,
    destination: &DestinationRecord,
    count: u64,
) -> Vec<Notice> {
    (1..=count)
        .map(|number| wait_decided_at(environment, destination, number, NOW))
        .collect()
}

/// The store says that the waits that [`waits_of_one_session`] makes, `count` of them, still stand.
fn the_waits_stand(count: u64) -> Arc<StillWaiting> {
    Arc::new(StillWaiting(
        (1..=count).map(|number| format!("wait-{number}")).collect(),
    ))
}

/// The identifier of the one delivery that a notice made.
fn notification_of(environment: &Environment, wait: &Notice) -> NotificationId {
    environment
        .module
        .with(|producer| {
            let records = producer
                .journal()
                .deliveries_for(&wait.event)
                .expect("a read");
            assert_eq!(records.len(), 1, "one delivery for the one phone");
            Ok(records[0].notification_id)
        })
        .expect("the producer")
}

/// The identifiers of what the gateway was sent, in order.
fn sent_ids(gateway: &GatewayDouble) -> Vec<NotificationId> {
    gateway
        .sent()
        .iter()
        .map(|request| request.notification_id)
        .collect()
}

fn the_gateway_is_unreachable() -> SendOutcome {
    SendOutcome::NotDispatched {
        detail: "the gateway could not be reached".to_owned(),
    }
}

/// A push is counted against the other pushes of its session and phone and never against itself:
/// three pushes whose first attempts fail come back inside the window and leave, and a fourth
/// push that was queued before any of them was tested sends nothing and is settled with the
/// reason.
#[test]
fn a_push_whose_attempts_fail_costs_one_slot_and_a_fourth_queued_push_sends_nothing() {
    let limit = kr_delivery::signal_limits::SHORT_LIMIT;
    let (environment, destination) = environment_with_a_phone_and(the_waits_stand(4));
    let waits = waits_of_one_session(&environment, &destination, 4);
    let gateway =
        GatewayDouble::answering((0..limit).map(|_| the_gateway_is_unreachable()).collect());
    assert_eq!(
        pass_of(&environment, &gateway, NOW),
        limit,
        "three first attempts, and the fourth push is never attempted"
    );
    let first = sent_ids(&gateway);
    assert_eq!(first.len(), limit, "three sends, all failed");
    let (cancelled, retrying): (Vec<&Notice>, Vec<&Notice>) = waits
        .iter()
        .partition(|wait| standing_of(&environment, &wait.event).0 == DeliveryState::Cancelled);
    assert_eq!(cancelled.len(), 1, "the fourth push is settled cancelled");
    assert_eq!(
        retrying.len(),
        limit,
        "the three that were sent wait to be tried again"
    );
    let (state, detail) = standing_of(&environment, &cancelled[0].event);
    assert_eq!(state, DeliveryState::Cancelled);
    assert!(
        detail.contains("pushed as often as the limits"),
        "the record says why: {detail}"
    );
    assert!(
        !first.contains(&notification_of(&environment, cancelled[0])),
        "the fourth push was not sent"
    );
    for wait in &retrying {
        assert_eq!(
            standing_of(&environment, &wait.event).0,
            DeliveryState::Retrying,
            "a push whose first attempt failed"
        );
    }

    // They come back a few seconds later, in the same window: their own attempts are not counted
    // against them, so all three leave.
    assert_eq!(
        pass_of(&environment, &gateway, NOW + 10_000),
        limit,
        "the three retries are attempted"
    );
    let all = sent_ids(&gateway);
    assert_eq!(
        all.len(),
        2 * limit,
        "three first attempts and three retries"
    );
    assert_eq!(
        all[limit..].iter().collect::<BTreeSet<_>>(),
        first.iter().collect::<BTreeSet<_>>(),
        "the retries are the same three pushes"
    );
    for wait in &retrying {
        assert_eq!(
            standing_of(&environment, &wait.event).0,
            DeliveryState::Accepted,
            "a retry that came back inside the window"
        );
    }
    assert_eq!(
        standing_of(&environment, &cancelled[0].event).0,
        DeliveryState::Cancelled,
        "the fourth push stays cancelled"
    );
}

/// A push that comes back after its own window is counted like a new one: three pushes whose first
/// attempts failed in three older windows come back into a window that one new push already holds,
/// and exactly two of them leave. The time of day stands still, so that no retry is due before the
/// pass that brings them back, and the steady reading moves on.
#[test]
fn three_failed_pushes_of_older_windows_meet_the_window_of_a_new_push_when_they_come_back() {
    let (environment, destination) = environment_with_a_phone_and(the_waits_stand(5));
    let gateway = GatewayDouble::answering(vec![
        the_gateway_is_unreachable(),
        the_gateway_is_unreachable(),
        the_gateway_is_unreachable(),
    ]);
    let mut older = Vec::new();
    for (number, steady_ms) in [(1, NOW), (2, NOW + 400_000), (3, NOW + 800_000)] {
        let wait = wait_decided_at(&environment, &destination, number, steady_ms);
        let instants = Instants {
            wall_ms: NOW,
            steady_ms,
        };
        assert_eq!(
            pass_with(&environment, &gateway, &instants),
            1,
            "the first attempt of push {number}"
        );
        assert_eq!(
            standing_of(&environment, &wait.event).0,
            DeliveryState::Retrying,
            "the first attempt of push {number} failed"
        );
        older.push(wait);
    }
    assert_eq!(gateway.sent().len(), 3);

    let newest = NOW + 1_500_000;
    let new = wait_decided_at(&environment, &destination, 5, newest);
    let instants = Instants {
        wall_ms: NOW + 10_000,
        steady_ms: newest,
    };
    assert_eq!(
        pass_with(&environment, &gateway, &instants),
        3,
        "the new push and two of the three that come back are attempted"
    );
    assert_eq!(
        gateway.sent().len(),
        6,
        "three first attempts, then the new push and two retries"
    );
    assert_eq!(
        standing_of(&environment, &new.event).0,
        DeliveryState::Accepted,
        "the new push left"
    );
    let (came_back, refused): (Vec<&Notice>, Vec<&Notice>) = older
        .iter()
        .partition(|wait| standing_of(&environment, &wait.event).0 == DeliveryState::Accepted);
    assert_eq!(came_back.len(), 2, "two of the three left again");
    assert_eq!(refused.len(), 1, "the third did not");
    let (state, detail) = standing_of(&environment, &refused[0].event);
    assert_eq!(
        state,
        DeliveryState::Cancelled,
        "the third is settled cancelled"
    );
    assert!(
        detail.contains("pushed as often as the limits"),
        "the record says why: {detail}"
    );
}

/// The limits are each phone's at the dispatch too: an owner with two phones is pushed every wait on
/// both, and the count of one phone does not use the other's. Four waits queued for two phones
/// leave as three pushes for each phone, and the fourth wait is cancelled for each.
#[test]
fn each_of_an_owners_phones_has_the_limits_of_its_own_at_the_dispatch() {
    let limit = kr_delivery::signal_limits::SHORT_LIMIT;
    let waits = u64::try_from(limit).expect("a small limit") + 1;
    let environment = environment();
    let first = push_destination(&environment, true);
    // An installation belongs to one destination, so the second phone has its own, and the host
    // holds the credential of each phone's own sender.
    let mut second = DestinationRecord {
        id: DestinationId::new("tablet").expect("an identifier"),
        ..push_destination(&environment, true)
    };
    if let Destination::Push(push) = &mut second.destination {
        push.installation_id = InstallationId::new(uuid(20));
        push.sender_record_id = PushSenderRecordId::new(uuid(30));
    }
    let expires_at_ms = NOW + 30 * 24 * 60 * 60 * 1000;
    let credentials = held(expires_at_ms);
    credentials.hold(PushDeliveryCredential {
        installation_id: InstallationId::new(uuid(20)),
        sender_record_id: PushSenderRecordId::new(uuid(30)),
        ..credential(expires_at_ms)
    });
    for phone in [&first, &second] {
        environment.module.configure(phone).expect("a destination");
    }
    assert!(environment.module.attach_standing(the_waits_stand(waits)));
    let phones = [first, second];
    for number in 1..=waits {
        environment
            .module
            .observe_steady(NOW)
            .expect("a pass begins");
        let wait = waiting_notice(number, &format!("wait-{number}"), session());
        take_and_produce(&environment, &wait, &phones, number);
    }
    let gateway = one_pass_holding(&environment, &credentials);
    assert_eq!(
        gateway.sent().len(),
        2 * limit,
        "every wait up to the limit is sent to both phones"
    );
    let states = every_delivery(&environment);
    assert_eq!(states.len(), 2 * (limit + 1));
    let cancelled = states
        .iter()
        .filter(|(state, detail)| {
            *state == DeliveryState::Cancelled && detail.contains("pushed as often as the limits")
        })
        .count();
    assert_eq!(
        cancelled, 2,
        "the last wait is cancelled for each phone: {states:?}"
    );
}

/// A push whose outcome is unknown keeps its slot, and the host does not send it again: of five
/// queued pushes the first to leave is answered as unknown, three leave in all, the two that were
/// tested after it are cancelled, and a later pass sends nothing more.
#[test]
fn a_push_of_an_unknown_outcome_keeps_its_slot_and_is_not_sent_again() {
    let limit = kr_delivery::signal_limits::SHORT_LIMIT;
    let (environment, destination) = environment_with_a_phone_and(the_waits_stand(5));
    let waits = waits_of_one_session(&environment, &destination, 5);
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the gateway timed out".to_owned(),
    }]);
    assert_eq!(pass_of(&environment, &gateway, NOW), limit);
    assert_eq!(gateway.sent().len(), limit, "three leave in all");
    let states: Vec<DeliveryState> = waits
        .iter()
        .map(|wait| standing_of(&environment, &wait.event).0)
        .collect();
    let count = |state: DeliveryState| states.iter().filter(|held| **held == state).count();
    assert_eq!(
        count(DeliveryState::OutcomeUnknown),
        1,
        "one is unknown: {states:?}"
    );
    assert_eq!(
        count(DeliveryState::Accepted),
        limit - 1,
        "two were taken: {states:?}"
    );
    assert_eq!(
        count(DeliveryState::Cancelled),
        waits.len() - limit,
        "the slot of the unknown one is held, so the rest are cancelled: {states:?}"
    );
    pass_of(&environment, &gateway, NOW + 10_000);
    assert_eq!(
        gateway.sent().len(),
        limit,
        "nothing is sent again for the unknown outcome"
    );
}

/// What the attention store says where a push is to leave: the wait stands for the first
/// `answers` questions and does not stand for any after, and every question is counted.
#[derive(Debug)]
struct StandsFor {
    answers: usize,
    asked: std::sync::atomic::AtomicUsize,
}

impl kr_delivery::signal_limits::SignalStanding for StandsFor {
    fn still_waits(&self, _item: &str, _first_seen_ms: u64) -> bool {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < self.answers
    }
}

/// A wait that ends between the first test where the push is to leave and the send is found by the
/// test directly before the send: nothing is sent, and the record says why. The first question is
/// answered yes and the next no, so the case has no sleep and no race.
#[test]
fn a_wait_that_ends_between_the_first_test_and_the_send_leaves_no_push() {
    let standing = Arc::new(StandsFor {
        answers: 1,
        asked: std::sync::atomic::AtomicUsize::new(0),
    });
    let (environment, destination) = environment_with_a_phone_and(Arc::clone(&standing) as Arc<_>);
    let wait = waiting_notice(1, "wait-1", session());
    take_and_produce(&environment, &wait, std::slice::from_ref(&destination), 1);
    let gateway = one_pass(&environment);
    assert!(gateway.sent().is_empty(), "nothing was sent");
    assert_eq!(
        standing.asked.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the wait was asked about where the push was to leave, and again directly before the send"
    );
    let (state, detail) = standing_of(&environment, &wait.event);
    assert_eq!(state, DeliveryState::Cancelled);
    assert!(
        detail.contains("no longer stands"),
        "the record says why: {detail}"
    );
}

/// A row that says a signal caused it and cannot be read is a push that does not leave: it is
/// settled cancelled with its reason, and nothing is sent. A row whose record is of a form that this
/// build does not know is the same.
#[test]
fn a_row_whose_record_of_the_signal_cannot_be_read_is_settled_cancelled_and_sends_nothing() {
    let (environment, destination) = environment_with_a_phone_and(Arc::new(StillWaiting(
        BTreeSet::from(["wait-1".to_owned()]),
    )));
    let wait = waiting_notice(1, "wait-1", session());
    take_and_produce(&environment, &wait, std::slice::from_ref(&destination), 1);
    // The record is overwritten with bytes that are not a record of any form.
    let connection = rusqlite::Connection::open(&environment.path).expect("another writer");
    let changed = connection
        .execute(
            "UPDATE delivery_notifications SET signal = ?1 WHERE signal IS NOT NULL",
            rusqlite::params![vec![0xff_u8, 0x00, 0x13]],
        )
        .expect("the record is overwritten");
    assert_eq!(changed, 1, "the one row that a signal caused");
    drop(connection);

    let gateway = one_pass(&environment);
    assert!(gateway.sent().is_empty(), "nothing leaves");
    let (state, detail) = standing_of(&environment, &wait.event);
    assert_eq!(state, DeliveryState::Cancelled);
    assert!(
        detail.contains("cannot be read"),
        "the record says why: {detail}"
    );
}

/// A store of the host's attention over memory with one wait of an agent in it for each source
/// named, all of one session and first seen at `NOW`.
fn store_with_waits(of: SessionId, sources: &[&str]) -> kr_attention::Attention {
    let reading = || {
        kr_attention::HostReading::new(
            kr_attention::time::BootMark::from_bytes([7; 16]),
            0,
            NOW,
            true,
        )
    };
    let unknown = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Unknown;
    let mut store = kr_attention::Attention::in_memory(
        reading(),
        &kr_attention::Claimant::new(
            kr_protocol::identity::ProcessStartIdentity::new(
                1,
                kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                1_001,
            ),
            &unknown,
        ),
    )
    .expect("an in-memory store");
    for (sequence, source) in (1_u64..).zip(sources) {
        store
            .apply(
                &kr_attention::event::SourceEvent::new(
                    kr_attention::event::EventCursor::in_session(
                        of,
                        kr_protocol::attention::AttentionSource::HostEvents,
                        sequence,
                    ),
                    TimestampMs::new(NOW),
                    kr_attention::event::EventKind::AgentWaiting {
                        session_id: of,
                        pid: 41,
                        start_value: 9,
                        source: (*source).to_owned(),
                        product: "Claude Code".to_owned(),
                    },
                ),
                reading(),
            )
            .expect("the store records the wait");
    }
    store
}

/// The keys of the items a store holds, in the store's own order.
fn keys_of(store: &kr_attention::Attention) -> Vec<String> {
    store
        .engine()
        .expect("the store is this owner's")
        .items()
        .map(|item| item.key.as_str().to_owned())
        .collect()
}

/// Takes what the store holds, only the items whose keys `offered` names, as a pass under privacy
/// mode does: the journal is fenced, and the host's alerts are the result. The fence stands at
/// generation zero, the one that the module's published state holds in a test, so that what the
/// pass admits is what the dispatch may present: a pass that carried the fence to another
/// generation would have every alert taken back before it left.
fn take_under_privacy(
    environment: &Environment,
    store: &mut kr_attention::Attention,
    offered: &[String],
) -> kr_delivery::producer::Taken {
    environment
        .module
        .observe_steady(NOW)
        .expect("a pass begins");
    environment
        .module
        .with(|producer| {
            if !producer.journal().is_fenced().expect("a read") {
                producer.journal_mut().fence(0).expect("a fence");
            }
            Ok(producer
                .take_from_attention(
                    store,
                    &|item| offered.iter().any(|key| key == item.key.as_str()),
                    &Granted(BTreeSet::new()),
                    "session-1",
                    kr_delivery::producer::PrivacyView {
                        generation: 0,
                        private: true,
                    },
                    NOW,
                )
                .expect("a take"))
        })
        .expect("the producer")
}

/// In privacy mode an alert for a wait that was cleared since it was decided is asked about where it
/// is to leave like any other push of a signal, and none leaves for it: the row says that a signal
/// caused it, and nothing of the notice is read. The alert for a wait that still stands leaves.
#[test]
fn in_privacy_mode_the_alert_for_a_wait_that_was_cleared_leaves_none() {
    let mut store = store_with_waits(session(), &["01", "02"]);
    let keys = keys_of(&store);
    assert_eq!(keys.len(), 2, "two waits");
    let (environment, _) =
        environment_with_a_phone_and(Arc::new(StillWaiting(BTreeSet::from([keys[0].clone()]))));
    let taken = take_under_privacy(&environment, &mut store, &keys);
    assert_eq!(taken.alerts, 2, "an alert for each wait");

    let gateway = one_pass(&environment);
    assert_eq!(gateway.sent().len(), 1, "the wait that stands is told");
    let states = every_delivery(&environment);
    assert_eq!(
        states
            .iter()
            .filter(|(state, detail)| {
                *state == DeliveryState::Cancelled && detail.contains("no longer stands")
            })
            .count(),
        1,
        "the wait that was cleared is dropped unsent and says so: {states:?}"
    );
}

/// In privacy mode a session's alerts for waits are held to its limit where they leave, as its
/// pushes are: two passes decide three alerts each, and the session's limit lets the first three
/// leave and cancels the others with the reason.
#[test]
fn in_privacy_mode_a_session_over_its_limit_leaves_no_further_push() {
    let limit = kr_delivery::signal_limits::SHORT_LIMIT;
    let sources: Vec<String> = (1..=2 * limit)
        .map(|number| format!("{number:02x}"))
        .collect();
    let mut store = store_with_waits(
        session(),
        &sources.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let keys = keys_of(&store);
    assert_eq!(keys.len(), 2 * limit);
    let (environment, _) =
        environment_with_a_phone_and(Arc::new(StillWaiting(keys.iter().cloned().collect())));
    take_under_privacy(&environment, &mut store, &keys[..limit]);
    take_under_privacy(&environment, &mut store, &keys[limit..]);

    let gateway = one_pass(&environment);
    assert_eq!(gateway.sent().len(), limit, "the limit and no more leave");
    let states = every_delivery(&environment);
    assert_eq!(states.len(), 2 * limit);
    assert_eq!(
        states
            .iter()
            .filter(|(state, detail)| {
                *state == DeliveryState::Cancelled
                    && detail.contains("pushed as often as the limits")
            })
            .count(),
        limit,
        "the others are cancelled with the reason: {states:?}"
    );
}

/// One row of an agent's signal in a session's journal, as the worker writes it.
fn signal_row(
    sequence: u64,
    at_ms: u64,
    source: u8,
    change: kr_protocol::signal::AgentSignalChange,
) -> kr_protocol::attention::AttentionHostRecord {
    kr_protocol::attention::AttentionHostRecord {
        sequence: kr_protocol::scalars::U64::new(sequence),
        notification: false,
        recorded_at_ms: TimestampMs::new(at_ms),
        text: Nullable::null(),
        fingerprint: Nullable::null(),
        adapter: Nullable::null(),
        session_event: Some(kr_protocol::attention::SessionEventNotice::AgentSignal(
            kr_protocol::signal::AgentSignalNotice {
                process: kr_protocol::identity::ProcessStartIdentity::new(
                    41,
                    kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                    9,
                ),
                source: kr_protocol::scalars::Digest256::from_bytes([source; 32]),
                change,
                product: Nullable(Some(kr_protocol::signal::SignalAgent::ClaudeCode)),
                terminal: false,
                typed: false,
            },
        )),
    }
}

/// The daemon's attention store over a folder of its own.
fn attention_module() -> (
    kr_ipc::testing::TempHost,
    Arc<kr_controller::attention::AttentionModule>,
) {
    let temp = kr_ipc::testing::TempHost::create();
    let module = kr_controller::attention::AttentionModule::open(
        &temp.environment(),
        kr_ipc::identity::boot_identity().expect("a boot identity"),
    )
    .expect("the store opens");
    (temp, Arc::new(module))
}

/// Takes rows of one session's journal through the host's own map and into the store.
fn observe_rows(
    attention: &kr_controller::attention::AttentionModule,
    rows: &[kr_protocol::attention::AttentionHostRecord],
) {
    let events: Vec<kr_attention::SourceEvent> = rows
        .iter()
        .map(|row| kr_controller::attention::host_event(session(), row))
        .collect();
    attention
        .observe(&events)
        .expect("the store records the rows");
}

/// The time each item of the store was first seen, and its key.
fn held_waits(attention: &kr_controller::attention::AttentionModule) -> Vec<(u64, String)> {
    attention
        .take_for_delivery(|store, _| {
            store
                .engine()
                .expect("the store is this owner's")
                .items()
                .map(|item| (item.first_seen_ms.get(), item.key.as_str().to_owned()))
                .collect()
        })
        .expect("the store is taken")
}

/// The waits of conversations 1 and 2, first seen at the same millisecond, one after the other:
/// for each, the time it was first seen and the key of its item.
fn two_waits_of(attention: &kr_controller::attention::AttentionModule) -> [(u64, String); 2] {
    use kr_protocol::signal::AgentSignalChange as Change;
    observe_rows(attention, &[signal_row(1, NOW, 1, Change::Waiting)]);
    let first = held_waits(attention);
    assert_eq!(first.len(), 1, "a wait for the first conversation");
    observe_rows(attention, &[signal_row(2, NOW, 2, Change::Waiting)]);
    let second: Vec<(u64, String)> = held_waits(attention)
        .into_iter()
        .filter(|wait| *wait != first[0])
        .collect();
    assert_eq!(second.len(), 1, "a wait for the second conversation");
    assert_eq!(
        first[0].0, second[0].0,
        "the two waits were first seen at the same time"
    );
    [first[0].clone(), second[0].clone()]
}

/// A delivery environment with a phone, whose pushes ask the attention store whether their wait
/// still stands where they are to leave.
fn environment_asking(
    attention: &Arc<kr_controller::attention::AttentionModule>,
) -> (Environment, DestinationRecord) {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    assert!(environment.module.attach_standing(
        Arc::clone(attention) as Arc<dyn kr_delivery::signal_limits::SignalStanding>
    ));
    (environment, destination)
}

/// A page of an agent's signal rows goes through the host's map to items, each arm of it: a wait
/// raises the urgent item of its source; working, idle and the end of a record each settle the
/// item of their source; a wait attended at a terminal stays and its pushes go to the terminal's
/// holder; a finished turn raises the review item.
#[test]
fn a_page_of_signal_rows_raises_and_settles_the_item_each_arm_of_the_map_names() {
    use kr_protocol::signal::AgentSignalChange as Change;
    let (_temp, attention) = attention_module();
    let standing = |attention: &kr_controller::attention::AttentionModule| {
        let mut held: Vec<String> = attention
            .take_for_delivery(|store, _| {
                store
                    .engine()
                    .expect("the store is this owner's")
                    .items()
                    .map(|item| format!("{:?}/{:?}", item.rule, item.routing))
                    .collect()
            })
            .expect("the store is taken");
        held.sort();
        held
    };
    let waits: Vec<_> = (1..=4)
        .map(|number| {
            signal_row(
                number,
                NOW + number,
                u8::try_from(number).expect("small"),
                Change::Waiting,
            )
        })
        .collect();
    observe_rows(&attention, &waits);
    assert_eq!(
        standing(&attention),
        ["AgentWaiting/OwnerPolicy"; 4],
        "four sources, four urgent items"
    );
    observe_rows(
        &attention,
        &[
            signal_row(5, NOW + 5, 1, Change::Working),
            signal_row(6, NOW + 6, 2, Change::Idle),
            signal_row(7, NOW + 7, 3, Change::Ended),
            signal_row(8, NOW + 8, 4, Change::Attended),
            signal_row(9, NOW + 9, 5, Change::Done),
        ],
    );
    assert_eq!(
        standing(&attention),
        ["AgentWaiting/LeaseHolder", "ReviewReady/OwnerPolicy"],
        "working, idle and ended settled their waits, the attended wait stays with the terminal, \
         and the finished turn raised its review item"
    );
}

/// The complete path of an idle signal: the wait of a conversation has a push decided and queued,
/// the conversation's idle settles its item, and where the push would leave the real store says
/// the wait does not stand, so it is dropped unsent; another conversation's push leaves. Both waits
/// were first seen at the same millisecond, so the comparison of the item's key is what tells
/// them apart.
#[test]
fn an_idle_signal_drops_the_push_of_its_wait_and_another_conversations_push_leaves() {
    use kr_protocol::signal::AgentSignalChange as Change;
    let (_temp, attention) = attention_module();
    let waits = two_waits_of(&attention);
    let (environment, destination) = environment_asking(&attention);
    let pushes: Vec<Notice> = waits
        .iter()
        .zip(1_u64..)
        .map(|((first_seen, item), number)| {
            waiting_notice_seen_at(number, item, session(), *first_seen)
        })
        .collect();
    for (push, number) in pushes.iter().zip(1_u64..) {
        take_and_produce(
            &environment,
            push,
            std::slice::from_ref(&destination),
            number,
        );
    }

    // The first conversation's prompt is dismissed.
    observe_rows(&attention, &[signal_row(3, NOW + 2_000, 1, Change::Idle)]);
    let gateway = one_pass(&environment);
    assert_eq!(
        gateway.sent().len(),
        1,
        "only the other conversation's push leaves"
    );
    let (dismissed, detail) = standing_of(&environment, &pushes[0].event);
    assert_eq!(dismissed, DeliveryState::Cancelled);
    assert!(
        detail.contains("no longer stands"),
        "the record says why: {detail}"
    );
    assert_eq!(
        standing_of(&environment, &pushes[1].event).0,
        DeliveryState::Accepted
    );
}

/// A wait that the person has attended at a terminal stays in the inbox but goes to the terminal's
/// holder, so where its push is to leave the real store says the item is no longer the owner's
/// phones' to be told of: the push is dropped unsent, and another conversation's push leaves.
#[test]
fn an_attended_wait_drops_its_push_and_another_conversations_push_leaves() {
    use kr_protocol::signal::AgentSignalChange as Change;
    let (_temp, attention) = attention_module();
    let waits = two_waits_of(&attention);
    let (environment, destination) = environment_asking(&attention);
    let pushes: Vec<Notice> = waits
        .iter()
        .zip(1_u64..)
        .map(|((first_seen, item), number)| {
            waiting_notice_seen_at(number, item, session(), *first_seen)
        })
        .collect();
    for (push, number) in pushes.iter().zip(1_u64..) {
        take_and_produce(
            &environment,
            push,
            std::slice::from_ref(&destination),
            number,
        );
    }

    // The person types at the terminal of the first conversation, whose wait is marked attended.
    observe_rows(
        &attention,
        &[signal_row(3, NOW + 2_000, 1, Change::Attended)],
    );
    assert_eq!(
        one_pass(&environment).sent().len(),
        1,
        "only the other conversation's push leaves"
    );
    let (attended, detail) = standing_of(&environment, &pushes[0].event);
    assert_eq!(attended, DeliveryState::Cancelled);
    assert!(
        detail.contains("no longer stands"),
        "the record says why: {detail}"
    );
    assert_eq!(
        standing_of(&environment, &pushes[1].event).0,
        DeliveryState::Accepted
    );
}

/// A finished turn whose agent exited at once: the row of its `done` and then the row of the end of
/// its record go through the host's own map into the real store. The turn's item still stands, so
/// where its push is to leave the real store says it stands, and the push leaves: the notice of a
/// turn whose agent exited is delivered. The notice is built by hand and fed to the producer: the
/// announcement is not taken through the delivery offer. (This file has a reopen form for the
/// delivery module and none for the attention module, so no restart is built here; a restart reads
/// the same rows through the same map.)
#[test]
fn the_push_of_a_turn_whose_agent_exited_at_once_still_leaves() {
    use kr_protocol::signal::AgentSignalChange as Change;
    let (_temp, attention) = attention_module();
    observe_rows(&attention, &[signal_row(1, NOW, 1, Change::Done)]);
    let held = held_waits(&attention);
    assert_eq!(held.len(), 1, "the finished turn's item");
    let (first_seen, item) = held[0].clone();
    let (environment, destination) = environment_asking(&attention);
    let push = Notice {
        rule: "attention.review_ready".to_owned(),
        alert: PushAlert::WorkComplete,
        collapse_group: "a-session/attention.review_ready/signal".to_owned(),
        signal: Some(kr_delivery::signal_limits::SignalPush {
            item: item.clone(),
            session: session(),
            first_seen_ms: first_seen,
            class: kr_delivery::signal_limits::Class::Done,
        }),
        ..waiting_notice_seen_at(1, &item, session(), first_seen)
    };
    take_and_produce(&environment, &push, std::slice::from_ref(&destination), 1);

    // The agent exits at once: the end of its record is the next row.
    observe_rows(&attention, &[signal_row(2, NOW + 250, 1, Change::Ended)]);
    assert_eq!(
        held_waits(&attention),
        held,
        "the end of the record leaves the finished turn's item standing"
    );
    assert_eq!(
        one_pass(&environment).sent().len(),
        1,
        "the notice of the turn leaves"
    );
    assert_eq!(
        standing_of(&environment, &push.event).0,
        DeliveryState::Accepted
    );
}

/// A wait that ended and began again is a new occurrence of the same item: where the push of the
/// first occurrence is to leave, the real store says the item was first seen at another time, so
/// that push is dropped unsent, and the push of the occurrence that stands now leaves.
#[test]
fn a_wait_that_ended_and_began_again_drops_the_push_of_its_first_occurrence() {
    use kr_protocol::signal::AgentSignalChange as Change;
    let (_temp, attention) = attention_module();
    observe_rows(&attention, &[signal_row(1, NOW, 1, Change::Waiting)]);
    let first = held_waits(&attention);
    assert_eq!(first.len(), 1, "one wait");
    let (environment, destination) = environment_asking(&attention);
    let old = waiting_notice_seen_at(1, &first[0].1, session(), first[0].0);
    take_and_produce(&environment, &old, std::slice::from_ref(&destination), 1);

    // The turn goes on, and the conversation waits again: the same item, seen again later.
    observe_rows(
        &attention,
        &[
            signal_row(2, NOW + 1_000, 1, Change::Working),
            signal_row(3, NOW + 2_000, 1, Change::Waiting),
        ],
    );
    let again = held_waits(&attention);
    assert_eq!(again.len(), 1, "one wait stands");
    assert_eq!(again[0].1, first[0].1, "the same item");
    assert_ne!(again[0].0, first[0].0, "first seen at another time");
    let new = waiting_notice_seen_at(2, &again[0].1, session(), again[0].0);
    take_and_produce(&environment, &new, std::slice::from_ref(&destination), 2);

    assert_eq!(
        one_pass(&environment).sent().len(),
        1,
        "only the push of the wait that stands now leaves"
    );
    let (ended, detail) = standing_of(&environment, &old.event);
    assert_eq!(ended, DeliveryState::Cancelled);
    assert!(
        detail.contains("no longer stands"),
        "the record says why: {detail}"
    );
    assert_eq!(
        standing_of(&environment, &new.event).0,
        DeliveryState::Accepted
    );
}

/// KR-REQ-16.12: a queued answer is recorded as queued and never as displayed, read or executed.
#[test]
fn a_provider_that_queued_it_is_recorded_as_queued() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::queued();
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let external = ExternalDouble::answering(Vec::new());
    assert_eq!(
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &credentials,
                &external,
                &Granted(BTreeSet::new()),
                &at(NOW)
            )
            .expect("a pass"),
        1
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("accepted it for delivery"))
            );
            assert_eq!(record.content, None, "a settled delivery keeps no content");
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.11 and 16.13: nothing about the work leaves the seal, and the alert is generic.
#[test]
fn what_reaches_the_gateway_carries_no_command_text_and_no_project_name() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let mut notice = notice(1, "approve: rm -rf /var/lib/kalareach-production");
    notice.collapse_group = "kalareach-production/attention.pending_approval".to_owned();
    take_and_produce(&environment, &notice, std::slice::from_ref(&destination), 1);
    let gateway = GatewayDouble::queued();
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");

    let sent = gateway.sent();
    assert_eq!(sent.len(), 1);
    let request = &sent[0];
    let json = serde_json::to_string(request).expect("the wire form");
    assert!(!json.contains("rm -rf"), "no command text in plaintext");
    assert!(
        !json.contains("kalareach-production"),
        "the collapse identifier reveals no project name"
    );
    assert_eq!(request.hints.alert, PushAlert::ApprovalWaiting);
    assert!(request.preview_is_well_formed());

    // And the device, which holds the key, can read it.
    let host_preview = environment
        .module
        .with(|producer| Ok(*producer.preview_public()))
        .expect("the host's preview key");
    let body = kr_delivery::preview::open_preview(
        &environment.device_preview,
        &host_preview,
        request.preview.as_ref().expect("a preview"),
        NOW + 1,
    )
    .expect("the destination opens its own preview");
    assert_eq!(
        body.summary,
        "approve: rm -rf /var/lib/kalareach-production"
    );
}

/// KR-REQ-16.11: previews disabled removes the recipient key and keeps the generic alert.
#[test]
fn a_destination_with_previews_disabled_still_gets_the_alert() {
    let environment = environment();
    let destination = push_destination(&environment, false);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::queued();
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    let sent = gateway.sent();
    assert!(!sent[0].preview.is_present());
    assert_eq!(sent[0].hints.alert, PushAlert::ApprovalWaiting);
}

/// KR-REQ-16.12: the payload bound is measured, and the excess moves to a retained object.
///
/// What is queued for a preview of 1,400 bytes is inside the 3,500-byte bound the gateway enforces,
/// the summary is gone from it, and the detail is retained here behind a reference.
#[test]
fn a_preview_that_does_not_fit_is_not_sent_as_it_stands() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced = take_and_produce(
        &environment,
        &notice(1, &"x".repeat(1_400)),
        std::slice::from_ref(&destination),
        1,
    );
    assert_eq!(produced.admitted, 1);
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert!(
                record.payload_bytes < kr_protocol::push::MAX_PROVIDER_PAYLOAD_BYTES,
                "what is queued is inside the bound the gateway enforces"
            );
            let request: PushDeliveryRequest =
                serde_json::from_slice(record.content.as_ref().expect("a body"))
                    .expect("a request");
            let body = kr_delivery::preview::open_preview(
                &environment.device_preview,
                producer.preview_public(),
                request.preview.as_ref().expect("a preview"),
                NOW + 1,
            )
            .expect("the preview opens");
            assert_eq!(body.summary, "", "the detail moved");
            let detail = *body.detail_object.as_ref().expect("a reference");
            assert!(
                producer.journal().object(detail).expect("a read").is_some(),
                "and it is retained here, encrypted"
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.12: a rejected token takes the destination out of service.
#[test]
fn a_rejected_token_disables_the_destination() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Decided(Box::new(PushDeliveryAck {
        decided_at_ms: TimestampMs::new(NOW),
        notification_id: NotificationId::new(uuid(7)),
        state: PushDeliveryState::TokenDisabled,
        suppression: Nullable::null(),
    }))]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    environment
        .module
        .with(|producer| {
            let record = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the record");
            assert!(!record.enabled, "nothing more is sent to it");
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.12 and section 23: an unknown outcome keeps what the receipt needs, and reading the
/// receipt resolves it without ever presenting new work.
#[test]
fn an_unknown_outcome_is_resolved_by_asking_what_became_of_it() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    let held_request = environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(
                record.content.is_none(),
                "and the request goes: the question carries the identifier, not the request"
            );
            assert!(record.dispatched);
            Ok(record.notification_id)
        })
        .expect("a read");

    // The automatic loop never touches it.
    assert_eq!(
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(NOW + 60_000),
            )
            .expect("a pass"),
        0
    );

    // The status question does, and it is asked for rather than scheduled.
    let resolved = environment
        .module
        .resolve_unknown(
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &at(NOW + 120_000),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a reconciliation");
    assert_eq!(resolved, 1);
    assert_eq!(
        gateway.questions(),
        1,
        "the outcome was read rather than sent again"
    );
    environment
        .module
        .with(|producer| {
            let record = producer
                .journal()
                .delivery(held_request)
                .expect("a read")
                .expect("the record");
            assert_eq!(record.state, DeliveryState::Accepted);
            assert_eq!(record.content, None, "nothing needs to ask again");
            Ok(())
        })
        .expect("a read");
}

/// Section 24: reading a receipt presents the request again, so it is the one reconciliation that
/// could put content back on the wire. A record admitted under a generation privacy mode has ended
/// is never presented, whatever the fence says now.
#[test]
fn a_receipt_is_not_read_for_a_record_from_a_generation_that_has_ended() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    // Privacy mode ends the generation and lifts its fence again, which is the state a person who
    // turned privacy mode on and off leaves behind.
    environment
        .module
        .with(|producer| {
            producer.journal_mut().fence(1).expect("a fence");
            producer
                .journal_mut()
                .lift_fence(2)
                .expect("the fence lifts");
            Ok(())
        })
        .expect("a boundary");
    let resolved = environment
        .module
        .resolve_unknown(
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &at(NOW + 120_000),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a reconciliation");
    assert_eq!(resolved, 0);
    assert_eq!(
        gateway.questions(),
        0,
        "nothing from a generation that has ended is presented again"
    );
}

/// KR-REQ-16.13: a receipt carries the same answers a send does, so it carries the same
/// consequences. A token the provider rejected goes out of service whichever call learned of it,
/// and what the answer says was suppressed is recorded either way.
#[test]
fn a_receipt_that_reports_a_rejected_token_takes_the_destination_out_of_service() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![
        SendOutcome::Unknown {
            detail: "the connection was reset".to_owned(),
        },
        SendOutcome::Decided(Box::new(PushDeliveryAck {
            decided_at_ms: TimestampMs::new(NOW + 120_000),
            notification_id: NotificationId::new(Uuid::NIL),
            state: PushDeliveryState::TokenDisabled,
            suppression: Nullable::null(),
        })),
    ]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    environment
        .module
        .resolve_unknown(
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &at(NOW + 120_000),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a reconciliation");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::TokenDisabled);
            let configured = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the destination");
            assert!(
                !configured.enabled,
                "the token is out of service until a native registration proves receipt again"
            );
            Ok(())
        })
        .expect("a read");
}

/// Section 16 stops at expiry, and a renewal is a call that waits. A notification whose deadline
/// passed while the credential was being renewed is settled rather than presented.
#[test]
fn a_notification_that_expires_during_a_renewal_is_not_presented() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::queued();
    let readings = std::sync::atomic::AtomicUsize::new(0);
    // Three readings take the pass up to the renewal; the fourth is the one it takes after the
    // renewal has returned, and by then the notification has expired.
    let clock = || {
        if readings.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
            NOW
        } else {
            NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1
        }
    };
    // A credential inside its renewal window, so the pass renews before it presents anything.
    let credentials = RenewingCredentials {
        held: credential(NOW + 60_000),
        renewed: credential(NOW + 30 * 24 * 60 * 60 * 1000),
    };
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &clock,
        )
        .expect("a pass");
    assert!(
        gateway.sent().is_empty(),
        "nothing is presented after the deadline it was admitted under"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Expired);
            assert!(!record.dispatched);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("renew")),
                "the record says which wait overtook it"
            );
            Ok(())
        })
        .expect("a read");
}

/// A receipt returning retrying preserves the content bytes and schedules receipt polling.
#[test]
fn an_answer_of_retrying_schedules_the_next_status_question() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![
        SendOutcome::Unknown {
            detail: "the connection was reset".to_owned(),
        },
        SendOutcome::Decided(Box::new(PushDeliveryAck {
            decided_at_ms: TimestampMs::new(NOW),
            notification_id: NotificationId::new(uuid(7)),
            state: PushDeliveryState::Retrying,
            suppression: Nullable::null(),
        })),
        SendOutcome::Decided(Box::new(PushDeliveryAck {
            decided_at_ms: TimestampMs::new(NOW),
            notification_id: NotificationId::new(uuid(7)),
            state: PushDeliveryState::Queued,
            suppression: Nullable::null(),
        })),
    ]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");

    let held_request = environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(record.content.is_none());
            Ok(record.notification_id)
        })
        .expect("a read");

    // The gateway answers that it is still retrying the provider.
    let resolved = environment
        .module
        .resolve_unknown(
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &at(NOW + 60_000),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a receipt pass");
    assert_eq!(resolved, 0, "retrying is not settled yet");
    assert_eq!(gateway.questions(), 1);

    environment
        .module
        .with(|producer| {
            let record = producer
                .journal()
                .delivery(held_request)
                .expect("a read")
                .expect("the record");
            assert_eq!(record.state, DeliveryState::Retrying);
            assert!(
                record.content.is_none(),
                "and nothing presentable is kept: the next question carries the identifier"
            );
            Ok(())
        })
        .expect("a read");

    // The next pass claims the scheduled question, and the gateway now answers queued.
    let attempted = environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW + 10 * 60 * 1000),
        )
        .expect("a pass");
    assert_eq!(attempted, 1);
    assert_eq!(gateway.questions(), 2, "the receipt was polled again");

    environment
        .module
        .with(|producer| {
            let record = producer
                .journal()
                .delivery(held_request)
                .expect("a read")
                .expect("the record");
            assert_eq!(record.state, DeliveryState::Accepted);
            assert_eq!(record.content, None, "content removed after settlement");
            Ok(())
        })
        .expect("a read");
}

/// A status question is not put while the journal is privacy-fenced.
#[test]
fn a_status_question_is_refused_while_privacy_fenced() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");

    // Open privacy generation (fences outbox).
    environment
        .module
        .with(|producer| {
            use kr_worker::privacy::PrivacyMode;
            let mut mode = PrivacyMode::new();
            mode.open_generation(TimestampMs::new(NOW + 1));
            let mut outbox =
                kr_delivery::privacy::DeliveryOutbox::over(producer.journal_mut(), NOW + 1);
            mode.apply(&mut [&mut outbox], TimestampMs::new(NOW + 1));
            Ok(())
        })
        .expect("privacy pass");

    // The pass is refused while fenced, and nothing is asked of anyone.
    let resolved = environment
        .module
        .resolve_unknown(
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &at(NOW + 2),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a status pass");
    assert_eq!(resolved, 0);
    assert_eq!(
        gateway.questions(),
        0,
        "no receipt request sent while fenced"
    );
}

/// KR-REQ-16.12: section 16 stops at expiry, and a pass reads the clock again before each
/// dispatch rather than acting on the figure it started with.
#[test]
fn a_delivery_whose_expiry_arrives_during_the_pass_is_settled_without_sending() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "an approval is waiting");
    take_and_produce(&environment, &notice, std::slice::from_ref(&destination), 1);
    let gateway = GatewayDouble::queued();
    // The outbox is read while the notification is still worth delivering, and the pass reaches
    // the claim after its expiry: the clock it reads there is the one that decides.
    let attempted = environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &ticking(NOW, NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1),
        )
        .expect("a pass");
    assert_eq!(attempted, 0, "nothing was attempted");
    assert!(
        gateway.sent().is_empty(),
        "an expired notification is settled rather than presented"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Expired);
            assert_eq!(record.content, None, "an expired record keeps no bytes");
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.12 and section 23: an unknown outcome is recorded as unknown and never retried.
#[test]
fn an_unknown_outcome_is_recorded_and_left_alone() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset after the body was written".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(
                producer.journal().due(NOW, 10).expect("a read").is_empty(),
                "nothing picks it up again on its own"
            );
            Ok(())
        })
        .expect("a read");
    // A second pass sends nothing at all.
    assert_eq!(
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(NOW + 60_000),
            )
            .expect("a pass"),
        0
    );
    assert_eq!(gateway.sent().len(), 1);
}

/// KR-REQ-16.12: a credential inside its renewal window is renewed rather than left to expire.
#[test]
fn a_credential_close_to_expiry_is_renewed_before_it_is_used() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    // Two days left, inside section 16's seven-day renewal window.
    let credentials = held(NOW + 2 * 24 * 60 * 60 * 1000);
    let renewal = Arc::new(UnreachableRenewal::default());
    credentials.attach_renewal(Arc::clone(&renewal) as Arc<dyn CredentialRenewal>);
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &SilentStatus,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert_eq!(
        renewal.asked(),
        vec![PushSenderRecordId::new(uuid(3))],
        "the host renews rather than delivering under a credential about to expire"
    );
}

/// KR-REQ-16.12: a 403 is renewed rather than retried.
#[test]
fn a_refused_credential_is_renewed_rather_than_presented_again() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Forbidden {
        detail: "FORBIDDEN".to_owned(),
    }]);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let renewal = Arc::new(UnreachableRenewal::default());
    credentials.attach_renewal(Arc::clone(&renewal) as Arc<dyn CredentialRenewal>);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert_eq!(gateway.sent().len(), 1, "it is not presented again at once");
    assert_eq!(renewal.asked().len(), 1);
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Retrying);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("renewed"))
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.12: a notification the gateway is holding is asked about rather than presented as
/// new work, and what the next attempt is survives a restart because the journal holds it.
#[test]
fn a_notification_the_gateway_is_holding_is_asked_about_rather_than_sent_again() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Decided(Box::new(PushDeliveryAck {
        decided_at_ms: TimestampMs::new(NOW),
        notification_id: NotificationId::new(uuid(7)),
        state: PushDeliveryState::Retrying,
        suppression: Nullable::null(),
    }))]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert_eq!(gateway.questions(), 0, "the first attempt is a delivery");

    // The module is opened again over the same journal, so nothing is remembered in memory.
    let reopened = DeliveryModule::open_at(
        &environment.path,
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    reopened
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW + 10 * 60 * 1000),
        )
        .expect("a pass");
    assert_eq!(
        gateway.questions(),
        1,
        "the second attempt reads the decision the gateway already holds"
    );
    reopened
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.13: a status question that has to wait for a renewal is still a status question.
/// The renewal fails, the record keeps its question and stays due, and once a renewal succeeds
/// the question is asked and answered. Nothing is presented a second time, and the record never
/// needed its request to be asked about.
#[test]
fn a_status_question_that_waits_for_a_renewal_is_asked_once_the_renewal_succeeds() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    // The gateway takes the notification and is retrying the provider itself.
    let gateway = GatewayDouble::answering(vec![SendOutcome::Decided(Box::new(PushDeliveryAck {
        decided_at_ms: TimestampMs::new(NOW),
        notification_id: NotificationId::new(uuid(7)),
        state: PushDeliveryState::Retrying,
        suppression: Nullable::null(),
    }))]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert_eq!(gateway.sent().len(), 1);

    // When the question is due the credential is inside its renewal window, and the first
    // renewal fails.
    let credentials = FlakyRenewal {
        held: credential(NOW + 60 * 60 * 1000),
        renewed: credential(NOW + 30 * 24 * 60 * 60 * 1000),
        failures_left: Mutex::new(1),
    };
    let first = NOW + 10 * 60 * 1000;
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(first),
        )
        .expect("a pass");
    assert_eq!(
        gateway.questions(),
        0,
        "nothing is asked under a credential owed a renewal"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Retrying);
            assert!(record.content.is_none(), "a question needs no request");
            assert!(
                record.detail.as_deref().is_some_and(
                    |detail| detail.contains("before this host asks what became of it")
                ),
                "it says what it is waiting for: {:?}",
                record.detail
            );
            assert_eq!(
                producer
                    .journal()
                    .due(first + 10 * 60 * 1000, 10)
                    .expect("a read")
                    .len(),
                1,
                "the question is still due"
            );
            Ok(())
        })
        .expect("a read");

    // The renewal succeeds on the next attempt, and the question is asked and answered.
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(first + 10 * 60 * 1000),
        )
        .expect("a pass");
    assert_eq!(gateway.questions(), 1);
    assert_eq!(
        gateway.sent().len(),
        1,
        "nothing was presented a second time"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            assert_eq!(producer.journal().outstanding().expect("a count"), 0);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.12: a refused credential is renewed *before* anything is presented again, and a
/// renewal that has not happened stops the attempt rather than presenting the old bearer.
#[test]
fn a_delivery_is_not_presented_again_until_the_renewal_has_happened() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Forbidden {
        detail: "FORBIDDEN".to_owned(),
    }]);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert_eq!(gateway.sent().len(), 1);

    // The next attempt comes round, and this host still has no renewed credential.
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &credentials,
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW + 10 * 60 * 1000),
        )
        .expect("a pass");
    assert_eq!(
        gateway.sent().len(),
        1,
        "the credential the gateway refused is not presented again"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Retrying);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail
                        .contains("has to be renewed before this is presented again")),
                "it says what it is waiting for: {:?}",
                record.detail
            );
            assert!(!record.dispatched, "nothing left this host");
            Ok(())
        })
        .expect("a read");
}

/// Longer than the longest backoff between two attempts, so a look at this distance finds a
/// notification due however many attempts it has used.
const LONGER_THAN_ANY_BACKOFF_MS: u64 = kr_delivery::push::MAX_BACKOFF_MS + 60_000;

/// A renewal at a gateway that refuses it until it is told to answer, and counts the asks.
#[derive(Debug, Default)]
struct RenewalThatWaitsToBeAllowed {
    allowed: std::sync::atomic::AtomicBool,
    asked: Mutex<u32>,
}

impl RenewalThatWaitsToBeAllowed {
    fn asked(&self) -> u32 {
        *self.asked.lock().expect("the double is not poisoned")
    }

    fn allow(&self) {
        self.allowed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl CredentialRenewal for RenewalThatWaitsToBeAllowed {
    fn renew(&self, held: &PushDeliveryCredential) -> Result<PushDeliveryCredential, String> {
        *self.asked.lock().expect("the double is not poisoned") += 1;
        if !self.allowed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("the gateway refused the renewal (403)".to_owned());
        }
        Ok(PushDeliveryCredential {
            secret: SecretBytes32::from_bytes([0xee; 32]),
            expires_at_ms: TimestampMs::new(NOW + 30 * 24 * 60 * 60 * 1000),
            revision: kr_protocol::ids::PushSenderRevision::new(held.revision.get() + 1),
            ..held.clone()
        })
    }
}

/// KR-REQ-16.09, KR-REQ-16.12: a notification whose credential has expired and cannot be renewed
/// yet waits for the renewal without using up its attempts. The gateway is asked once and refuses,
/// and for as long as the host waits to ask again, every look at the notification leaves it as it
/// was: pending, one attempt used, nothing presented, the gateway not asked. When the renewal
/// succeeds, after a new bearer from the device, the notification goes out. The control for the
/// first half is the same notification the first time: that look is the one that asked, and it
/// used its attempt.
#[test]
fn a_notification_waiting_for_a_renewal_keeps_its_attempts_and_goes_out_once_the_renewal_succeeds()
{
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let credentials = HeldCredentials::new();
    credentials.hold(credential(NOW - 1));
    let renewal = Arc::new(RenewalThatWaitsToBeAllowed::default());
    credentials.attach_renewal(Arc::clone(&renewal) as Arc<dyn CredentialRenewal>);
    let gateway = GatewayDouble::queued();
    let pass = |now_ms: u64| {
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &credentials,
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(now_ms),
            )
            .expect("a pass")
    };
    let record = || {
        environment
            .module
            .with(|producer| Ok(producer.journal().deliveries().expect("a read").remove(0)))
            .expect("a read")
    };

    // The control: the look that asked the gateway is an attempt.
    assert_eq!(pass(NOW), 1);
    assert_eq!(renewal.asked(), 1);
    assert_eq!(record().attempts, 1);

    // Far more looks than the notification has attempts, each further on than any backoff.
    let attempts = kr_delivery::push::MAX_ATTEMPTS;
    let mut now_ms = NOW;
    for look in 1..=attempts * 3 {
        now_ms += LONGER_THAN_ANY_BACKOFF_MS;
        let before = record();
        assert_eq!(
            before.state,
            DeliveryState::Retrying,
            "still pending before look {look}: {:?}",
            before.detail
        );
        assert_eq!(pass(now_ms), 1, "the notification is looked at");
    }
    let waiting = record();
    assert_eq!(waiting.state, DeliveryState::Retrying);
    assert_eq!(waiting.attempts, 1, "no look since the ask used an attempt");
    assert_eq!(
        renewal.asked(),
        1,
        "the gateway is not asked while the host waits"
    );
    assert!(gateway.sent().is_empty(), "nothing was presented");
    assert!(!waiting.dispatched, "nothing left this host");
    assert!(
        waiting
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("asks again in")),
        "it says what it is waiting for: {:?}",
        waiting.detail
    );

    // A bearer arrives and the gateway renews again: the notification goes out.
    renewal.allow();
    let mut fresh = credential(NOW + 30 * 24 * 60 * 60 * 1000);
    fresh.secret = SecretBytes32::from_bytes([0xaa; 32]);
    fresh.revision = kr_protocol::ids::PushSenderRevision::new(2);
    credentials.keep(fresh).expect("the bearer is kept");
    now_ms += LONGER_THAN_ANY_BACKOFF_MS;
    assert_eq!(pass(now_ms), 1);
    assert_eq!(gateway.sent().len(), 1, "presented once the bearer arrived");
    assert_eq!(record().state, DeliveryState::Accepted);
}

/// KR-REQ-16.13: a status question that waits for a renewal is looked at again without putting a
/// question to the gateway, so it does not spend the pass's share of the gateway's allowance for
/// questions either. The share here is one place: every look finds it, because each look gives
/// back what it took, and the question is put, and takes the place, when the renewal has happened.
/// Without the give-back the second look finds no place and the pass leaves the question alone.
#[test]
fn a_status_question_waiting_for_a_renewal_gives_its_place_in_the_allowance_back() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    // Inside the renewal window, so the question has to renew first, and the gateway refuses.
    let credentials = held(NOW + 2 * 24 * 60 * 60 * 1000);
    let renewal = Arc::new(RenewalThatWaitsToBeAllowed::default());
    credentials.attach_renewal(Arc::clone(&renewal) as Arc<dyn CredentialRenewal>);
    let gateway = GatewayDouble::answering(vec![gateway_retrying()]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let asked = Arc::new(DeliveringGateway::retrying());
    let one_place = kr_controller::push::status::StatusAllowance {
        burst: 1,
        per_hour: 1,
    };
    let (status, _) = status_shares(&asked, &runtime, one_place, one_place);
    let pass = |now_ms: u64| {
        environment
            .module
            .run_due(
                &gateway,
                &status,
                &credentials,
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(now_ms),
            )
            .expect("a pass")
    };
    // The gateway takes it and goes on retrying: what is due next is a question about it.
    assert_eq!(pass(NOW), 1);
    assert_eq!(renewal.asked(), 1, "the renewal ahead of need was refused");
    let mut now_ms = NOW;
    for _ in 0..20 {
        now_ms += LONGER_THAN_ANY_BACKOFF_MS;
        assert_eq!(pass(now_ms), 1, "the look finds the one place every time");
    }
    assert!(asked.questions().is_empty(), "no question was put");

    // A fresh bearer arrives, outside the renewal window, so the question needs no renewal: it is
    // put.
    renewal.allow();
    let mut fresh = credential(NOW + 30 * 24 * 60 * 60 * 1000);
    fresh.secret = SecretBytes32::from_bytes([0xaa; 32]);
    fresh.revision = kr_protocol::ids::PushSenderRevision::new(2);
    credentials.keep(fresh).expect("the bearer is kept");
    now_ms += LONGER_THAN_ANY_BACKOFF_MS;
    assert_eq!(pass(now_ms), 1);
    assert_eq!(asked.questions().len(), 1, "the question is put");
    assert_eq!(renewal.asked(), 1, "and no second renewal was asked");
}

/// A renewal that takes long and then fails: what it does while it waits is the test's.
struct FailingRenewal<F: Fn() + Send + Sync>(F);

impl<F: Fn() + Send + Sync> std::fmt::Debug for FailingRenewal<F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FailingRenewal")
    }
}

impl<F: Fn() + Send + Sync> CredentialRenewal for FailingRenewal<F> {
    fn renew(&self, _held: &PushDeliveryCredential) -> Result<PushDeliveryCredential, String> {
        (self.0)();
        Err("the gateway could not be reached".to_owned())
    }
}

/// KR-REQ-16.12: what a failed renewal leaves is decided from what is held when it returns, not
/// from what was held when it began. The renewal ahead of need that fails leaves a bearer that
/// works to carry the notification; but a renewal is a call that waits, and a bearer that expires
/// meanwhile is not presented, and neither is one the host let go of meanwhile: the notification
/// waits for a renewal in the first case and settles as revoked in the second. The control is the
/// same renewal failing without either happening: the bearer held is presented.
#[test]
fn a_bearer_that_expires_or_is_let_go_of_while_a_renewal_waits_is_not_presented() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    for happens in [
        "nothing",
        "the bearer expires",
        "the authorisation is let go of",
    ] {
        let environment = environment();
        let destination = push_destination(&environment, true);
        environment
            .module
            .configure(&destination)
            .expect("a destination");
        take_and_produce(
            &environment,
            &notice(1, "an approval is waiting"),
            std::slice::from_ref(&destination),
            1,
        );
        // Inside the renewal window and a minute from its end.
        let credentials = Arc::new(HeldCredentials::new());
        credentials.hold(credential(NOW + 60_000));
        let clock_ms = Arc::new(AtomicU64::new(NOW));
        credentials.attach_renewal(Arc::new(FailingRenewal({
            let (credentials, clock_ms) = (Arc::clone(&credentials), Arc::clone(&clock_ms));
            move || match happens {
                "the bearer expires" => clock_ms.store(NOW + 120_000, SeqCst),
                "the authorisation is let go of" => {
                    credentials
                        .forget(PushSenderRecordId::new(uuid(3)))
                        .expect("forgotten");
                }
                _ => {}
            }
        })) as Arc<dyn CredentialRenewal>);
        let gateway = GatewayDouble::queued();
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                credentials.as_ref(),
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &{
                    let clock_ms = Arc::clone(&clock_ms);
                    move || clock_ms.load(SeqCst)
                },
            )
            .expect("a pass");
        let record = environment
            .module
            .with(|producer| Ok(producer.journal().deliveries().expect("a read").remove(0)))
            .expect("a read");
        match happens {
            "nothing" => {
                assert_eq!(gateway.sent().len(), 1, "the bearer held carries it");
                assert_eq!(record.state, DeliveryState::Accepted);
            }
            "the bearer expires" => {
                assert!(gateway.sent().is_empty(), "{happens}: nothing is presented");
                assert_eq!(record.state, DeliveryState::Retrying, "{:?}", record.detail);
                assert!(
                    record
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.contains("has to be renewed")),
                    "{:?}",
                    record.detail
                );
            }
            _ => {
                assert!(gateway.sent().is_empty(), "{happens}: nothing is presented");
                assert_eq!(record.state, DeliveryState::Revoked, "{:?}", record.detail);
            }
        }
    }
}

/// KR-REQ-16.12: the burst is admitted, the rest collapse, and every request is retained.
#[test]
fn the_host_collapses_its_own_excess_and_keeps_every_request() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    for number in 1..=25u64 {
        take_and_produce(
            &environment,
            &notice(number, "an approval is waiting"),
            std::slice::from_ref(&destination),
            number,
        );
    }
    environment
        .module
        .with(|producer| {
            let records = producer.journal().deliveries().expect("a read");
            assert_eq!(records.len(), 25, "every request is retained");
            let collapsed = records
                .iter()
                .filter(|record| record.state == DeliveryState::Collapsed)
                .count();
            assert_eq!(collapsed, 4);
            let suppressed = records
                .iter()
                .filter(|record| record.suppression.is_some())
                .count();
            assert_eq!(
                suppressed, 5,
                "the update and the four that collapsed into it"
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-24.12: budgets, cursors and queued work survive a restart.
#[test]
fn the_journal_comes_back_with_its_work_and_its_account() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let path = environment.path.clone();
    // The directory outlives the module, because what is under test is reopening the file rather
    // than what a removed directory does.
    let directory = environment._directory;
    drop(environment.module);

    let reopened = DeliveryModule::open_at(
        &path,
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    reopened
        .with(|producer| {
            assert_eq!(producer.journal().due(NOW, 10).expect("a read").len(), 1);
            assert_eq!(producer.journal().deliveries().expect("a read").len(), 1);
            assert!(
                producer
                    .journal()
                    .budget(&DestinationId::new("phone").expect("an identifier"))
                    .expect("a read")
                    .is_some(),
                "the destination's spent allowance came back with it"
            );
            Ok(())
        })
        .expect("a read");
    drop(directory);
}

/// KR-REQ-24.12: a restart records an attempt that was on the wire as an unknown outcome.
#[test]
fn a_restart_records_what_was_in_flight_as_unknown_and_resumes_only_what_is_authorised() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    // An attempt that never came back: the claim says in flight and this host stops.
    claim_first(&environment, NOW);

    let reconciled = environment
        .module
        .reconcile(
            std::slice::from_ref(&destination),
            &Granted(BTreeSet::new()),
            &|_| true,
            NOW + 1_000,
        )
        .expect("a reconciliation");
    assert_eq!(reconciled, 1);
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-24.12: an authorisation that ended is revoked rather than resumed - and that is a
/// statement about queued work, not about an attempt that was already on the wire.
#[test]
fn a_restart_revokes_what_is_no_longer_authorised() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    environment
        .module
        .reconcile(
            std::slice::from_ref(&destination),
            &Granted(BTreeSet::new()),
            &|_| false,
            NOW + 1_000,
        )
        .expect("a reconciliation");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Revoked);
            assert!(!record.dispatched, "nothing had left this host");
            assert_eq!(record.content, None, "the bytes go with the revocation");
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-24.12: an attempt that was on the wire has an unknown outcome, and an authorisation
/// that has since ended does not turn it into a revocation. A revocation is not evidence about
/// delivery.
#[test]
fn an_interrupted_send_is_unknown_even_when_its_authority_ended() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    claim_first(&environment, NOW);
    environment
        .module
        .reconcile(
            std::slice::from_ref(&destination),
            &Granted(BTreeSet::new()),
            &|_| false,
            NOW + 1_000,
        )
        .expect("a reconciliation");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(record.dispatched, "it was on the wire");
            assert!(record.detail.as_deref().is_some_and(|detail| {
                detail.contains("what became of the attempt is still unknown")
            }));
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-25.23 and 19.06: an external message says its recipients can read it.
#[test]
fn an_external_message_never_claims_to_be_private() {
    let environment = environment();
    let destination = webhook(Idempotency::Supported {
        field: "Idempotency-Key".to_owned(),
    });
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "a command failed");
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Granted([session()].into_iter().collect()),
                    &[kr_delivery::external::ContentLine {
                        session_id: Some(session()),
                        produced_at_ms: Some(NOW - 1_000),
                        text: "the build failed".to_owned(),
                    }],
                    NOW,
                )
                .expect("a message");
            Ok(())
        })
        .expect("the producer");
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted([session()].into_iter().collect()),
            &at(NOW),
        )
        .expect("a pass");
    let sent = external.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].body.contains("does not make it private"));
    assert!(sent[0].body.contains("the build failed"));
}

/// KR-REQ-25.24: a destination with no idempotent identifier marks the uncertainty.
#[test]
fn a_destination_without_an_idempotent_identifier_is_not_sent_to_twice() {
    let environment = environment();
    let destination = webhook(Idempotency::Unsupported);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "a command failed");
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Granted([session()].into_iter().collect()),
                    &[],
                    NOW,
                )
                .expect("a message");
            Ok(())
        })
        .expect("the producer");
    let external = ExternalDouble::answering(vec![ExternalOutcome::Unknown {
        detail: "the connection was reset".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted([session()].into_iter().collect()),
            &at(NOW),
        )
        .expect("a pass");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::DuplicateUncertain);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("could deliver it twice"))
            );
            Ok(())
        })
        .expect("a read");
    assert_eq!(external.sent().len(), 1, "it is not sent again");
}

/// KR-REQ-18.08: an endpoint edited after admission is another recipient, and content admitted
/// for the first one does not reach it.
#[test]
fn a_destination_whose_endpoint_changed_after_admission_is_not_sent_to() {
    let environment = environment();
    let destination = webhook(Idempotency::Unsupported);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "a command failed");
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Granted([session()].into_iter().collect()),
                    &[],
                    NOW,
                )
                .expect("a message");
            Ok(())
        })
        .expect("the producer");
    // Somebody points the same configured destination at another address.
    let mut moved = destination.clone();
    moved.destination = Destination::External(ExternalDestination {
        kind: DestinationKind::Webhook,
        endpoint: "https://elsewhere.invalid/hook".to_owned(),
        idempotency: Idempotency::Unsupported,
        credential: None,
    });
    environment.module.configure(&moved).expect("a destination");
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted([session()].into_iter().collect()),
            &at(NOW),
        )
        .expect("a pass");
    assert!(
        external.sent().is_empty(),
        "nothing reaches an address the message was not admitted for"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Revoked);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("not the destination configured now"))
            );
            Ok(())
        })
        .expect("a read");
}

/// The claim is what admits a dispatch, so the destination it validated is the destination the
/// message goes to. A configuration edited while the pass is running reaches the next claim, which
/// refuses it; it never redirects the message this pass already claimed.
#[test]
fn a_pass_sends_to_the_destination_its_claim_validated() {
    let environment = environment();
    let destination = webhook(Idempotency::Unsupported);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "a command failed"),
        std::slice::from_ref(&destination),
        1,
    );
    let external = ExternalDouble::answering(Vec::new());
    let readings = std::sync::atomic::AtomicUsize::new(0);
    // The third reading is the one the pass takes after it has claimed the row and before it
    // sends, which is exactly the window an edit would have to land in.
    let clock = || {
        if readings.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 2 {
            let mut moved = webhook(Idempotency::Unsupported);
            moved.destination = Destination::External(ExternalDestination {
                kind: DestinationKind::Webhook,
                endpoint: "https://elsewhere.invalid/hook".to_owned(),
                idempotency: Idempotency::Unsupported,
                credential: None,
            });
            environment.module.configure(&moved).expect("the edit");
        }
        NOW
    };
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted(BTreeSet::new()),
            &clock,
        )
        .expect("a pass");
    assert_eq!(
        external.endpoints(),
        vec!["https://example.invalid/hook".to_owned()],
        "the message went where the claim said it may go"
    );
    assert!(
        readings.load(std::sync::atomic::Ordering::Relaxed) > 2,
        "the edit landed in the window it was aimed at"
    );
}

/// A secret store that stops the first read made while it is armed until the test lets it go,
/// which is how a test holds a pass in the middle of reading a credential.
struct SecretsThatCanBeHeld {
    inner: kr_crypto::store::MemoryStore,
    armed: std::sync::atomic::AtomicBool,
    reading: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl kr_crypto::store::SecretStore for SecretsThatCanBeHeld {
    fn set(&self, name: &kr_crypto::store::SecretName, secret: &[u8]) -> kr_crypto::Result<()> {
        self.inner.set(name, secret)
    }

    fn get(
        &self,
        name: &kr_crypto::store::SecretName,
    ) -> kr_crypto::Result<Option<kr_crypto::secret::SecretVec>> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.reading
                .lock()
                .expect("not poisoned")
                .send(())
                .expect("the test is waiting");
            self.release
                .lock()
                .expect("not poisoned")
                .recv()
                .expect("the test lets the read go");
        }
        self.inner.get(name)
    }

    fn delete(&self, name: &kr_crypto::store::SecretName) -> kr_crypto::Result<()> {
        self.inner.delete(name)
    }

    fn describe(&self) -> String {
        "a store a test can hold".to_owned()
    }
}

/// Grants what `Granted` does until the test takes the grant away.
#[derive(Debug)]
struct Revocable {
    revoked: Arc<std::sync::atomic::AtomicBool>,
}

impl RecipientAuthority for Revocable {
    fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
        (!self.revoked.load(std::sync::atomic::Ordering::SeqCst))
            .then(|| Granted(BTreeSet::new()).scope())
    }

    fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
        (!self.revoked.load(std::sync::atomic::Ordering::SeqCst))
            .then(|| Granted(BTreeSet::new()).scope())
    }
}

/// KR-REQ-25.23: a message to an external destination is sent only while its recipient's grant
/// stands and before the notification expires, and both are asked again after the credential is
/// read from the secret store, which can take as long as the store does. A grant that ends, or a
/// deadline that passes, while the credential is being read sends nothing and says why. The
/// control is the same pass with neither happening, which sends.
#[test]
fn a_grant_that_ends_or_a_deadline_that_passes_while_a_credential_is_read_sends_nothing() {
    for happens in ["nothing", "the grant ends", "the notification expires"] {
        let (reading, reads) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let store = Arc::new(SecretsThatCanBeHeld {
            inner: kr_crypto::store::MemoryStore::new(),
            armed: std::sync::atomic::AtomicBool::new(false),
            reading: Mutex::new(reading),
            release: Mutex::new(released),
        });
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("delivery.sqlite3");
        let module = DeliveryModule::open_at(
            &path,
            kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            kr_controller::push::secrets::DestinationSecrets::new(
                Arc::clone(&store) as Arc<dyn kr_crypto::store::SecretStore>,
                kr_protocol::ids::EnvironmentId::new(uuid(0xee)),
            ),
        )
        .expect("a delivery module");
        let environment = Environment {
            module,
            device_preview: kr_crypto::keys::NotificationPreviewKeyPair::generate()
                .expect("a keypair"),
            _directory: directory,
            path,
        };
        let id = DestinationId::new("chat").expect("an identifier");
        environment
            .module
            .store_secret(
                &id,
                &kr_protocol::delivery::DestinationSecret::Slack {
                    webhook_url: kr_protocol::delivery::SecretText::new(
                        "https://hooks.slack.com/services/T000/B000/not-a-real-hook",
                    )
                    .expect("a credential"),
                },
            )
            .expect("the credential is kept");
        let destination = DestinationRecord {
            id,
            destination: Destination::External(ExternalDestination {
                kind: DestinationKind::Slack,
                endpoint: "#alerts".to_owned(),
                idempotency: Idempotency::Unsupported,
                credential: None,
            }),
            rule: Some(DeliveryRule {
                name: "on a failed command".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(NOW),
        };
        environment
            .module
            .configure(&destination)
            .expect("a destination");
        // Configuration writes the stamp of the credential kept, so the notification is admitted
        // for the record as it was stored.
        let destination = environment
            .module
            .with(|producer| {
                Ok(producer
                    .journal()
                    .destination(&destination.id)
                    .expect("a read"))
            })
            .expect("a read")
            .expect("the destination");
        take_and_produce(
            &environment,
            &notice(1, "a command failed"),
            std::slice::from_ref(&destination),
            1,
        );

        let external = ExternalDouble::answering(Vec::new());
        let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let clock_ms = Arc::new(std::sync::atomic::AtomicU64::new(NOW));
        let authority = Revocable {
            revoked: Arc::clone(&revoked),
        };
        store.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        std::thread::scope(|scope| {
            let pass = scope.spawn(|| {
                environment
                    .module
                    .run_due(
                        &GatewayDouble::queued(),
                        &GatewayDouble::queued(),
                        &held(NOW + 30 * 24 * 60 * 60 * 1000),
                        &external,
                        &authority,
                        &{
                            let clock_ms = Arc::clone(&clock_ms);
                            move || clock_ms.load(std::sync::atomic::Ordering::SeqCst)
                        },
                    )
                    .expect("a pass")
            });
            reads
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the pass is reading the credential");
            match happens {
                "the grant ends" => revoked.store(true, std::sync::atomic::Ordering::SeqCst),
                "the notification expires" => clock_ms.store(
                    NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1,
                    std::sync::atomic::Ordering::SeqCst,
                ),
                _ => {}
            }
            release.send(()).expect("the pass is waiting");
            pass.join().expect("the pass finished");
        });

        let record = environment
            .module
            .with(|producer| Ok(producer.journal().deliveries().expect("a read").remove(0)))
            .expect("a read");
        if happens == "nothing" {
            assert_eq!(external.sent().len(), 1, "the control sends");
            assert_eq!(record.state, DeliveryState::Accepted);
        } else {
            assert!(external.sent().is_empty(), "{happens}: nothing is sent");
            let (state, said) = if happens == "the grant ends" {
                (DeliveryState::Revoked, "recipient's authority")
            } else {
                (DeliveryState::Expired, "expired")
            };
            assert_eq!(record.state, state, "{happens}");
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains(said)),
                "{:?}",
                record.detail
            );
        }
    }
}

/// A secret store that counts what is written to it and can be told to refuse writes.
struct RecordingStore {
    inner: kr_crypto::store::MemoryStore,
    changes: std::sync::atomic::AtomicU64,
    refuse_writes: std::sync::atomic::AtomicBool,
    /// Writes, then reports a failure, as a store does that fails at its last step.
    fail_after_writing: std::sync::atomic::AtomicBool,
}

impl RecordingStore {
    fn new() -> Self {
        Self {
            inner: kr_crypto::store::MemoryStore::new(),
            changes: std::sync::atomic::AtomicU64::new(0),
            refuse_writes: std::sync::atomic::AtomicBool::new(false),
            fail_after_writing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// How many writes and deletions the store has been asked for.
    fn changes(&self) -> u64 {
        self.changes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_crypto::store::SecretStore for RecordingStore {
    fn set(&self, name: &kr_crypto::store::SecretName, secret: &[u8]) -> kr_crypto::Result<()> {
        self.changes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.refuse_writes.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(kr_crypto::CryptoError::SecretStore {
                message: "this store refuses writes".to_owned(),
            });
        }
        self.inner.set(name, secret)?;
        if self
            .fail_after_writing
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(kr_crypto::CryptoError::SecretStore {
                message: "this store failed at its last step".to_owned(),
            });
        }
        Ok(())
    }

    fn get(
        &self,
        name: &kr_crypto::store::SecretName,
    ) -> kr_crypto::Result<Option<kr_crypto::secret::SecretVec>> {
        self.inner.get(name)
    }

    fn delete(&self, name: &kr_crypto::store::SecretName) -> kr_crypto::Result<()> {
        self.changes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.delete(name)
    }

    fn describe(&self) -> String {
        "a store that counts its changes".to_owned()
    }
}

/// A Slack destination named `name`, sending to `endpoint`.
fn slack_destination(name: &str, endpoint: &str) -> DestinationRecord {
    DestinationRecord {
        id: DestinationId::new(name).expect("an identifier"),
        destination: Destination::External(ExternalDestination {
            kind: DestinationKind::Slack,
            endpoint: endpoint.to_owned(),
            idempotency: Idempotency::Unsupported,
            credential: None,
        }),
        rule: Some(DeliveryRule {
            name: "on a failed command".to_owned(),
            grant_id: None,
        }),
        enabled: true,
        configured_at_ms: TimestampMs::new(NOW),
    }
}

fn slack_credential(text: &str) -> kr_protocol::delivery::DestinationSecret {
    kr_protocol::delivery::DestinationSecret::Slack {
        webhook_url: kr_protocol::delivery::SecretText::new(text).expect("a credential"),
    }
}

/// A delivery module over `store`, with its journal in a directory the caller keeps.
fn module_over(store: &Arc<RecordingStore>, directory: &tempfile::TempDir) -> DeliveryModule {
    DeliveryModule::open_at(
        &directory.path().join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        kr_controller::push::secrets::DestinationSecrets::new(
            Arc::clone(store) as Arc<dyn kr_crypto::store::SecretStore>,
            kr_protocol::ids::EnvironmentId::new(uuid(0xee)),
        ),
    )
    .expect("a delivery module")
}

fn kept_under(
    store: &Arc<RecordingStore>,
    name: &str,
) -> Option<kr_controller::push::secrets::HeldSecret> {
    kr_controller::push::secrets::DestinationSecrets::new(
        Arc::clone(store) as Arc<dyn kr_crypto::store::SecretStore>,
        kr_protocol::ids::EnvironmentId::new(uuid(0xee)),
    )
    .get(&DestinationId::new(name).expect("an identifier"))
    .expect("a read")
}

/// KR-REQ-25.23: a credential given with a configuration is kept only once the record stands. The record
/// is written first, under the admission the journal asks once its lock is held, and the credential
/// is kept only after the record stands, so a refusal there, like a refusal of the record itself,
/// asks nothing of the secret store: a destination being replaced goes on with the credential and
/// the stamp it had, and a first configuration leaves nothing kept. The control is the same
/// configuration admitted, which replaces both.
#[test]
fn a_configuration_the_write_refuses_asks_nothing_of_the_credential_store() {
    let (first, second) = (
        "https://hooks.slack.com/services/T000/B000/first-credential",
        "https://hooks.slack.com/services/T000/B000/second-credential",
    );
    let store = Arc::new(RecordingStore::new());
    let directory = tempfile::tempdir().expect("a directory");
    let module = module_over(&store, &directory);
    let refusal = || -> kr_controller::error::Result<()> {
        Err(kr_controller::error::ControllerError::PermissionDenied {
            detail: "the grant stopped standing".to_owned(),
        })
    };

    assert!(
        module
            .configure_with_secret_if(
                &slack_destination("chat", "first"),
                &slack_credential(first),
                &|| Ok(())
            )
            .expect("the first configuration")
    );
    let original = kept_under(&store, "chat").expect("the credential is kept");

    // A replacement the write refuses, and a first configuration the write refuses.
    let before = store.changes();
    module
        .configure_with_secret_if(
            &slack_destination("chat", "second"),
            &slack_credential(second),
            &refusal,
        )
        .expect_err("the write is refused");
    module
        .configure_with_secret_if(
            &slack_destination("fresh", "second"),
            &slack_credential(second),
            &refusal,
        )
        .expect_err("the write is refused");
    assert_eq!(
        store.changes(),
        before,
        "a refused configuration wrote nothing to the credential store and deleted nothing"
    );
    let after = kept_under(&store, "chat").expect("the credential is still kept");
    assert_eq!(after.stamp, original.stamp, "under the stamp it had");
    assert_eq!(after.secret, original.secret, "and unchanged");
    assert!(
        kept_under(&store, "fresh").is_none(),
        "nothing is kept for a refused first"
    );
    let record = module
        .with(|producer| {
            Ok(producer
                .journal()
                .destination(&DestinationId::new("chat").expect("an identifier"))
                .expect("a read"))
        })
        .expect("a read")
        .expect("the destination");
    let Destination::External(external) = &record.destination else {
        panic!("an external destination");
    };
    assert_eq!(external.endpoint, "first");
    assert_eq!(external.credential.as_ref(), Some(&original.stamp));

    // The control.
    assert!(
        module
            .configure_with_secret_if(
                &slack_destination("chat", "second"),
                &slack_credential(second),
                &|| Ok(())
            )
            .expect("the replacement")
    );
    let replaced = kept_under(&store, "chat").expect("kept");
    assert_ne!(replaced.stamp, original.stamp);
    assert_eq!(replaced.secret, slack_credential(second));

    // A credential of another service than the destination's is refused before anything is kept.
    let mut discord = slack_destination("chat", "second");
    if let Destination::External(external) = &mut discord.destination {
        external.kind = DestinationKind::Discord;
    }
    let before = store.changes();
    module
        .configure_with_secret_if(&discord, &slack_credential(first), &|| Ok(()))
        .expect_err("a Slack credential is not a Discord destination's");
    assert_eq!(store.changes(), before);
    assert_eq!(
        kept_under(&store, "chat").expect("kept").stamp,
        replaced.stamp
    );
}

/// KR-REQ-25.23: a store that writes the credential and then reports a failure leaves a destination
/// that does send, with the credential the record names, and the owner is told it may not: the
/// error says it "may send nothing". The control is the destination's record, which names the
/// stamp the store holds.
#[test]
fn a_credential_the_store_writes_and_then_fails_over_is_at_work_and_the_error_says_it_may_not_be() {
    let store = Arc::new(RecordingStore::new());
    let directory = tempfile::tempdir().expect("a directory");
    let module = module_over(&store, &directory);
    let environment = Environment {
        module,
        device_preview: kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        path: directory.path().join("delivery.sqlite3"),
        _directory: directory,
    };
    store
        .fail_after_writing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = environment
        .module
        .configure_with_secret_if(
            &slack_destination("chat", "#new"),
            &slack_credential("https://hooks.slack.com/services/T000/B000/new-credential"),
            &|| Ok(()),
        )
        .expect_err("the store reports a failure");
    assert!(
        error.to_string().contains("may send nothing"),
        "the owner is told what is known: {error}"
    );

    let id = DestinationId::new("chat").expect("an identifier");
    let configured = environment
        .module
        .with(|producer| Ok(producer.journal().destination(&id).expect("a read")))
        .expect("a read")
        .expect("the destination");
    assert_eq!(
        configured
            .as_external()
            .and_then(|external| external.credential.clone()),
        kept_under(&store, "chat").map(|held| held.stamp),
        "the record names the stamp the store holds"
    );
    take_and_produce(
        &environment,
        &notice(1, "a command failed"),
        std::slice::from_ref(&configured),
        1,
    );
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted(BTreeSet::new()),
            &|| NOW,
        )
        .expect("a pass");
    assert_eq!(
        external.endpoints(),
        vec!["#new".to_owned()],
        "it sends, whatever the error said"
    );
}

/// KR-REQ-25.23: a configuration whose record is written and whose credential the secret store then
/// refuses says so, and the destination it left sends nothing: the record names a credential the
/// store does not hold, and a pass sends only with the credential its record names. Handing the
/// credential over again repairs it, and the next notification is sent to the new endpoint.
#[test]
fn a_credential_the_store_refuses_after_the_record_is_written_leaves_a_destination_that_sends_nothing()
 {
    let store = Arc::new(RecordingStore::new());
    let directory = tempfile::tempdir().expect("a directory");
    let module = module_over(&store, &directory);
    let environment = Environment {
        module,
        device_preview: kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        path: directory.path().join("delivery.sqlite3"),
        _directory: directory,
    };
    let id = DestinationId::new("chat").expect("an identifier");
    environment
        .module
        .configure_with_secret_if(
            &slack_destination("chat", "#old"),
            &slack_credential("https://hooks.slack.com/services/T000/B000/old-credential"),
            &|| Ok(()),
        )
        .expect("the first configuration");
    let old_stamp = kept_under(&store, "chat").expect("kept").stamp;

    store
        .refuse_writes
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = environment
        .module
        .configure_with_secret_if(
            &slack_destination("chat", "#new"),
            &slack_credential("https://hooks.slack.com/services/T000/B000/new-credential"),
            &|| Ok(()),
        )
        .expect_err("the store refuses the credential");
    assert!(
        matches!(error, kr_controller::error::ControllerError::Storage { .. }),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("hand it over again"),
        "the owner is told what to do: {error}"
    );
    assert_eq!(
        kept_under(&store, "chat").expect("kept").stamp,
        old_stamp,
        "the store still holds the earlier credential"
    );
    let record = |environment: &Environment| {
        environment
            .module
            .with(|producer| Ok(producer.journal().destination(&id).expect("a read")))
            .expect("a read")
            .expect("the destination")
    };
    let configured = record(&environment);
    assert_ne!(
        configured
            .as_external()
            .and_then(|external| external.credential.clone()),
        Some(old_stamp),
        "the record names the credential that was not kept"
    );

    let pass = |environment: &Environment, external: &ExternalDouble| {
        environment
            .module
            .run_due(
                &GatewayDouble::queued(),
                &GatewayDouble::queued(),
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                external,
                &Granted(BTreeSet::new()),
                &|| NOW,
            )
            .expect("a pass");
    };
    let external = ExternalDouble::answering(Vec::new());
    take_and_produce(
        &environment,
        &notice(1, "a command failed"),
        std::slice::from_ref(&configured),
        1,
    );
    pass(&environment, &external);
    assert!(
        external.sent().is_empty(),
        "nothing is sent with a credential the record does not name"
    );

    // The credential handed over again repairs it.
    store
        .refuse_writes
        .store(false, std::sync::atomic::Ordering::SeqCst);
    environment
        .module
        .configure_with_secret_if(
            &slack_destination("chat", "#new"),
            &slack_credential("https://hooks.slack.com/services/T000/B000/new-credential"),
            &|| Ok(()),
        )
        .expect("the configuration with a working store");
    let repaired = record(&environment);
    take_and_produce(
        &environment,
        &notice(2, "a command failed again"),
        std::slice::from_ref(&repaired),
        2,
    );
    pass(&environment, &external);
    assert_eq!(external.endpoints(), vec!["#new".to_owned()]);
}

/// A rotation neither store will take changes neither of them: section 16 keeps one replaced key,
/// so a rotation while an earlier replacement still has notifications outstanding is refused, and
/// the device directory is left at the revision it held.
#[test]
fn a_rotation_the_delivery_journal_refuses_leaves_the_directory_alone() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let second = *kr_crypto::keys::NotificationPreviewKeyPair::generate()
        .expect("a keypair")
        .public();
    environment
        .module
        .update_preview_key(
            &DestinationId::new("phone").expect("an identifier"),
            second,
            2,
            NOW,
            &|| Ok(()),
        )
        .expect("the first rotation");
    let third = *kr_crypto::keys::NotificationPreviewKeyPair::generate()
        .expect("a keypair")
        .public();
    let refusal = environment
        .module
        .update_preview_key(
            &DestinationId::new("phone").expect("an identifier"),
            third,
            3,
            NOW,
            &|| Ok(()),
        )
        .expect_err("an overlapping rotation is refused");
    assert!(refusal.to_string().contains("overlapping rotation"));
    environment
        .module
        .with(|producer| {
            let push = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the destination");
            let keys = &push.as_push().expect("a push destination").preview_keys;
            assert_eq!(keys.current, second, "the refused key is not in service");
            assert_eq!(keys.revision, 2);
            Ok(())
        })
        .expect("a read");
}

/// Section 16 stops at expiry, and asking the recipient's authority is a question that waits. An
/// external message whose deadline passed during that question is settled rather than sent.
#[test]
fn an_external_message_that_expires_during_the_authority_lookup_is_not_sent() {
    let environment = environment();
    let destination = webhook(Idempotency::Unsupported);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "a command failed"),
        std::slice::from_ref(&destination),
        1,
    );
    /// A grant this host has to ask about, and the asking takes longer than the notification has.
    #[derive(Debug)]
    struct SlowAuthority(std::sync::atomic::AtomicBool);

    impl RecipientAuthority for SlowAuthority {
        fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
            // The same authority the message was admitted under: only the time has moved.
            Some(Granted(BTreeSet::new()).scope())
        }

        fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
            self.scope_for(&DeliveryRule {
                name: String::new(),
                grant_id: None,
            })
        }
    }

    let authority = SlowAuthority(std::sync::atomic::AtomicBool::new(false));
    let clock = || {
        if authority.0.load(std::sync::atomic::Ordering::Relaxed) {
            NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1
        } else {
            NOW
        }
    };
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &authority,
            &clock,
        )
        .expect("a pass");
    assert!(
        external.sent().is_empty(),
        "nothing leaves after the deadline it was admitted under"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Expired);
            assert!(!record.dispatched);
            Ok(())
        })
        .expect("a read");
}

/// Section 16 stops at expiry, and the last question asked about a paired device's authority, after
/// the credential has been renewed, waits on this host's own locks. A push whose deadline passed
/// during that question is settled and not presented, though the authority it answers is the one it
/// was admitted under. The control: with the clock left where it was, the same push is presented.
/// The clock here moves at that question; that the deadline is then read after the privacy
/// admission too, which can wait as well, is its place in the send and not something this decides.
#[test]
fn a_push_that_expires_during_the_final_authority_check_is_not_presented() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The authority the push was admitted under, which has not changed.
    #[derive(Debug, Default)]
    struct Unchanged(AtomicUsize);

    impl RecipientAuthority for Unchanged {
        fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
            Some(Granted(BTreeSet::new()).scope())
        }

        fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Some(Granted(BTreeSet::new()).scope())
        }
    }

    for slow in [false, true] {
        let environment = environment();
        let destination = push_destination(&environment, true);
        environment
            .module
            .configure(&destination)
            .expect("a destination");
        take_and_produce(
            &environment,
            &notice(1, "an approval is waiting"),
            std::slice::from_ref(&destination),
            1,
        );
        let authority = Unchanged::default();
        // The pass asks twice: when it claims the push, and again once the credential is in hand,
        // which is the last time anything is asked before the push is presented. With a slow
        // answer, the second one takes longer than the push has.
        let clock = || {
            if slow && authority.0.load(Ordering::Relaxed) >= 2 {
                NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1
            } else {
                NOW
            }
        };
        let gateway = GatewayDouble::queued();
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &ExternalDouble::answering(Vec::new()),
                &authority,
                &clock,
            )
            .expect("a pass");
        assert_eq!(
            authority.0.load(Ordering::Relaxed),
            2,
            "the authority is asked at the claim and again before the presentation"
        );
        assert_eq!(
            gateway.sent().len(),
            usize::from(!slow),
            "a slow answer {slow}: nothing is presented after the deadline it was admitted under"
        );
        environment
            .module
            .with(|producer| {
                let record = producer.journal().deliveries().expect("a read").remove(0);
                assert_eq!(
                    record.state,
                    if slow {
                        DeliveryState::Expired
                    } else {
                        DeliveryState::Accepted
                    }
                );
                assert_eq!(record.dispatched, !slow);
                Ok(())
            })
            .expect("a read");
    }
}

/// Taking a rejected token out of service says one thing about the destination. A rotation that
/// landed while the gateway was answering is not undone by it.
#[test]
fn disabling_a_rejected_token_keeps_the_configuration_written_while_it_was_asked() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    /// A gateway that rejects the token, and a device that registers a new preview key while it
    /// is doing so.
    #[derive(Debug)]
    struct RotatingGateway<'a> {
        module: &'a DeliveryModule,
        rotated: NotificationPreviewKey,
    }

    impl PushSender for RotatingGateway<'_> {
        fn send(
            &self,
            _credential: &PushDeliveryCredential,
            request: &PushDeliveryRequest,
        ) -> SendOutcome {
            self.module
                .update_preview_key(
                    &DestinationId::new("phone").expect("an identifier"),
                    self.rotated,
                    2,
                    NOW,
                    &|| Ok(()),
                )
                .expect("the device registers a key while this call is out");
            SendOutcome::Decided(Box::new(PushDeliveryAck {
                decided_at_ms: TimestampMs::new(NOW),
                notification_id: request.notification_id,
                state: PushDeliveryState::TokenDisabled,
                suppression: Nullable::null(),
            }))
        }
    }

    /// It answers no status question: the test is about what a send does.
    impl DeliveryStatus for RotatingGateway<'_> {
        fn status(
            &self,
            _credential: &PushDeliveryCredential,
            _notification_id: NotificationId,
        ) -> StatusAnswer {
            StatusAnswer::Unanswered {
                detail: "this gateway answers sends only".to_owned(),
            }
        }
    }

    let rotated = *kr_crypto::keys::NotificationPreviewKeyPair::generate()
        .expect("a keypair")
        .public();
    let gateway = RotatingGateway {
        module: &environment.module,
        rotated,
    };
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    environment
        .module
        .with(|producer| {
            let configured = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the destination");
            assert!(!configured.enabled, "the rejected token is out of service");
            let push = configured.as_push().expect("a push destination");
            assert_eq!(
                push.preview_keys.current, rotated,
                "and the key the device registered while the gateway was answering stands"
            );
            assert_eq!(push.preview_keys.revision, 2);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-18.08 and section 19: the recipient's authority is asked again at dispatch, so a grant
/// revoked after the message was composed stops it.
#[test]
fn an_external_delivery_whose_grant_changed_after_admission_sends_nothing() {
    let environment = environment();
    let destination = webhook(Idempotency::Unsupported);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "a command failed");
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Granted([session()].into_iter().collect()),
                    &[],
                    NOW,
                )
                .expect("a message");
            Ok(())
        })
        .expect("the producer");
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &GatewayDouble::queued(),
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            // The grant no longer names that session.
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert!(external.sent().is_empty(), "the message does not leave");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Revoked);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("not the one this was admitted under"))
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.11: a preview key rotates through the paired channel and the old one is bounded.
#[test]
fn a_rotated_preview_key_keeps_the_old_one_only_while_notifications_are_outstanding() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let replacement = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    environment
        .module
        .update_preview_key(
            &DestinationId::new("phone").expect("an identifier"),
            *replacement.public(),
            2,
            NOW,
            &|| Ok(()),
        )
        .expect("a rotation");
    environment
        .module
        .with(|producer| {
            let record = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the record");
            let push = record.as_push().expect("a push destination");
            assert_eq!(push.preview_keys.current, *replacement.public());
            assert_eq!(push.preview_keys.revision, 2);
            let previous = push
                .preview_keys
                .previous
                .as_ref()
                .expect("one previous key");
            assert_eq!(
                previous.retired_until_ms.get(),
                NOW + DEFAULT_NOTIFICATION_LIFETIME_MS,
                "kept exactly until the outstanding notification expires"
            );
            Ok(())
        })
        .expect("a read");

    // Past the expiry, nothing is kept.
    environment
        .module
        .with(|producer| {
            producer
                .journal_mut()
                .forget_expired_preview_keys(NOW + DEFAULT_NOTIFICATION_LIFETIME_MS)
                .expect("a pass");
            let record = producer
                .journal()
                .destination(&DestinationId::new("phone").expect("an identifier"))
                .expect("a read")
                .expect("the record");
            assert!(
                record
                    .as_push()
                    .expect("a push destination")
                    .preview_keys
                    .previous
                    .is_none()
            );
            Ok(())
        })
        .expect("a read");
}

#[test]
fn overlapping_rotation_is_refused_while_earlier_notifications_are_outstanding() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let key2 = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("key2");
    environment
        .module
        .update_preview_key(
            &DestinationId::new("phone").expect("an identifier"),
            *key2.public(),
            2,
            NOW,
            &|| Ok(()),
        )
        .expect("first rotation succeeds");

    // Second rotation while earlier notifications are unexpired is refused
    let key3 = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("key3");
    let err = environment.module.update_preview_key(
        &DestinationId::new("phone").expect("an identifier"),
        *key3.public(),
        3,
        NOW + 1,
        &|| Ok(()),
    );
    assert!(
        err.is_err(),
        "overlapping rotation must be refused while earlier notifications are unexpired"
    );

    // After earlier notifications expire, rotation succeeds
    environment
        .module
        .update_preview_key(
            &DestinationId::new("phone").expect("an identifier"),
            *key3.public(),
            3,
            NOW + DEFAULT_NOTIFICATION_LIFETIME_MS + 1,
            &|| Ok(()),
        )
        .expect("rotation succeeds after earlier notifications expire");
}

/// KR-REQ-16.11: a key registration asks its admission inside the delivery journal's write, with
/// every other writer of the journal shut out and after everything the write reads has been read,
/// and a refusal there writes nothing. The control: an admission that stands writes the
/// registration.
#[test]
fn a_preview_key_registration_asks_its_admission_inside_the_journals_write() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let id = DestinationId::new("phone").expect("an identifier");
    let other = rusqlite::Connection::open(&environment.path).expect("another writer");
    other
        .busy_timeout(std::time::Duration::ZERO)
        .expect("no wait");
    let replacement = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let revision_of = |environment: &Environment| {
        environment
            .module
            .with(|producer| {
                Ok(producer
                    .journal()
                    .destination(&DestinationId::new("phone").expect("an identifier"))
                    .expect("a read")
                    .expect("the destination")
                    .as_push()
                    .expect("a push destination")
                    .preview_keys
                    .revision)
            })
            .expect("a read")
    };

    let asked = std::cell::Cell::new(0);
    let refused =
        environment
            .module
            .update_preview_key(&id, *replacement.public(), 2, NOW, &|| {
                asked.set(asked.get() + 1);
                assert!(
                    other.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").is_err(),
                    "no other writer can begin while the admission is asked"
                );
                Err(kr_controller::error::ControllerError::PermissionDenied {
                    detail: "the admission has ended".to_owned(),
                })
            });
    assert!(refused.is_err());
    assert_eq!(asked.get(), 1);
    assert_eq!(revision_of(&environment), 1, "a refusal writes nothing");

    let wrote = environment
        .module
        .update_preview_key(&id, *replacement.public(), 2, NOW, &|| {
            asked.set(asked.get() + 1);
            assert!(
                other.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").is_err(),
                "no other writer can begin while the admission is asked"
            );
            Ok(())
        })
        .expect("an admission that stands registers");
    assert!(wrote);
    assert_eq!(asked.get(), 2);
    assert_eq!(revision_of(&environment), 2);
}

/// KR-REQ-16.11: a replayed registration cannot put a retired key back into service.
#[test]
fn a_preview_key_revision_only_moves_forward() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let replacement = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    assert!(
        environment
            .module
            .update_preview_key(
                &DestinationId::new("phone").expect("an identifier"),
                *replacement.public(),
                1,
                NOW,
                &|| Ok(())
            )
            .is_err(),
        "a revision that does not follow is a replay"
    );
}

/// KR-REQ-24.12: privacy mode fences the outbox with work in flight and reconciles before it
/// reports complete, and what has already left is shown rather than erased.
#[test]
fn privacy_mode_fences_the_outbox_with_work_in_flight() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    for number in 1..=3u64 {
        take_and_produce(
            &environment,
            &notice(number, "an approval is waiting"),
            std::slice::from_ref(&destination),
            number,
        );
    }
    // One is sent and accepted; one is on the wire; one is still waiting.
    let gateway = GatewayDouble::answering(vec![SendOutcome::Decided(Box::new(PushDeliveryAck {
        decided_at_ms: TimestampMs::new(NOW),
        notification_id: NotificationId::new(uuid(7)),
        state: PushDeliveryState::Queued,
        suppression: Nullable::null(),
    }))]);
    environment
        .module
        .with(|producer| {
            let selected = producer.journal().due(NOW, 1).expect("a read");
            let sent = selected[0].notification_id;
            assert!(matches!(
                producer.journal_mut().claim(sent, NOW).expect("a claim"),
                kr_delivery::journal::Claim::Taken(_)
            ));
            producer
                .journal_mut()
                .record_attempt(&kr_delivery::journal::Transition {
                    notification_id: sent,
                    attempt: 1,
                    state: DeliveryState::Accepted,
                    started_at_ms: TimestampMs::new(NOW),
                    settled_at_ms: Some(TimestampMs::new(NOW)),
                    next_attempt_at_ms: None,
                    next: kr_delivery::push::NextAction::None,
                    detail: Some("the provider accepted it for delivery".to_owned()),
                    suppression: None,
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .expect("a transition");
            let selected = producer.journal().due(NOW, 1).expect("a read");
            assert!(matches!(
                producer
                    .journal_mut()
                    .claim(selected[0].notification_id, NOW)
                    .expect("a claim"),
                kr_delivery::journal::Claim::Taken(_)
            ));
            Ok(())
        })
        .expect("a write");
    let _ = gateway;

    environment
        .module
        .with(|producer| {
            use kr_worker::privacy::{Completion, PrivacyMode, PrivacySubsystem};
            let mut mode = PrivacyMode::new();
            mode.open_generation(TimestampMs::new(NOW + 1));
            let mut outbox =
                kr_delivery::privacy::DeliveryOutbox::over(producer.journal_mut(), NOW + 1);
            let enabling = mode.apply(&mut [&mut outbox], TimestampMs::new(NOW + 1));
            assert_eq!(enabling.in_flight(), 1, "the send on the wire is counted");
            assert!(matches!(
                PrivacyMode::reconcile(&[&outbox]),
                Completion::Reconciling { .. }
            ));
            let exported = outbox.exported().expect("a list");
            assert!(
                exported
                    .iter()
                    .any(|exported| exported.kind == kr_delivery::journal::NOTIFICATION_COPY),
                "what has already left is shown"
            );
            assert!(!outbox.kept().is_empty(), "what is kept is named");
            Ok(())
        })
        .expect("a privacy pass");

    // And nothing more is offered to a sender.
    assert_eq!(
        environment
            .module
            .run_due(
                &GatewayDouble::queued(),
                &GatewayDouble::queued(),
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(NOW + 2)
            )
            .expect("a pass"),
        0
    );
}

/// KR-REQ-24.12: a result produced under an earlier generation is not published.
#[test]
fn a_result_from_before_the_privacy_boundary_is_refused() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    environment
        .module
        .with(|producer| {
            producer.journal_mut().fence(1).expect("a fence");
            assert!(producer.publish_under(0).is_err());
            assert!(producer.publish_under(1).is_ok());
            Ok(())
        })
        .expect("a check");
}

#[derive(Debug)]
struct PushTestSupervisor;

impl WorkerSupervisor for PushTestSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no worker".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

async fn start_controller() -> (kr_ipc::testing::TempHost, Arc<Controller>) {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = start_controller_in(&temp).await;
    (temp, controller)
}

/// Starts a daemon over an environment that may already hold what an earlier one left, waiting
/// for a daemon this test let go to let go of the environment
/// ([`kr_controller::testing::taken_over`]).
async fn start_controller_in(temp: &kr_ipc::testing::TempHost) -> Arc<Controller> {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    kr_controller::testing::taken_over(|| {
        let secrets = environment.secrets_dir();
        Controller::start(ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store =
                    open_store_in(&secrets).expect("a secret store for the test environment");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(PushTestSupervisor),
            worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
            build_id: BuildId::new("kr-test/0").expect("a build identifier"),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
    })
    .await
    .unwrap_or_else(|error| panic!("the daemon starts: {error}"))
}

/// A connection this daemon holds a registration for, and an admission on it that stands for
/// `lifetime` on the daemon's continuous clock, at the authority revision in force.
struct Standing {
    carried: kr_controller::authority::AdmittedMutation,
    _client: kr_ipc::client::LocalClient,
}

async fn standing_admission(
    temp: &kr_ipc::testing::TempHost,
    controller: &Arc<Controller>,
    lifetime: std::time::Duration,
) -> Standing {
    let endpoint = temp
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
    tokio::spawn(Arc::clone(controller).serve_clients(listener));
    let client = kr_ipc::client::LocalClient::connect(
        &endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        BuildId::new("kr-test/0").expect("a build identifier"),
    )
    .await
    .expect("connects");
    Standing {
        carried: kr_controller::authority::AdmittedMutation {
            connection_id: client.acknowledgement().connection_id,
            admitted_revision: controller.policy().authority_revision(),
            deadline: controller.continuous_now().checked_add(lifetime),
        },
        _client: client,
    }
}

fn dummy_grant(device_id: DeviceId) -> Grant {
    Grant {
        grant_id: GrantId::new(uuid(100)),
        parent_grant_id: Nullable::null(),
        issuer_device_id: DeviceId::new(uuid(101)),
        recipient_device_id: device_id,
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: CanonicalSet::new(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::Never,
        organisation: Nullable::null(),
    }
}

/// A gateway that takes every notification it is given and holds no record of anything else,
/// which is enough to watch a daemon deliver on its own.
#[derive(Debug, Default)]
struct DeliveringGateway {
    delivered: Mutex<Vec<NotificationId>>,
    asked: Mutex<Vec<Asked>>,
    /// What it answers a status question with: no record, unless a test says otherwise.
    status: Option<PushDeliveryState>,
    /// A status it answers every delivery with instead of taking it, which a notification is left
    /// with an outcome nobody knows by.
    delivery_fails_with: Option<u16>,
    /// Holds every delivery until a permit is given, which leaves a send on the wire.
    hold: Option<Arc<tokio::sync::Semaphore>>,
    /// What it answers a request to delete what it holds with, when not that it removed the
    /// record of the notification named.
    forget: Option<ForgetScript>,
}

/// Words a gateway's refusal carries that no person is shown.
const GATEWAY_WORDS: &str = "words-only-the-gateway-says";

/// How a gateway answers a request to delete what it holds, other than by doing it.
#[derive(Debug, Clone, Copy)]
enum ForgetScript {
    /// Refuses the credential, as it does one that is revoked or has run out.
    RefusesTheCredential,
    /// Answers about a notification that was not named.
    AnswersAboutAnother(NotificationId),
    /// Answers that it held the notification as `queued`, `settled` or `none`.
    Holds(&'static str),
    /// Refuses the request for now, as it does a host that asked too often.
    RateLimited,
    /// Never answers: the exchange ends before the gateway says anything.
    DoesNotAnswer,
    /// Refuses the request under `code`, with words of its own that repeat nothing the host sent.
    Refuses(&'static str),
}

impl DeliveringGateway {
    /// A gateway that answers a request to delete what it holds as `script` says.
    fn forgetting(script: ForgetScript) -> Self {
        Self {
            forget: Some(script),
            ..Self::default()
        }
    }

    /// The requests it was given to delete what it holds, in order.
    fn forgets(&self) -> Vec<Asked> {
        self.asked()
            .into_iter()
            .filter(|asked| asked.url.ends_with("/api/push/deliver/forget"))
            .collect()
    }

    /// A gateway that holds every delivery it is given until [`Self::release`].
    fn holding() -> Self {
        Self {
            hold: Some(Arc::new(tokio::sync::Semaphore::new(0))),
            ..Self::default()
        }
    }

    /// Lets one held delivery be answered.
    fn release(&self) {
        if let Some(hold) = &self.hold {
            hold.add_permits(1);
        }
    }

    /// A gateway that answers every delivery with `status`, and so takes none of them.
    fn failing_with(status: u16) -> Self {
        Self {
            delivery_fails_with: Some(status),
            ..Self::default()
        }
    }

    /// A gateway still retrying the provider for every notification it is asked about.
    fn retrying() -> Self {
        Self {
            status: Some(PushDeliveryState::Retrying),
            ..Self::default()
        }
    }

    fn delivered(&self) -> Vec<NotificationId> {
        self.delivered
            .lock()
            .expect("the gateway is not poisoned")
            .clone()
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked
            .lock()
            .expect("the gateway is not poisoned")
            .clone()
    }

    /// The notifications it was asked about, in the order the questions came.
    fn questions(&self) -> Vec<NotificationId> {
        self.asked()
            .into_iter()
            .filter(|asked| asked.url.ends_with("/api/push/deliver/status"))
            .map(|asked| question_about(&asked.body))
            .collect()
    }
}

/// The notification a status question asks about.
fn question_about(body: &[u8]) -> NotificationId {
    let question: serde_json::Value = serde_json::from_slice(body).expect("a JSON question");
    serde_json::from_value(question["notification_id"].clone()).expect("an identifier")
}

impl kr_client::services::ServiceHttp for DeliveringGateway {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [kr_client::services::ServiceHeader<'a>],
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::ServiceHttpAnswer> {
        self.asked
            .lock()
            .expect("the gateway is not poisoned")
            .push(Asked {
                url: url.to_owned(),
                body: body.to_vec(),
                headers: headers
                    .iter()
                    .map(|header| (header.name.to_owned(), header.value.to_owned()))
                    .collect(),
            });
        if url.ends_with("/api/push/deliver")
            && let Some(status) = self.delivery_fails_with
        {
            return Box::pin(async move {
                Ok(kr_client::services::ServiceHttpAnswer {
                    status,
                    body: Vec::new(),
                })
            });
        }
        if url.ends_with("/api/push/deliver/forget") {
            let asked: serde_json::Value = serde_json::from_slice(body).expect("a JSON request");
            let named: NotificationId =
                serde_json::from_value(asked["notification_ids"][0].clone()).expect("an id");
            let (status, answer) = match self.forget {
                Some(ForgetScript::RefusesTheCredential) => (
                    401,
                    serde_json::json!({
                        "ok": false,
                        "error": {
                            "code": "UNAUTHENTICATED",
                            "message": "That credential does not belong to an active authorisation.",
                        },
                    }),
                ),
                Some(ForgetScript::RateLimited) => (
                    429,
                    serde_json::json!({
                        "ok": false,
                        "error": {
                            "code": "RATE_LIMITED",
                            "message": "This host has asked to delete too often.",
                            "retryAfterSeconds": 60,
                        },
                    }),
                ),
                Some(ForgetScript::DoesNotAnswer) => {
                    return Box::pin(async { Err(kr_client::ClientError::ConnectionEnded) });
                }
                Some(ForgetScript::Refuses(code)) => (
                    500,
                    serde_json::json!({
                        "ok": false,
                        "error": { "code": code, "message": GATEWAY_WORDS },
                    }),
                ),
                other => {
                    let answered = match other {
                        Some(ForgetScript::AnswersAboutAnother(another)) => another,
                        _ => named,
                    };
                    let held = match other {
                        Some(ForgetScript::Holds(held)) => held,
                        _ => "settled",
                    };
                    (
                        200,
                        serde_json::json!({
                            "ok": true,
                            "data": {
                                "removed": [{
                                    "notification_id": answered,
                                    "held": held,
                                    "dispatched": true,
                                }],
                                "note": "Deletion removes what the gateway still holds.",
                            },
                        }),
                    )
                }
            };
            return Box::pin(async move {
                Ok(kr_client::services::ServiceHttpAnswer {
                    status,
                    body: serde_json::to_vec(&answer).expect("an answer"),
                })
            });
        }
        let answer = if url.ends_with("/api/push/deliver") {
            let request: PushDeliveryRequest =
                serde_json::from_slice(body).expect("a delivery request");
            self.delivered
                .lock()
                .expect("the gateway is not poisoned")
                .push(request.notification_id);
            serde_json::json!({
                "ok": true,
                "data": PushDeliveryAck {
                    decided_at_ms: kr_ipc::now_ms(),
                    notification_id: request.notification_id,
                    state: PushDeliveryState::Queued,
                    suppression: Nullable::null(),
                },
            })
        } else if let Some(state) = self.status {
            serde_json::json!({
                "ok": true,
                "data": PushDeliveryAck {
                    decided_at_ms: kr_ipc::now_ms(),
                    notification_id: question_about(body),
                    state,
                    suppression: Nullable::null(),
                },
            })
        } else {
            serde_json::json!({ "ok": true, "data": null })
        };
        let hold = if url.ends_with("/api/push/deliver") {
            self.hold.clone()
        } else {
            None
        };
        Box::pin(async move {
            if let Some(hold) = hold {
                hold.acquire().await.expect("the gate is open").forget();
            }
            Ok(kr_client::services::ServiceHttpAnswer {
                status: 200,
                body: serde_json::to_vec(&answer).expect("an answer"),
            })
        })
    }
}

/// A delivery credential current at the host's own clock.
fn current_credential(now_ms: u64) -> PushDeliveryCredential {
    PushDeliveryCredential {
        issued_at_ms: TimestampMs::new(now_ms - 1_000),
        expires_at_ms: TimestampMs::new(now_ms + 29 * 24 * 60 * 60 * 1000),
        ..credential(0)
    }
}

/// A notice observed at the host's own clock, for a daemon whose passes read that clock.
fn current_notice(number: u64, now_ms: u64) -> Notice {
    Notice {
        observed_at_ms: TimestampMs::new(now_ms),
        expires_at_ms: TimestampMs::new(now_ms + DEFAULT_NOTIFICATION_LIFETIME_MS),
        ..notice(number, "an approval is waiting")
    }
}

/// Produces one notification for `destination` from a freshly taken event.
fn produce_now(
    module: &DeliveryModule,
    destination: &DestinationRecord,
    number: u64,
    now_ms: u64,
) -> NotificationId {
    let notice = current_notice(number, now_ms);
    module
        .with(|producer| {
            let taken = notice.taken(number).expect("an event record");
            producer
                .take(
                    EventSource::Attention,
                    "session-1",
                    &[taken],
                    number,
                    now_ms,
                )
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(destination),
                    &Granted(BTreeSet::new()),
                    &[],
                    now_ms,
                )
                .expect("a decision");
            Ok(producer
                .journal()
                .deliveries_for(&notice.event)
                .expect("a read")
                .remove(0)
                .notification_id)
        })
        .expect("produced")
}

fn state_of(module: &DeliveryModule, notification_id: NotificationId) -> DeliveryState {
    module
        .with(|producer| {
            Ok(producer
                .journal()
                .delivery(notification_id)
                .expect("a read")
                .expect("the record")
                .state)
        })
        .expect("a read")
}

/// Waits, on the daemon's own clock, until one record reaches `state`.
async fn until_state(
    module: &DeliveryModule,
    notification_id: NotificationId,
    state: DeliveryState,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while state_of(module, notification_id) != state {
        assert!(
            std::time::Instant::now() < deadline,
            "{notification_id} never reached {state}; it is {}",
            state_of(module, notification_id)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// KR-REQ-16.12: the daemon delivers on its own. Its start path starts the delivery runtime,
/// which claims nothing while no transport is attached and presents the notification once one
/// is, and nothing in this test runs a pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_delivers_a_notification_without_anything_calling_a_pass() {
    let (_temp, controller) = start_controller().await;
    let session_id = SessionId::new(uuid(90));
    // A paired device whose grant reaches the session, and the approval the environment raises.
    pair_phone(&controller, 10, SessionSelector::Any);
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-write-hosts")])
        .expect("the store records the approval");
    let notification_id = {
        let delivery = Arc::clone(controller.delivery());
        let mut found = None;
        until_holds("the daemon producing a notification of its own", || {
            found = delivery
                .with(|producer| {
                    Ok(producer
                        .journal()
                        .deliveries()
                        .expect("a read")
                        .first()
                        .map(|record| record.notification_id))
                })
                .expect("a read");
            found.is_some()
        })
        .await;
        found.expect("a notification")
    };

    // A pass runs every second. With no transport attached, none of them claims anything.
    tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
    assert_eq!(
        state_of(controller.delivery(), notification_id),
        DeliveryState::Admitted,
        "a host with no transport spends no attempt"
    );

    let gateway = Arc::new(DeliveringGateway::default());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    until_state(
        controller.delivery(),
        notification_id,
        DeliveryState::Accepted,
    )
    .await;
    assert_eq!(gateway.delivered(), vec![notification_id]);
    let delivery = gateway
        .asked()
        .into_iter()
        .find(|asked| asked.url.ends_with("/api/push/deliver"))
        .expect("the delivery request");
    assert_eq!(delivery.url, format!("{GATEWAY}/api/push/deliver"));
    assert!(
        delivery
            .headers
            .iter()
            .any(|(name, value)| name == "authorization" && value.starts_with("Bearer ")),
        "it is presented under the credential the gateway issued"
    );
    assert!(
        !controller.attach_delivery_transport(Arc::new(OneTransport(Arc::new(
            RecordingHttp::answering(Vec::new())
        )))),
        "the transport is attached once"
    );
}

/// KR-REQ-16.12, KR-REQ-24.12: the runtime's cadence is its constructor's. It recovers before its
/// first pass - an attempt a stopped host left on the wire becomes an outcome nobody knows and is
/// never presented again - and then drives the outbox on every tick and asks about the unknown
/// outcome instead of presenting it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_recovers_first_and_then_drives_the_outbox_on_its_own_cadence() {
    let directory = tempfile::tempdir().expect("a directory");
    let module = Arc::new(
        DeliveryModule::open_at(
            &directory.path().join("delivery.sqlite3"),
            kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            secrets(),
        )
        .expect("a delivery module"),
    );
    let now = kr_ipc::now_ms().get();
    let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let destination = DestinationRecord {
        configured_at_ms: TimestampMs::new(now),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(2)),
            sender_record_id: PushSenderRecordId::new(uuid(3)),
            preview_keys: PreviewKeys::only(*device.public(), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        ..webhook(Idempotency::Unsupported)
    };
    module.configure(&destination).expect("a destination");
    let interrupted = produce_now(&module, &destination, 1, now);
    let waiting = produce_now(&module, &destination, 2, now);
    // The host that stopped had the first on the wire.
    module
        .with(|producer| {
            assert!(matches!(
                producer
                    .journal_mut()
                    .claim(interrupted, now)
                    .expect("a claim"),
                kr_delivery::journal::Claim::Taken(_)
            ));
            Ok(())
        })
        .expect("a claim");

    let credentials = Arc::new(HeldCredentials::new());
    credentials.hold(current_credential(now));
    let runtime = kr_controller::push::runtime::DeliveryRuntime::new(
        Arc::clone(&module),
        credentials,
        Arc::new(Granted(BTreeSet::new())),
        Arc::new(kr_controller::push::sender::HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key"),
        )),
        kr_controller::push::runtime::Cadence {
            pass: std::time::Duration::from_millis(20),
            questions: std::time::Duration::from_secs(60 * 60),
            ..kr_controller::push::runtime::Cadence::DEFAULT
        },
        tokio::runtime::Handle::current(),
    );
    runtime.start().await;
    assert_eq!(
        state_of(&module, interrupted),
        DeliveryState::OutcomeUnknown,
        "recovery ran before the runtime's first pass"
    );

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        state_of(&module, waiting),
        DeliveryState::Admitted,
        "ten passes and no transport: nothing was claimed"
    );

    let gateway = Arc::new(DeliveringGateway::default());
    assert!(runtime.attach_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    until_state(&module, waiting, DeliveryState::Accepted).await;
    assert_eq!(
        gateway.delivered(),
        vec![waiting],
        "the interrupted notification is never presented again"
    );
    // The question follows the sends in the same pass.
    let questions = |gateway: &DeliveringGateway| -> Vec<serde_json::Value> {
        gateway
            .asked()
            .into_iter()
            .filter(|asked| asked.url.ends_with("/api/push/deliver/status"))
            .map(|asked| serde_json::from_slice(&asked.body).expect("a JSON question"))
            .collect()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while questions(&gateway).is_empty() {
        assert!(std::time::Instant::now() < deadline, "nothing was asked");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // Long enough for several more passes, none of which may ask again inside the hour.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let questions = questions(&gateway);
    assert_eq!(
        questions,
        vec![serde_json::json!({ "notification_id": interrupted })],
        "it is asked about, once, on the first pass that could ask"
    );
    assert_eq!(
        state_of(&module, interrupted),
        DeliveryState::OutcomeUnknown,
        "a gateway that holds no record of it resolves nothing"
    );
}

/// KR-REQ-23.27: the controller's handling of a device's rotation of its notification-preview key,
/// for the actor a paired connection resolves to: the device rotates its own key, and both stores
/// that hold the key take the rotation; a registration that does not follow the recorded revision
/// is refused and changes neither; a device cannot rotate the key of another device that is paired
/// and live, and an actor that is not a paired device rotates no key at all. That a rotation made
/// over a paired connection takes effect is shown by the delivery-path case that keys 23.27 too.
#[tokio::test]
async fn device_preview_key_update_via_controller() {
    let (temp, controller) = start_controller().await;
    let admission =
        standing_admission(&temp, &controller, std::time::Duration::from_secs(120)).await;
    let device_id = DeviceId::new(uuid(10));
    let actor_id = kr_transport::listener::device_principal(&device_id);

    // Commit device record into directory
    let initial_key = kr_crypto::keys::NotificationPreviewKeyPair::generate().unwrap();
    let record = DeviceRecord {
        device_id,
        endpoint_id: EndpointKey::from_bytes([1; 32]),
        device_key_revision: DeviceKeyRevision::new(1),
        authorisation: AuthorisationKey::from_bytes([2; 32]),
        stored_envelope: None,
        device_name: DeviceName::new("phone").unwrap(),
        platform: DevicePlatform::Ios,
        grant: dummy_grant(device_id),
        paired_at_ms: TimestampMs::new(NOW),
        revoked_at_ms: None,
        expired_at_ms: None,
        committed_invitation_id: None,
        notification_preview: Some(*initial_key.public()),
    };
    controller.devices().commit(&record).expect("commit device");

    // Configure push destination in delivery module
    let destination_id = DestinationId::new(device_id.to_string()).unwrap();
    let push_dest = DestinationRecord {
        id: destination_id.clone(),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(20)),
            sender_record_id: PushSenderRecordId::new(uuid(30)),
            preview_keys: PreviewKeys::only(*initial_key.public(), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        rule: Some(DeliveryRule {
            name: "test-rule".to_owned(),
            grant_id: None,
        }),
        enabled: true,
        configured_at_ms: TimestampMs::new(NOW),
    };
    controller
        .delivery()
        .configure(&push_dest)
        .expect("configure push destination");

    // Update preview key via controller.device_preview_key_update
    let new_key = kr_crypto::keys::NotificationPreviewKeyPair::generate().unwrap();
    let params = kr_protocol::sharing::DevicePreviewKeyUpdateParams {
        device_id,
        notification_preview: *new_key.public(),
        revision: DeviceKeyRevision::new(2),
    };
    let mutation = MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(uuid(99)),
        request_id: kr_protocol::ids::RequestId::new(1),
        method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: ActionTarget::environment(controller.paths().environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").unwrap(),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).unwrap(),
    };

    let result_val = controller
        .device_preview_key_update(&actor_id, &mutation, admission.carried)
        .await
        .expect("update succeeds");
    let result: kr_protocol::sharing::DevicePreviewKeyUpdateResult = result_val.to_typed().unwrap();
    assert_eq!(result.device_id, device_id);
    assert_eq!(result.revision, DeviceKeyRevision::new(2));
    assert_eq!(result.notification_preview, *new_key.public());

    // Verify device record updated in DeviceDirectory
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.notification_preview, Some(*new_key.public()));
    assert_eq!(stored.device_key_revision, DeviceKeyRevision::new(2));

    // Verify delivery module push destination preview_keys updated
    controller
        .delivery()
        .with(|producer| {
            let dest = producer
                .journal()
                .destination(&destination_id)
                .unwrap()
                .unwrap();
            let push = dest.as_push().unwrap();
            assert_eq!(push.preview_keys.current, *new_key.public());
            assert_eq!(push.preview_keys.revision, 2);
            Ok(())
        })
        .unwrap();

    // The same registration again is the one this host already holds: a device whose answer was
    // lost sends it again, and both stores say what they said the first time.
    let repeat_mutation = MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(uuid(99)),
        request_id: kr_protocol::ids::RequestId::new(2),
        method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: ActionTarget::environment(controller.paths().environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").unwrap(),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).unwrap(),
    };
    let repeated: kr_protocol::sharing::DevicePreviewKeyUpdateResult = controller
        .device_preview_key_update(&actor_id, &repeat_mutation, admission.carried)
        .await
        .expect("a resubmission is answered rather than refused")
        .to_typed()
        .unwrap();
    assert_eq!(repeated.revision, DeviceKeyRevision::new(2));
    assert_eq!(repeated.notification_preview, *new_key.public());

    // A registration that does not follow the recorded one is refused, in both stores.
    let replaced = kr_crypto::keys::NotificationPreviewKeyPair::generate().unwrap();
    for behind in [1_u64, 2] {
        let stale_params = kr_protocol::sharing::DevicePreviewKeyUpdateParams {
            device_id,
            notification_preview: *replaced.public(),
            revision: DeviceKeyRevision::new(behind),
        };
        let stale_mutation = MutationRequest {
            action_id: kr_protocol::ids::ActionId::new(uuid(100)),
            request_id: kr_protocol::ids::RequestId::new(2),
            method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            grant_id: Nullable::null(),
            target: ActionTarget::environment(controller.paths().environment_id()),
            expected: ParamsValue::empty(),
            action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").unwrap(),
            requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
            params: ParamsValue::from_typed(&stale_params).unwrap(),
        };
        assert!(
            controller
                .device_preview_key_update(&actor_id, &stale_mutation, admission.carried)
                .await
                .is_err(),
            "revision {behind} does not follow 2"
        );
    }
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.notification_preview,
        Some(*new_key.public()),
        "a refused registration leaves the recorded key alone"
    );

    // Another device that is paired and live, with a key of its own at revision 1. The first
    // device, as the actor, asking with a revision that would follow to rotate that device's key
    // is refused, and the other device's record is left as it was.
    let other_device_id = DeviceId::new(uuid(77));
    let other_key = kr_crypto::keys::NotificationPreviewKeyPair::generate().unwrap();
    controller
        .devices()
        .commit(&DeviceRecord {
            device_id: other_device_id,
            endpoint_id: EndpointKey::from_bytes([3; 32]),
            device_key_revision: DeviceKeyRevision::new(1),
            authorisation: AuthorisationKey::from_bytes([4; 32]),
            stored_envelope: None,
            device_name: DeviceName::new("tablet").unwrap(),
            platform: DevicePlatform::Ios,
            grant: dummy_grant(other_device_id),
            paired_at_ms: TimestampMs::new(NOW),
            revoked_at_ms: None,
            expired_at_ms: None,
            committed_invitation_id: None,
            notification_preview: Some(*other_key.public()),
        })
        .expect("commit the other device");
    let forbidden_params = kr_protocol::sharing::DevicePreviewKeyUpdateParams {
        device_id: other_device_id,
        notification_preview: *new_key.public(),
        revision: DeviceKeyRevision::new(2),
    };
    let forbidden_mutation = MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(uuid(101)),
        request_id: kr_protocol::ids::RequestId::new(3),
        method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: ActionTarget::environment(controller.paths().environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").unwrap(),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&forbidden_params).unwrap(),
    };
    assert!(
        controller
            .device_preview_key_update(&actor_id, &forbidden_mutation, admission.carried)
            .await
            .is_err(),
        "a device does not rotate another device's key"
    );
    let untouched = controller
        .devices()
        .record_for_device(other_device_id)
        .unwrap()
        .unwrap();
    assert_eq!(untouched.notification_preview, Some(*other_key.public()));
    assert_eq!(untouched.device_key_revision, DeviceKeyRevision::new(1));

    // An actor this host cannot resolve to a paired device is not a paired device. A revocation
    // between the connection's admission and this write leaves exactly that, and the registration
    // it carries reaches neither store.
    let unresolved = kr_transport::listener::device_principal(&DeviceId::new(uuid(88)));
    let stolen = kr_crypto::keys::NotificationPreviewKeyPair::generate().unwrap();
    let stolen_params = kr_protocol::sharing::DevicePreviewKeyUpdateParams {
        device_id,
        notification_preview: *stolen.public(),
        revision: DeviceKeyRevision::new(9),
    };
    let stolen_mutation = MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(uuid(102)),
        request_id: kr_protocol::ids::RequestId::new(4),
        method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: ActionTarget::environment(controller.paths().environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").unwrap(),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&stolen_params).unwrap(),
    };
    assert!(
        controller
            .device_preview_key_update(&unresolved, &stolen_mutation, admission.carried)
            .await
            .is_err(),
        "an unresolved actor may not register a key for a device it does not hold"
    );
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.notification_preview, Some(*new_key.public()));
    assert_eq!(stored.device_key_revision, DeviceKeyRevision::new(2));
    controller
        .delivery()
        .with(|producer| {
            let destination = producer
                .journal()
                .destination(&destination_id)
                .unwrap()
                .unwrap();
            let push = destination.as_push().unwrap();
            assert_eq!(push.preview_keys.current, *new_key.public());
            assert_eq!(push.preview_keys.revision, 2);
            Ok(())
        })
        .unwrap();
}

/// The document of a destination whose history starts at a moment lists the bound's omission and
/// the omission of lines with no production time with the count 0, and a queued message of that
/// form is read back whole: the reasons are the names it already knew, and a count of 0 is a count.
#[test]
fn message_from_reads_whole_the_document_of_a_destination_whose_history_starts_at_a_moment() {
    let filter = kr_worker::history_filter::HistoryFilter::new(
        kr_worker::history_filter::ViewerScope::from_history(
            &kr_protocol::grant::HistoryScope {
                lower_bound_ms: kr_protocol::scalars::Nullable::some(
                    kr_protocol::scalars::TimestampMs::new(5_000),
                ),
                include_live_screen: true,
                named_questions: kr_protocol::scalars::CanonicalSet::new(),
                named_approvals: kr_protocol::scalars::CanonicalSet::new(),
            },
            true,
        ),
    );
    let granted_sessions = SessionSelector::These {
        session_ids: [SessionId::new(uuid(1))].into_iter().collect(),
    };
    let line = |at: Option<u64>, text: &str| kr_delivery::external::ContentLine {
        produced_at_ms: at,
        session_id: Some(SessionId::new(uuid(1))),
        text: text.to_owned(),
    };

    let composed = kr_delivery::external::compose(
        DestinationKind::Webhook,
        PushAlert::WorkComplete,
        vec![
            line(Some(1_000), "older than the history"),
            line(Some(2_000), "older still"),
            line(None, "no production time"),
            line(Some(9_000), "inside the history"),
        ],
        &filter,
        &granted_sessions,
        Some("delivery-2".to_owned()),
    )
    .expect("compose succeeds");
    assert_eq!(
        composed.withheld,
        vec![
            (kr_delivery::external::Withheld::OutsideHistoryScope, 0),
            (kr_delivery::external::Withheld::NoProductionTime, 0),
        ]
    );

    let json = kr_delivery::producer::message_json(&composed);
    assert_eq!(
        json["withheld"],
        serde_json::json!([["outside_history_scope", "0"], ["no_production_time", "0"]])
    );
    let bytes = serde_json::to_vec(&json).expect("serialized");
    let restored =
        kr_controller::push::client::message_from(&bytes).expect("restored from serialized json");
    assert_eq!(restored, composed, "the whole document is read back");
    assert!(!restored.is_complete());
}

#[test]
fn message_from_restores_withheld_metadata_and_rejects_invalid_timestamps() {
    let filter = kr_worker::history_filter::HistoryFilter::new(
        kr_worker::history_filter::ViewerScope::owner(),
    );
    let granted_sessions = SessionSelector::These {
        session_ids: [SessionId::new(uuid(1))].into_iter().collect(),
    };

    let line = kr_delivery::external::ContentLine {
        produced_at_ms: None, // Will cause NoProductionTime
        session_id: Some(SessionId::new(uuid(1))),
        text: "line without time".to_owned(),
    };

    let composed = kr_delivery::external::compose(
        DestinationKind::Telegram,
        PushAlert::WorkComplete,
        vec![line],
        &filter,
        &granted_sessions,
        Some("delivery-1".to_owned()),
    )
    .expect("compose succeeds");

    assert!(!composed.is_complete());
    assert_eq!(
        composed.withheld,
        vec![(kr_delivery::external::Withheld::NoProductionTime, 1)]
    );

    let json = kr_delivery::producer::message_json(&composed);
    let bytes = serde_json::to_vec(&json).expect("serialized");

    let restored =
        kr_controller::push::client::message_from(&bytes).expect("restored from serialized json");
    assert!(!restored.is_complete());
    assert_eq!(restored.withheld, composed.withheld);
    assert_eq!(
        restored.provenance.interval.from_ms,
        composed.provenance.interval.from_ms
    );
    assert_eq!(
        restored.provenance.interval.to_ms,
        composed.provenance.interval.to_ms
    );

    // Rejects invalid interval timestamps
    let mut invalid_json = json.clone();
    invalid_json["interval"]["from_ms"] = serde_json::json!("not_a_number");
    let invalid_bytes = serde_json::to_vec(&invalid_json).expect("serialized");
    assert!(kr_controller::push::client::message_from(&invalid_bytes).is_err());
}

/// The question that resolves an unknown outcome carries an identifier and no request, so it
/// cannot deliver the notification it is about. A question nobody answers resolves nothing, and
/// the record stays outstanding and listed rather than being settled by assumption.
#[test]
fn an_unknown_outcome_is_resolved_by_a_question_that_carries_no_notification() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset after the body was written".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");

    // Nobody answers. The record keeps its uncertainty, and nothing was presented to anyone.
    assert_eq!(
        environment
            .module
            .resolve_unknown(
                &SilentStatus,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &at(NOW + 60_000),
                64,
                std::time::Duration::from_secs(60),
            )
            .expect("a pass"),
        0
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert!(
                record.content.is_none(),
                "the request goes with the settlement: what answers this question is the \
                 identifier, not the request again"
            );
            assert_eq!(producer.journal().outstanding().expect("a count"), 1);
            let exported = producer.journal().exported().expect("a read");
            assert_eq!(exported.len(), 1);
            assert_eq!(exported[0].notification_id, record.notification_id);
            assert_eq!(exported[0].destination_id, record.destination_id);
            Ok(())
        })
        .expect("a read");
    assert_eq!(
        gateway.sent().len(),
        1,
        "asking is not sending, whatever the answer"
    );

    // The gateway answers the next question, which comes once the unanswered one's wait is over,
    // and only then is the record resolved.
    let answering =
        GatewayDouble::answering(vec![SendOutcome::Decided(Box::new(PushDeliveryAck {
            decided_at_ms: TimestampMs::new(NOW + 60_000),
            notification_id: NotificationId::new(uuid(0)),
            state: PushDeliveryState::Queued,
            suppression: Nullable::null(),
        }))]);
    assert_eq!(
        environment
            .module
            .resolve_unknown(
                &answering,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &at(NOW + 60_000 + kr_delivery::push::QUESTION_BACKOFF_MS),
                64,
                std::time::Duration::from_secs(60),
            )
            .expect("a pass"),
        1
    );
    assert_eq!(
        answering.sent().len(),
        0,
        "and the route that answered it delivered nothing"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            assert_eq!(producer.journal().outstanding().expect("a count"), 0);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.13: the status route's answer is applied only to the notification that was asked
/// about. The question carries the identifier and nothing else; an answer about another
/// identifier, even one saying the token was rejected, resolves nothing and takes no destination
/// out of service; the answer about this notification resolves it.
#[test]
fn a_status_answer_about_another_notification_resolves_nothing() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Unknown {
        detail: "the connection was reset after the body was written".to_owned(),
    }]);
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    let notification_id = environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            Ok(record.notification_id)
        })
        .expect("a read");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let transport = Arc::new(RecordingHttp::answering(vec![
        (
            200,
            recorded(
                NotificationId::new(uuid(0x44)),
                PushDeliveryState::TokenDisabled,
            ),
        ),
        (200, recorded(notification_id, PushDeliveryState::Queued)),
    ]));
    let status = kr_controller::push::status::GatewayStatus::new(
        Arc::new(OneTransport(
            Arc::clone(&transport) as Arc<dyn kr_client::services::ServiceHttp>
        )),
        runtime.handle().clone(),
        kr_controller::push::status::StatusAllowance::UNKNOWN,
    );
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);

    assert_eq!(
        environment
            .module
            .resolve_unknown(
                &status,
                &credentials,
                &at(NOW + 60_000),
                64,
                std::time::Duration::from_secs(60)
            )
            .expect("a pass"),
        0,
        "an answer about another notification resolves nothing"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::OutcomeUnknown);
            assert_eq!(producer.journal().outstanding().expect("a count"), 1);
            assert!(
                producer
                    .journal()
                    .destination(&destination.id)
                    .expect("a read")
                    .expect("the destination")
                    .enabled,
                "and takes no destination out of service"
            );
            Ok(())
        })
        .expect("a read");

    assert_eq!(
        environment
            .module
            .resolve_unknown(
                &status,
                &credentials,
                &at(NOW + 60_000 + kr_delivery::push::QUESTION_BACKOFF_MS),
                64,
                std::time::Duration::from_secs(60)
            )
            .expect("a pass"),
        1,
        "the answer about this notification resolves it"
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            assert_eq!(producer.journal().outstanding().expect("a count"), 0);
            Ok(())
        })
        .expect("a read");

    let asked = transport.asked();
    assert_eq!(asked.len(), 2);
    for Asked { url, body, headers } in asked {
        assert_eq!(url, format!("{GATEWAY}/api/push/deliver/status"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).expect("a JSON question"),
            serde_json::json!({ "notification_id": notification_id }),
            "the question carries the identifier and nothing else"
        );
        assert!(
            headers
                .iter()
                .any(|(name, value)| name == "authorization" && value.starts_with("Bearer ")),
            "it is asked under the delivery credential"
        );
    }
    assert_eq!(gateway.sent().len(), 1, "asking is not sending");
}

/// A composed message for the one webhook these tests send to.
fn webhook_message(delivery_id: Option<&str>) -> ExternalMessage {
    kr_delivery::external::compose(
        DestinationKind::Webhook,
        PushAlert::ApprovalWaiting,
        vec![kr_delivery::external::ContentLine {
            session_id: Some(session()),
            produced_at_ms: Some(NOW - 1_000),
            text: "an approval is waiting".to_owned(),
        }],
        &kr_worker::history_filter::HistoryFilter::new(ViewerScope::owner()),
        &SessionSelector::Any,
        delivery_id.map(str::to_owned),
    )
    .expect("a message")
}

fn external_of(record: &DestinationRecord) -> &ExternalDestination {
    record.as_external().expect("an external destination")
}

/// KR-REQ-25.23, KR-REQ-25.24, KR-REQ-19.06: a webhook message is the composed document, sent to
/// the address its owner configured, and it names the delivery by the identifier the destination
/// deduplicates by, under the header the destination named, and by nothing else.
#[test]
fn a_webhook_message_goes_to_its_endpoint_under_the_identifier_it_deduplicates_by() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let transport = Arc::new(RecordingHttp::answering(vec![
        (200, Vec::new()),
        (204, Vec::new()),
    ]));
    let sender = kr_controller::push::external::WebhookSender::new(
        Arc::new(OneTransport(
            Arc::clone(&transport) as Arc<dyn kr_client::services::ServiceHttp>
        )),
        runtime.handle().clone(),
    );
    let deduplicating = webhook(Idempotency::Supported {
        field: "Idempotency-Key".to_owned(),
    });
    let message = webhook_message(Some("delivery-1"));
    assert_eq!(
        sender.send(external_of(&deduplicating), None, &message),
        ExternalOutcome::Delivered
    );
    let plain = webhook(Idempotency::Unsupported);
    assert_eq!(
        sender.send(external_of(&plain), None, &webhook_message(None)),
        ExternalOutcome::Delivered
    );

    let asked = transport.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].url, "https://example.invalid/hook");
    assert_eq!(
        asked[0].headers,
        vec![("idempotency-key".to_owned(), "delivery-1".to_owned())]
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&asked[0].body).expect("a JSON message"),
        kr_delivery::producer::message_json(&message),
        "what is sent is the document the journal holds"
    );
    assert!(
        String::from_utf8_lossy(&asked[0].body).contains("does not make it private"),
        "the message says its recipients can read it"
    );
    assert!(
        asked[1].headers.is_empty(),
        "a destination that deduplicates by nothing is told no identifier"
    );
}

/// KR-REQ-25.24: each answer from a webhook is read as what it says, and a failure is read by
/// whether anything could have arrived.
#[test]
fn a_webhook_answer_is_read_as_what_it_says() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let deduplicating = webhook(Idempotency::Supported {
        field: "Idempotency-Key".to_owned(),
    });
    let plain = webhook(Idempotency::Unsupported);
    /// One answer, the destination it came from, and what it has to be read as.
    type Case<'a> = (
        &'a DestinationRecord,
        Scripted,
        fn(&ExternalOutcome) -> bool,
    );
    let cases: Vec<Case<'_>> = vec![
        // A conflict is the receiver's own answer about its own records, not a confirmation that
        // it already had this delivery, even from a destination that deduplicates by identifier.
        (&deduplicating, Ok((409, Vec::new())), |outcome| {
            matches!(outcome, ExternalOutcome::Refused { .. })
        }),
        (&plain, Ok((409, Vec::new())), |outcome| {
            matches!(outcome, ExternalOutcome::Refused { .. })
        }),
        (&plain, Ok((429, Vec::new())), |outcome| {
            matches!(outcome, ExternalOutcome::NotDispatched { .. })
        }),
        (&plain, Ok((400, Vec::new())), |outcome| {
            matches!(outcome, ExternalOutcome::Refused { .. })
        }),
        (&plain, Ok((503, Vec::new())), |outcome| {
            matches!(outcome, ExternalOutcome::Unknown { .. })
        }),
        (
            &plain,
            Err(kr_protocol::error::ErrorCode::UpstreamUnavailable),
            |outcome| matches!(outcome, ExternalOutcome::NotDispatched { .. }),
        ),
        (
            &plain,
            Err(kr_protocol::error::ErrorCode::OutcomeUnknown),
            |outcome| matches!(outcome, ExternalOutcome::Unknown { .. }),
        ),
    ];
    for (destination, scripted, expected) in cases {
        let answer = format!("{scripted:?}");
        let sender = kr_controller::push::external::WebhookSender::new(
            Arc::new(OneTransport(Arc::new(RecordingHttp::scripted(vec![
                scripted,
            ])))),
            runtime.handle().clone(),
        );
        let outcome = sender.send(
            external_of(destination),
            None,
            &webhook_message(Some("delivery-1")),
        );
        assert!(expected(&outcome), "{answer} read as {outcome:?}");
    }
}

/// KR-REQ-25.23: a destination this host cannot reach is refused where it is configured, and
/// says why, rather than admitting content nothing will send: a Slack, Discord, Telegram or email
/// destination with no credential kept for it, and a webhook address the managed transport would
/// refuse.
#[test]
fn configuring_a_destination_this_host_cannot_reach_is_refused_with_the_reason() {
    let environment = environment();
    for (kind, endpoint) in [
        (DestinationKind::Slack, "#alerts"),
        (DestinationKind::Discord, "#deployments"),
        (DestinationKind::Telegram, "123456789"),
        (DestinationKind::Email, "person@example.com"),
    ] {
        let mut destination = webhook(Idempotency::Unsupported);
        destination.destination = Destination::External(ExternalDestination {
            kind,
            endpoint: endpoint.to_owned(),
            ..external_of(&destination).clone()
        });
        let refused = environment
            .module
            .configure(&destination)
            .expect_err("no credential is kept for it");
        assert!(
            refused.to_string().contains("secret store"),
            "{kind}: {refused}"
        );
    }
    for endpoint in [
        "http://example.invalid/hook",
        "https://someone:secret@example.invalid/hook",
        "not an address",
    ] {
        let mut destination = webhook(Idempotency::Unsupported);
        destination.destination = Destination::External(ExternalDestination {
            endpoint: endpoint.to_owned(),
            ..external_of(&destination).clone()
        });
        assert!(
            environment.module.configure(&destination).is_err(),
            "{endpoint} is refused"
        );
    }
    environment
        .module
        .configure(&webhook(Idempotency::Unsupported))
        .expect("a webhook over https is configured");
    assert!(
        environment
            .module
            .with(|producer| Ok(producer.journal().destinations().expect("a read")))
            .expect("a read")
            .iter()
            .all(|record| record.destination.kind() == DestinationKind::Webhook),
        "nothing else was written"
    );
}

/// Renews every credential it is asked to, into a new bearer, and counts the renewals.
#[derive(Debug, Default)]
struct CountingRenewal {
    renewed: Mutex<u32>,
}

impl CredentialRenewal for CountingRenewal {
    fn renew(&self, held: &PushDeliveryCredential) -> Result<PushDeliveryCredential, String> {
        *self.renewed.lock().expect("the double is not poisoned") += 1;
        Ok(PushDeliveryCredential {
            secret: SecretBytes32::from_bytes([0xee; 32]),
            ..held.clone()
        })
    }
}

/// KR-REQ-16.13: a refused credential is renewed in the pass that was refused, and the attempt
/// after it presents the renewed bearer without renewing a second time.
#[test]
fn a_credential_renewed_after_a_refusal_is_presented_without_a_second_renewal() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "an approval is waiting"),
        std::slice::from_ref(&destination),
        1,
    );
    let gateway = GatewayDouble::answering(vec![SendOutcome::Forbidden {
        detail: "FORBIDDEN".to_owned(),
    }]);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let renewal = Arc::new(CountingRenewal::default());
    credentials.attach_renewal(Arc::clone(&renewal) as Arc<dyn CredentialRenewal>);
    for at_ms in [NOW, NOW + 10 * 60 * 1000] {
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &credentials,
                &ExternalDouble::answering(Vec::new()),
                &Granted(BTreeSet::new()),
                &at(at_ms),
            )
            .expect("a pass");
    }
    assert_eq!(
        gateway.sent().len(),
        2,
        "refused once, then presented again"
    );
    assert_eq!(
        *renewal.renewed.lock().expect("the double is not poisoned"),
        1,
        "the renewal made after the refusal is the one the next attempt uses"
    );
    assert_eq!(
        credentials
            .current(PushSenderRecordId::new(uuid(3)))
            .expect("a credential")
            .secret,
        SecretBytes32::from_bytes([0xee; 32])
    );
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Accepted);
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-25.23: a message for a kind this host holds no credential for is settled without an
/// adapter ever being called, and the record says why, even when the destination reached the
/// journal without passing through configuration.
#[test]
fn a_message_for_a_kind_this_host_cannot_send_is_settled_without_an_attempt() {
    let environment = environment();
    let mut slack = webhook(Idempotency::Unsupported);
    slack.destination = Destination::External(ExternalDestination {
        kind: DestinationKind::Slack,
        ..external_of(&slack).clone()
    });
    environment
        .module
        .with(|producer| {
            producer
                .journal_mut()
                .configure_destination(&slack)
                .expect("written straight into the journal");
            Ok(())
        })
        .expect("a destination");
    take_and_produce(
        &environment,
        &notice(1, "a command failed"),
        std::slice::from_ref(&slack),
        1,
    );
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &SilentStatus,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &Granted(BTreeSet::new()),
            &at(NOW),
        )
        .expect("a pass");
    assert!(external.sent().is_empty(), "no adapter was called");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Revoked);
            assert!(!record.dispatched);
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("no credential")),
                "{:?}",
                record.detail
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-18.08, KR-REQ-19.06: an external message's authority is the grant its rule names,
/// intersected with this host's policy as it stands at dispatch. A policy that stops honouring the
/// grant after the message was admitted stops the message, and nothing reaches the webhook.
#[test]
fn a_policy_that_stops_honouring_the_grant_before_dispatch_stops_the_message() {
    let environment = environment();
    let host = DeviceId::new(uuid(1));
    let sharing =
        Arc::new(kr_controller::sharing::SharingService::in_memory(host).expect("a grant store"));
    let environment_id = kr_protocol::ids::EnvironmentId::new(uuid(70));
    sharing
        .grants()
        .issue(
            &kr_controller::grants::GrantRecord {
                grant: Grant {
                    grant_id: GrantId::new(uuid(71)),
                    issuer_device_id: host,
                    actions: [kr_protocol::rights::ActionRight::SessionView]
                        .into_iter()
                        .collect(),
                    history: HistoryScope {
                        lower_bound_ms: Nullable::some(TimestampMs::new(NOW - 60_000)),
                        include_live_screen: false,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    ..dummy_grant(DeviceId::new(uuid(72)))
                },
                session_id: None,
                issued_at_ms: NOW - 1_000,
                activated_at_ms: Some(NOW - 500),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is written");
    let policy = Arc::new(Mutex::new(kr_controller::grants::HostPolicy::personal(
        AuthorityRevision::new(1),
    )));
    let recipients = kr_controller::push::authority::GrantedRecipients::at(
        Arc::clone(&sharing),
        Arc::clone(&policy),
        environment_id,
        Arc::new(kr_transport::clock::ManualClock::new()),
        || NOW,
    );
    let destination = DestinationRecord {
        rule: Some(DeliveryRule {
            name: "on a failed command".to_owned(),
            grant_id: Some(GrantId::new(uuid(71))),
        }),
        ..webhook(Idempotency::Unsupported)
    };
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let notice = notice(1, "a command failed");
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            let produced = producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &recipients,
                    &[kr_delivery::external::ContentLine {
                        session_id: Some(session()),
                        produced_at_ms: Some(NOW - 1_000),
                        text: "a command failed".to_owned(),
                    }],
                    NOW,
                )
                .expect("a decision");
            assert_eq!(
                produced.admitted, 1,
                "admitted under the grant as it stood: {produced:?}"
            );
            Ok(())
        })
        .expect("produced");

    // The host becomes exclusively organisation-managed before the pass: personal authority stops
    // with the organisation's.
    policy
        .lock()
        .expect("the policy is not poisoned")
        .set_exclusively_managed(true);
    let external = ExternalDouble::answering(Vec::new());
    environment
        .module
        .run_due(
            &GatewayDouble::queued(),
            &SilentStatus,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &external,
            &recipients,
            &at(NOW),
        )
        .expect("a pass");
    assert!(external.sent().is_empty(), "nothing reached the webhook");
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            assert_eq!(record.state, DeliveryState::Revoked);
            assert!(!record.dispatched);
            Ok(())
        })
        .expect("a read");
}

/// Answers one notification's status question with its receipt, holds nothing for any other, and
/// records the order it was asked in.
#[derive(Debug)]
struct OneReceipt {
    answers: NotificationId,
    asked: Mutex<Vec<NotificationId>>,
}

impl DeliveryStatus for OneReceipt {
    fn status(
        &self,
        _credential: &PushDeliveryCredential,
        notification_id: NotificationId,
    ) -> StatusAnswer {
        self.asked
            .lock()
            .expect("the double is not poisoned")
            .push(notification_id);
        if notification_id == self.answers {
            StatusAnswer::Recorded(Box::new(PushDeliveryAck {
                decided_at_ms: TimestampMs::new(NOW),
                notification_id,
                state: PushDeliveryState::Queued,
                suppression: Nullable::null(),
            }))
        } else {
            StatusAnswer::NoRecord {
                detail: "the gateway holds nothing under that identifier".to_owned(),
            }
        }
    }
}

/// KR-REQ-24.12: a backlog of older outcomes the gateway holds nothing for does not keep a newer
/// one from being asked. Each question that finds nothing pushes its own record's next turn back,
/// so a batch of one reaches the newest record on the third sweep, and every record is asked once.
#[test]
fn an_older_backlog_the_gateway_holds_nothing_for_does_not_hold_back_a_newer_question() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced: Vec<NotificationId> = (1..=3)
        .map(|number| {
            produce_now(
                &environment.module,
                &destination,
                number,
                NOW + number * 1_000,
            )
        })
        .collect();
    let unknown = || SendOutcome::Unknown {
        detail: "the connection was reset after the body was written".to_owned(),
    };
    environment
        .module
        .run_due(
            &GatewayDouble::answering(vec![unknown(), unknown(), unknown()]),
            &SilentStatus,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(NOW + 10_000),
        )
        .expect("a pass");
    let status = OneReceipt {
        answers: produced[2],
        asked: Mutex::new(Vec::new()),
    };
    let mut resolved = 0;
    for _ in 0..3 {
        resolved += environment
            .module
            .resolve_unknown(
                &status,
                &held(NOW + 30 * 24 * 60 * 60 * 1000),
                &at(NOW + 20_000),
                1,
                std::time::Duration::from_secs(60),
            )
            .expect("a sweep");
    }
    assert_eq!(resolved, 1, "the newest was reached and resolved");
    assert_eq!(
        *status.asked.lock().expect("the double is not poisoned"),
        produced,
        "oldest first, and each asked once"
    );
    assert_eq!(
        state_of(&environment.module, produced[2]),
        DeliveryState::Accepted
    );
    for older in &produced[..2] {
        assert_eq!(
            state_of(&environment.module, *older),
            DeliveryState::OutcomeUnknown,
            "a gateway that holds nothing resolves nothing"
        );
    }
}

/// KR-REQ-16.12, KR-REQ-24.12: recovery finishes every event a stopped host took and never
/// produced from, page after page, before the runtime's first pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_finishes_every_page_of_pending_events() {
    let directory = tempfile::tempdir().expect("a directory");
    let module = Arc::new(
        DeliveryModule::open_at(
            &directory.path().join("delivery.sqlite3"),
            kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            secrets(),
        )
        .expect("a delivery module"),
    );
    let now = kr_ipc::now_ms().get();
    let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let destination = DestinationRecord {
        configured_at_ms: TimestampMs::new(now),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(2)),
            sender_record_id: PushSenderRecordId::new(uuid(3)),
            preview_keys: PreviewKeys::only(*device.public(), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        ..webhook(Idempotency::Unsupported)
    };
    module.configure(&destination).expect("a destination");
    // A page longer than one recovery pass takes, taken and then left: the host stopped.
    let pages = kr_delivery::producer::MAX_PENDING_PER_PAGE as u64 + 1;
    module
        .with(|producer| {
            let taken: Vec<_> = (1..=pages)
                .map(|number| {
                    current_notice(number, now)
                        .taken(number)
                        .expect("an event record")
                })
                .collect();
            producer
                .take(EventSource::Attention, "session-1", &taken, pages, now)
                .expect("a page");
            assert_eq!(producer.journal().pending_count().expect("a count"), pages);
            Ok(())
        })
        .expect("taken");

    let runtime = kr_controller::push::runtime::DeliveryRuntime::new(
        Arc::clone(&module),
        Arc::new(HeldCredentials::new()),
        Arc::new(Granted(BTreeSet::new())),
        Arc::new(kr_controller::push::sender::HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key"),
        )),
        kr_controller::push::runtime::Cadence {
            pass: std::time::Duration::from_millis(20),
            questions: std::time::Duration::from_secs(60 * 60),
            ..kr_controller::push::runtime::Cadence::DEFAULT
        },
        tokio::runtime::Handle::current(),
    );
    runtime.start().await;
    assert!(runtime.is_recovered());
    module
        .with(|producer| {
            assert_eq!(
                producer.journal().pending_count().expect("a count"),
                0,
                "every page was finished"
            );
            assert_eq!(
                producer.journal().deliveries().expect("a read").len() as u64,
                pages,
                "one notification for every event, admitted or collapsed"
            );
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-24.12: a recovery that fails is not treated as done. Nothing is delivered while it
/// cannot finish, and it is tried again until it does, before the first pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_that_fails_is_tried_again_before_anything_is_delivered() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("delivery.sqlite3");
    let module = Arc::new(
        DeliveryModule::open_at(
            &path,
            kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            secrets(),
        )
        .expect("a delivery module"),
    );
    let now = kr_ipc::now_ms().get();
    let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let destination = DestinationRecord {
        configured_at_ms: TimestampMs::new(now),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(2)),
            sender_record_id: PushSenderRecordId::new(uuid(3)),
            preview_keys: PreviewKeys::only(*device.public(), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        ..webhook(Idempotency::Unsupported)
    };
    module.configure(&destination).expect("a destination");
    let interrupted = produce_now(&module, &destination, 1, now);
    let waiting = produce_now(&module, &destination, 2, now);
    module
        .with(|producer| {
            assert!(matches!(
                producer
                    .journal_mut()
                    .claim(interrupted, now)
                    .expect("a claim"),
                kr_delivery::journal::Claim::Taken(_)
            ));
            Ok(())
        })
        .expect("a claim");

    // Another writer holds the journal while the daemon starts, which is a store this host cannot
    // write for now rather than one that is gone.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let path = path.clone();
        move || {
            let connection = rusqlite::Connection::open(&path).expect("a connection");
            connection
                .execute_batch("BEGIN IMMEDIATE;")
                .expect("the write lock");
            held_tx.send(()).expect("the test is waiting");
            released.recv().expect("the test releases it");
            connection
                .execute_batch("ROLLBACK;")
                .expect("the lock is released");
        }
    });
    held_rx.recv().expect("the lock is held");

    let credentials = Arc::new(HeldCredentials::new());
    credentials.hold(current_credential(now));
    let runtime = kr_controller::push::runtime::DeliveryRuntime::new(
        Arc::clone(&module),
        credentials,
        Arc::new(Granted(BTreeSet::new())),
        Arc::new(kr_controller::push::sender::HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key"),
        )),
        kr_controller::push::runtime::Cadence {
            pass: std::time::Duration::from_millis(20),
            questions: std::time::Duration::from_secs(60 * 60),
            ..kr_controller::push::runtime::Cadence::DEFAULT
        },
        tokio::runtime::Handle::current(),
    );
    let gateway = Arc::new(DeliveringGateway::default());
    assert!(runtime.attach_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    runtime.start().await;
    assert!(
        !runtime.is_recovered(),
        "the first recovery could not write"
    );
    assert_eq!(state_of(&module, interrupted), DeliveryState::InFlight);
    assert!(
        gateway.delivered().is_empty(),
        "nothing is delivered before what the last daemon left is in order"
    );

    release.send(()).expect("the holder is waiting");
    holder.join().expect("the holder");
    until_state(&module, interrupted, DeliveryState::OutcomeUnknown).await;
    // The record is written inside recovery, a moment before the runtime records that recovery
    // finished.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !runtime.is_recovered() {
        assert!(
            std::time::Instant::now() < deadline,
            "recovery never finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    until_state(&module, waiting, DeliveryState::Accepted).await;
    assert_eq!(
        gateway.delivered(),
        vec![waiting],
        "the interrupted notification is never presented again"
    );
}

/// A paired device with a preview key at revision 1, configured as a push destination.
fn paired_with_preview_key(
    controller: &Controller,
    device_id: DeviceId,
) -> (DestinationId, kr_crypto::keys::NotificationPreviewKeyPair) {
    let initial = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    controller
        .devices()
        .commit(&DeviceRecord {
            device_id,
            endpoint_id: EndpointKey::from_bytes([1; 32]),
            device_key_revision: DeviceKeyRevision::new(1),
            authorisation: AuthorisationKey::from_bytes([2; 32]),
            stored_envelope: None,
            device_name: DeviceName::new("phone").expect("a name"),
            platform: DevicePlatform::Ios,
            grant: dummy_grant(device_id),
            paired_at_ms: TimestampMs::new(NOW),
            revoked_at_ms: None,
            expired_at_ms: None,
            committed_invitation_id: None,
            notification_preview: Some(*initial.public()),
        })
        .expect("a device record");
    let destination_id = DestinationId::new(device_id.to_string()).expect("an identifier");
    controller
        .delivery()
        .configure(&DestinationRecord {
            id: destination_id.clone(),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: InstallationId::new(uuid(20)),
                sender_record_id: PushSenderRecordId::new(uuid(30)),
                preview_keys: PreviewKeys::only(*initial.public(), 1),
                previews_enabled: true,
                mailbox_key: None,
            })),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: None,
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(NOW),
        })
        .expect("a destination");
    (destination_id, initial)
}

/// One key update, as a paired device sends it.
fn key_update(
    controller: &Controller,
    action: u8,
    device_id: DeviceId,
    key: NotificationPreviewKey,
    revision: u64,
) -> MutationRequest {
    MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(uuid(action)),
        request_id: kr_protocol::ids::RequestId::new(u64::from(action)),
        method: kr_protocol::method::Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: ActionTarget::environment(controller.paths().environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").expect("a window"),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&kr_protocol::sharing::DevicePreviewKeyUpdateParams {
            device_id,
            notification_preview: key,
            revision: DeviceKeyRevision::new(revision),
        })
        .expect("params"),
    }
}

/// KR-REQ-16.11: a key update's result is retained with its action. A device whose answer was
/// lost repeats the action after a later rotation and is told what it was told the first time,
/// while a new action carrying the old revision is still refused and neither store moves back.
#[tokio::test]
async fn a_repeated_key_update_is_answered_with_the_result_it_first_had() {
    let (temp, controller) = start_controller().await;
    let admission =
        standing_admission(&temp, &controller, std::time::Duration::from_secs(120)).await;
    let device_id = DeviceId::new(uuid(10));
    let actor_id = kr_transport::listener::device_principal(&device_id);
    let (destination_id, _) = paired_with_preview_key(&controller, device_id);
    let second = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let third = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let result = |value: ParamsValue| -> kr_protocol::sharing::DevicePreviewKeyUpdateResult {
        value.to_typed().expect("a result")
    };

    let first_answer = result(
        controller
            .preview_key_update_action(
                &actor_id,
                &key_update(&controller, 99, device_id, *second.public(), 2),
                admission.carried,
            )
            .await
            .into_answer_for_test()
            .expect("revision 2 is recorded"),
    );
    assert_eq!(first_answer.revision, DeviceKeyRevision::new(2));
    controller
        .preview_key_update_action(
            &actor_id,
            &key_update(&controller, 100, device_id, *third.public(), 3),
            admission.carried,
        )
        .await
        .into_answer_for_test()
        .expect("revision 3 is recorded");

    // The answer to the revision-2 action was lost, and the device asks again with it.
    let repeat = controller
        .preview_key_update_action(
            &actor_id,
            &key_update(&controller, 99, device_id, *second.public(), 2),
            admission.carried,
        )
        .await;
    assert!(
        repeat.is_copied(),
        "the service gives a repeat's answer as the copy of its record that it is"
    );
    let repeated = result(
        repeat
            .into_answer_for_test()
            .expect("a repeat is answered from its retained result, not refused as stale"),
    );
    assert_eq!(repeated, first_answer);
    assert!(
        controller
            .preview_key_update_action(
                &actor_id,
                &key_update(&controller, 101, device_id, *second.public(), 2),
                admission.carried,
            )
            .await
            .into_answer_for_test()
            .is_err(),
        "a new action with the old revision is refused"
    );
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .expect("a read")
        .expect("the record");
    assert_eq!(stored.device_key_revision, DeviceKeyRevision::new(3));
    assert_eq!(stored.notification_preview, Some(*third.public()));
    controller
        .delivery()
        .with(|producer| {
            let destination = producer
                .journal()
                .destination(&destination_id)
                .expect("a read")
                .expect("the destination");
            let push = destination.as_push().expect("a push destination");
            assert_eq!(push.preview_keys.revision, 3);
            assert_eq!(push.preview_keys.current, *third.public());
            Ok(())
        })
        .expect("a read");
}

/// KR-REQ-16.11: a key update that stopped between its two stores is finished when the daemon
/// next starts. The delivery journal took the registration first, so the device directory is
/// brought up to it, whether or not the device ever asks again.
#[tokio::test]
async fn a_key_update_that_stopped_between_its_stores_is_finished_at_the_next_start() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = start_controller_in(&temp).await;
    let device_id = DeviceId::new(uuid(10));
    let (destination_id, initial) = paired_with_preview_key(&controller, device_id);
    let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    // The journal's half of the update, and then the host stops.
    controller
        .delivery()
        .update_preview_key(&destination_id, *rotated.public(), 2, NOW, &|| Ok(()))
        .expect("the journal takes it");
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .expect("a read")
        .expect("the record");
    assert_eq!(stored.notification_preview, Some(*initial.public()));
    drop(controller);

    let controller = start_controller_in(&temp).await;
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .expect("a read")
        .expect("the record");
    assert_eq!(stored.device_key_revision, DeviceKeyRevision::new(2));
    assert_eq!(
        stored.notification_preview,
        Some(*rotated.public()),
        "the directory now holds what the journal took first"
    );
}

/// KR-REQ-16.11: a directory this host cannot write for the moment is a recovery that failed and
/// says so, not one that finished; once the directory can be written, the same recovery brings it
/// up to the journal. The start path returns that failure rather than starting past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_preview_key_recovery_that_cannot_write_the_directory_says_so_and_can_be_repeated() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = start_controller_in(&temp).await;
    let device_id = DeviceId::new(uuid(10));
    let (destination_id, _) = paired_with_preview_key(&controller, device_id);
    let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    controller
        .delivery()
        .update_preview_key(&destination_id, *rotated.public(), 2, NOW, &|| Ok(()))
        .expect("the journal takes it");

    // Another writer holds the registry, which is where the device directory lives.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let registry = temp.environment().registry_database();
    let holder = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(&registry).expect("a connection");
        connection
            .execute_batch("BEGIN IMMEDIATE;")
            .expect("the write lock");
        held_tx.send(()).expect("the test is waiting");
        released.recv().expect("the test releases it");
        connection
            .execute_batch("ROLLBACK;")
            .expect("the lock is released");
    });
    held_rx.recv().expect("the lock is held");
    let waiting = Arc::clone(&controller);
    let refused = tokio::task::spawn_blocking(move || waiting.recover_preview_keys())
        .await
        .expect("the recovery ran");
    assert!(
        refused.is_err(),
        "a directory it could not write is a failure"
    );
    release.send(()).expect("the holder is waiting");
    holder.join().expect("the holder");

    assert_eq!(
        controller
            .recover_preview_keys()
            .expect("the directory can be written now"),
        1
    );
    let stored = controller
        .devices()
        .record_for_device(device_id)
        .expect("a read")
        .expect("the record");
    assert_eq!(stored.device_key_revision, DeviceKeyRevision::new(2));
    assert_eq!(stored.notification_preview, Some(*rotated.public()));
}

fn attempts_of(module: &DeliveryModule, notification_id: NotificationId) -> u64 {
    module
        .with(|producer| {
            Ok(producer
                .journal()
                .delivery(notification_id)
                .expect("a read")
                .expect("the record")
                .attempts)
        })
        .expect("a read")
}

/// The gateway's answer that it holds a notification and is retrying the provider for it.
fn gateway_retrying() -> SendOutcome {
    SendOutcome::Decided(Box::new(PushDeliveryAck {
        decided_at_ms: TimestampMs::new(NOW),
        notification_id: NotificationId::new(uuid(0)),
        state: PushDeliveryState::Retrying,
        suppression: Nullable::null(),
    }))
}

fn connection_reset() -> SendOutcome {
    SendOutcome::Unknown {
        detail: "the connection was reset after the body was written".to_owned(),
    }
}

/// Two status adapters over one gateway, each with its own share, the way the runtime builds them
/// for its two loops: `(receipts, unknown)`.
fn status_shares(
    gateway: &Arc<DeliveringGateway>,
    runtime: &tokio::runtime::Runtime,
    receipts: kr_controller::push::status::StatusAllowance,
    unknown: kr_controller::push::status::StatusAllowance,
) -> (
    kr_controller::push::status::GatewayStatus,
    kr_controller::push::status::GatewayStatus,
) {
    let transport = || -> Arc<dyn kr_controller::push::transport::DeliveryTransports> {
        Arc::new(OneTransport(
            Arc::clone(gateway) as Arc<dyn kr_client::services::ServiceHttp>
        ))
    };
    (
        kr_controller::push::status::GatewayStatus::new(
            transport(),
            runtime.handle().clone(),
            receipts,
        ),
        kr_controller::push::status::GatewayStatus::new(
            transport(),
            runtime.handle().clone(),
            unknown,
        ),
    )
}

/// Produces `numbers` for the phone, and delivers them with the gateway answering each in turn:
/// `retrying` of them are held and retried by the gateway, the rest go out on connections that are
/// reset. Returns the two groups.
fn held_and_unknown(
    environment: &Environment,
    destination: &DestinationRecord,
    retrying: u64,
    unknown: u64,
    now_ms: u64,
) -> (Vec<NotificationId>, Vec<NotificationId>) {
    let produced: Vec<NotificationId> = (1..=retrying + unknown)
        .map(|number| produce_now(&environment.module, destination, number, now_ms + number))
        .collect();
    let answers = (0..retrying)
        .map(|_| gateway_retrying())
        .chain((0..unknown).map(|_| connection_reset()))
        .collect();
    environment
        .module
        .run_due(
            &GatewayDouble::answering(answers),
            &SilentStatus,
            &held(NOW + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(now_ms + 100),
        )
        .expect("a pass");
    let (held_by_the_gateway, nobody_knows) = produced.split_at(retrying as usize);
    for id in held_by_the_gateway {
        assert_eq!(state_of(&environment.module, *id), DeliveryState::Retrying);
    }
    for id in nobody_knows {
        assert_eq!(
            state_of(&environment.module, *id),
            DeliveryState::OutcomeUnknown
        );
    }
    (held_by_the_gateway.to_vec(), nobody_knows.to_vec())
}

/// KR-REQ-24.12: the pass and the sweep ask within shares of their own. While the gateway retries
/// the provider, a pass that has spent its share asks nothing more, spends no attempt on a question
/// it leaves and still sends; the sweep asks from its own share all the same, a record it could
/// not ask about keeps its turn, and each share comes back as it refills.
#[test]
fn a_pass_and_a_sweep_each_ask_within_their_own_share_while_the_gateway_retries() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let (retrying, unknown) = held_and_unknown(&environment, &destination, 5, 2, NOW);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let external = ExternalDouble::answering(Vec::new());
    let authority = Granted(BTreeSet::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let gateway = Arc::new(DeliveringGateway::retrying());
    let (receipts, sweep) = status_shares(
        &gateway,
        &runtime,
        kr_controller::push::status::StatusAllowance {
            burst: 3,
            per_hour: 1,
        },
        kr_controller::push::status::StatusAllowance {
            burst: 1,
            per_hour: 1,
        },
    );
    let sender = GatewayDouble::queued();

    // Every question about a notification the gateway holds is due, and a new one arrives. The
    // pass sends it and asks three questions, which is its whole share.
    let first = NOW + 100 + 2 * kr_delivery::push::BASE_BACKOFF_MS;
    let fresh = produce_now(&environment.module, &destination, 8, first);
    assert_eq!(
        environment
            .module
            .run_due(
                &sender,
                &receipts,
                &credentials,
                &external,
                &authority,
                &at(first)
            )
            .expect("a pass"),
        4,
        "the send and three questions"
    );
    let polled = gateway.questions();
    assert_eq!(polled.len(), 3);
    assert!(polled.iter().all(|id| retrying.contains(id)));

    // The sweep asks from its own share, which the pass could not spend.
    assert_eq!(
        environment
            .module
            .resolve_unknown(
                &sweep,
                &credentials,
                &at(first),
                64,
                std::time::Duration::from_secs(60),
            )
            .expect("a sweep"),
        0
    );
    let questions = gateway.questions();
    assert_eq!(questions.len(), 4, "one more, from the sweep's own share");
    assert_eq!(questions[3], unknown[0]);
    let unknown_due = |at: u64| -> Vec<NotificationId> {
        environment
            .module
            .with(|producer| {
                Ok(producer
                    .journal()
                    .unknown_due(at, 10)
                    .expect("a read")
                    .into_iter()
                    .map(|record| record.notification_id)
                    .collect())
            })
            .expect("a read")
    };
    assert_eq!(
        unknown_due(first),
        vec![unknown[1]],
        "the record it could not ask about keeps its turn"
    );

    // Every question falls due again inside the hour, and neither share has refilled. Nothing is
    // asked, no attempt is spent, and a new notification is sent all the same.
    let second = first + 5 * 60 * 1000;
    let waiting: Vec<NotificationId> = retrying
        .iter()
        .copied()
        .chain(std::iter::once(unknown[0]))
        .collect();
    let attempts_before: Vec<u64> = waiting
        .iter()
        .map(|id| attempts_of(&environment.module, *id))
        .collect();
    let newer = produce_now(&environment.module, &destination, 9, second);
    assert_eq!(
        environment
            .module
            .run_due(
                &sender,
                &receipts,
                &credentials,
                &external,
                &authority,
                &at(second)
            )
            .expect("a pass"),
        1,
        "only the send"
    );
    assert_eq!(gateway.questions().len(), 4);
    assert_eq!(
        sender
            .sent()
            .iter()
            .map(|request| request.notification_id)
            .collect::<Vec<_>>(),
        vec![fresh, newer]
    );
    assert_eq!(
        waiting
            .iter()
            .map(|id| attempts_of(&environment.module, *id))
            .collect::<Vec<_>>(),
        attempts_before,
        "a question not asked spends no attempt"
    );
    let still_due: BTreeSet<NotificationId> = environment
        .module
        .with(|producer| {
            Ok(producer
                .journal()
                .due(second, 10)
                .expect("a read")
                .into_iter()
                .map(|due| due.notification_id)
                .collect())
        })
        .expect("a read");
    assert_eq!(
        still_due,
        waiting.iter().copied().collect::<BTreeSet<_>>(),
        "and each keeps its place in the outbox"
    );
    for id in &waiting {
        assert_eq!(state_of(&environment.module, *id), DeliveryState::Retrying);
    }

    // An hour after the burst each share has one question again, and the record the sweep could
    // not reach is the one it asks about.
    let later = first + 60 * 60 * 1000;
    environment
        .module
        .resolve_unknown(
            &sweep,
            &credentials,
            &at(later),
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a sweep");
    let questions = gateway.questions();
    assert_eq!(questions.len(), 5);
    assert_eq!(questions[4], unknown[1]);
}

/// KR-REQ-24.12: a pass that finds more status questions due than its share covers, every second
/// for several refill periods, never takes the sweep's share. The sweep asks about every outcome
/// nobody knows while the pass goes on using all of its own.
#[test]
fn the_sweep_is_asked_while_passes_use_their_whole_share() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let (retrying, unknown) = held_and_unknown(&environment, &destination, 12, 3, NOW);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let external = ExternalDouble::answering(Vec::new());
    let authority = Granted(BTreeSet::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let gateway = Arc::new(DeliveringGateway::retrying());
    // A question a minute for each, so five minutes are five refill periods.
    let share = kr_controller::push::status::StatusAllowance {
        burst: 1,
        per_hour: 60,
    };
    let (receipts, sweep) = status_shares(&gateway, &runtime, share, share);
    let sender = GatewayDouble::queued();

    let start = NOW + 100 + 2 * kr_delivery::push::BASE_BACKOFF_MS;
    for second in 0..5 * 60 {
        let now = start + second * 1_000;
        environment
            .module
            .run_due(
                &sender,
                &receipts,
                &credentials,
                &external,
                &authority,
                &at(now),
            )
            .expect("a pass");
        if second % 60 == 30 {
            environment
                .module
                .resolve_unknown(
                    &sweep,
                    &credentials,
                    &at(now),
                    64,
                    std::time::Duration::from_secs(60),
                )
                .expect("a sweep");
        }
    }
    let questions = gateway.questions();
    let polls = questions.iter().filter(|id| retrying.contains(id)).count();
    assert_eq!(polls, 5, "the pass used its whole share, once a minute");
    for nobody_knows in &unknown {
        assert!(
            questions.contains(nobody_knows),
            "{nobody_knows} was asked about: {questions:?}"
        );
    }
    assert_eq!(
        questions.len(),
        8,
        "five from the pass's share and three from the sweep's"
    );
}

/// A clock whose time of day a test corrects while its steady reading goes on, the way a host's
/// clock is set back or forward while time passes.
#[derive(Debug)]
struct Corrected {
    now_ms: std::sync::atomic::AtomicU64,
    steady_ms: std::sync::atomic::AtomicU64,
}

impl Corrected {
    fn at(now_ms: u64) -> Self {
        Self {
            now_ms: std::sync::atomic::AtomicU64::new(now_ms),
            steady_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Time passes, and both readings move on with it.
    fn passes(&self, ms: u64) {
        self.now_ms
            .fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
        self.steady_ms
            .fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// The time of day is set forward, and no time passes.
    fn set_forward(&self, ms: u64) {
        self.now_ms
            .fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// The time of day is set back, and no time passes.
    fn set_back(&self, ms: u64) {
        self.now_ms
            .fetch_sub(ms, std::sync::atomic::Ordering::Relaxed);
    }
}

impl kr_controller::push::Clock for Corrected {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn steady_ms(&self) -> u64 {
        self.steady_ms.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// KR-REQ-24.12: a share of the gateway's status allowance is counted on the steady clock. The
/// host's clock set forward an hour, and then an hour more, earns the sweep no question, which is
/// what keeps both shares under the gateway's hourly limit. Set back behind where it started, it
/// stops none: the share comes back at its own rate, one question a minute, while the clock still
/// reads behind, however often the sweep was refused before that.
#[test]
fn setting_the_hosts_clock_forward_or_back_changes_no_share_of_status_questions() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    held_and_unknown(&environment, &destination, 0, 6, NOW);
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let gateway = Arc::new(DeliveringGateway::retrying());
    // Two at once, then one a minute.
    let share = kr_controller::push::status::StatusAllowance {
        burst: 2,
        per_hour: 60,
    };
    let (_, sweep) = status_shares(&gateway, &runtime, share, share);
    let clock = Corrected::at(NOW + 1_000);
    let asked_after_a_sweep = || {
        environment
            .module
            .resolve_unknown(
                &sweep,
                &credentials,
                &clock,
                64,
                std::time::Duration::from_secs(60),
            )
            .expect("a sweep");
        gateway.questions().len()
    };
    assert_eq!(asked_after_a_sweep(), 2, "the burst");

    let hour = 60 * 60 * 1000;
    for _ in 0..2 {
        clock.set_forward(hour);
        clock.passes(1_000);
        assert_eq!(
            asked_after_a_sweep(),
            2,
            "every outcome is due to be asked about, and the share has earned nothing"
        );
    }

    clock.set_back(3 * hour);
    for _ in 0..10 {
        clock.passes(1);
        assert_eq!(asked_after_a_sweep(), 2, "a millisecond apart, nothing yet");
    }
    clock.passes(60_000);
    assert_eq!(
        asked_after_a_sweep(),
        3,
        "a minute on, with the clock still behind, the share has one more"
    );
    assert_eq!(asked_after_a_sweep(), 3, "and only one");
}

/// KR-REQ-24.12: a status question has places of its own in a pass. A question that fell due first
/// is asked however many sends are due after it, pass after pass.
#[test]
fn an_older_status_question_is_asked_however_many_sends_are_due() {
    let environment = environment();
    let destination = push_destination(&environment, true);
    let hook = webhook(Idempotency::Supported {
        field: "Idempotency-Key".to_owned(),
    });
    for configured in [&destination, &hook] {
        environment
            .module
            .configure(configured)
            .expect("a destination");
    }
    let (retrying, _) = held_and_unknown(&environment, &destination, 1, 0, NOW);
    let gateway = GatewayDouble::queued();
    let credentials = held(NOW + 30 * 24 * 60 * 60 * 1000);
    let external = ExternalDouble::answering(Vec::new());
    let authority = Granted(BTreeSet::new());
    let mut number = 100;
    for pass in 0..3_u64 {
        let now = NOW + 10_000 + pass * 1_000;
        // More sends due than one pass takes, every time.
        for _ in 0..kr_controller::push::MAX_PASS + 8 {
            number += 1;
            let notice = current_notice(number, now);
            environment
                .module
                .with(|producer| {
                    let taken = notice.taken(number).expect("an event record");
                    producer
                        .take(EventSource::Attention, "session-1", &[taken], number, now)
                        .expect("a page");
                    producer
                        .produce(&notice, std::slice::from_ref(&hook), &authority, &[], now)
                        .expect("a decision");
                    Ok(())
                })
                .expect("produced");
        }
        environment
            .module
            .run_due(
                &gateway,
                &gateway,
                &credentials,
                &external,
                &authority,
                &at(now),
            )
            .expect("a pass");
        assert_eq!(
            gateway.questions(),
            1,
            "the question was asked in the first pass and answered"
        );
    }
    assert_eq!(
        state_of(&environment.module, retrying[0]),
        DeliveryState::Accepted
    );
    assert_eq!(
        external.sent().len(),
        3 * kr_controller::push::MAX_PASS,
        "and every pass sent all it takes"
    );
}

/// KR-REQ-24.12: in the daemon the pass loop and the question loop run at once, and both find
/// questions due while the gateway retries the provider. Each asks within its own share: the pass
/// its three and the sweep its one, and a notification produced meanwhile is delivered all the
/// same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_loops_ask_within_their_own_shares_while_the_gateway_retries() {
    let directory = tempfile::tempdir().expect("a directory");
    let module = Arc::new(
        DeliveryModule::open_at(
            &directory.path().join("delivery.sqlite3"),
            kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
            kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            secrets(),
        )
        .expect("a delivery module"),
    );
    let now = kr_ipc::now_ms().get();
    let earlier = now - 10 * 60 * 1000;
    let device = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let destination = DestinationRecord {
        configured_at_ms: TimestampMs::new(earlier),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(uuid(2)),
            sender_record_id: PushSenderRecordId::new(uuid(3)),
            preview_keys: PreviewKeys::only(*device.public(), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        ..webhook(Idempotency::Unsupported)
    };
    module.configure(&destination).expect("a destination");
    // Ten minutes ago the gateway took three that it is still retrying the provider for, and two
    // more went out on connections that were reset.
    let produced: Vec<NotificationId> = (1..=5)
        .map(|number| produce_now(&module, &destination, number, earlier + number))
        .collect();
    let (retrying, unknown) = produced.split_at(3);
    let credentials = Arc::new(HeldCredentials::new());
    credentials.hold(current_credential(now));
    module
        .run_due(
            &GatewayDouble::answering(vec![
                gateway_retrying(),
                gateway_retrying(),
                gateway_retrying(),
                connection_reset(),
                connection_reset(),
            ]),
            &SilentStatus,
            credentials.as_ref(),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &at(earlier + 100),
        )
        .expect("a pass");

    let runtime = kr_controller::push::runtime::DeliveryRuntime::new(
        Arc::clone(&module),
        credentials,
        Arc::new(Granted(BTreeSet::new())),
        Arc::new(kr_controller::push::sender::HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key"),
        )),
        kr_controller::push::runtime::Cadence {
            pass: std::time::Duration::from_millis(20),
            questions: std::time::Duration::from_millis(20),
            receipts: kr_controller::push::status::StatusAllowance {
                burst: 3,
                per_hour: 1,
            },
            unknown: kr_controller::push::status::StatusAllowance {
                burst: 1,
                per_hour: 1,
            },
        },
        tokio::runtime::Handle::current(),
    );
    runtime.start().await;
    let gateway = Arc::new(DeliveringGateway::retrying());
    assert!(runtime.attach_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    let fresh = produce_now(&module, &destination, 6, kr_ipc::now_ms().get());
    until_state(&module, fresh, DeliveryState::Accepted).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while gateway.questions().len() < 4 {
        assert!(
            std::time::Instant::now() < deadline,
            "the shares were not used: {:?}",
            gateway.questions()
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // Dozens more passes and sweeps, each of which finds a question due and may not ask it.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let questions = gateway.questions();
    assert_eq!(
        questions.len(),
        4,
        "both bursts and nothing more inside the hour: {questions:?}"
    );
    let asked: BTreeSet<NotificationId> = questions.iter().copied().collect();
    assert!(
        retrying.iter().all(|id| asked.contains(id)),
        "the pass asked about everything the gateway holds: {questions:?}"
    );
    assert_eq!(
        unknown.iter().filter(|id| asked.contains(id)).count(),
        1,
        "and the sweep about one unknown outcome, from its own share: {questions:?}"
    );
    assert_eq!(gateway.delivered(), vec![fresh], "the send went ahead");
}

/// Rule C for push: a delivery rule's stored grant is decided per message on both of its
/// deadlines. With UTC moved past one grant's expiry while its continuous deadline is still ahead,
/// the next message under it admits nothing; with the continuous clock past another grant's anchor
/// while UTC is still before its expiry, neither does the next message under that one. No
/// authority revision moves: nothing has left the host to be fenced. The control: before either
/// deadline both rules admit their recipient.
#[test]
fn a_push_rule_under_a_stored_grant_stops_when_its_expiry_passes() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let host = DeviceId::new(uuid(1));
    let sharing =
        Arc::new(kr_controller::sharing::SharingService::in_memory(host).expect("a grant store"));
    let environment_id = kr_protocol::ids::EnvironmentId::new(uuid(70));
    for (byte, lifetime_ms) in [(73, 60_000), (77, 120_000)] {
        sharing
            .grants()
            .issue(
                &kr_controller::grants::GrantRecord {
                    grant: Grant {
                        grant_id: GrantId::new(uuid(byte)),
                        issuer_device_id: host,
                        actions: [kr_protocol::rights::ActionRight::SessionView]
                            .into_iter()
                            .collect(),
                        expiry: GrantExpiry::At {
                            expires_at_ms: TimestampMs::new(NOW + lifetime_ms),
                        },
                        ..dummy_grant(DeviceId::new(uuid(74)))
                    },
                    session_id: None,
                    issued_at_ms: NOW - 1_000,
                    activated_at_ms: Some(NOW - 500),
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("the grant is written");
    }
    let policy = Arc::new(Mutex::new(kr_controller::grants::HostPolicy::personal(
        AuthorityRevision::new(1),
    )));
    let wall = Arc::new(AtomicU64::new(NOW));
    let continuous = kr_transport::clock::ManualClock::new();
    let recipients = kr_controller::push::authority::GrantedRecipients::at(
        Arc::clone(&sharing),
        Arc::clone(&policy),
        environment_id,
        Arc::new(continuous.clone()),
        {
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        },
    );
    let rule = |byte| DeliveryRule {
        name: "on a question".to_owned(),
        grant_id: Some(GrantId::new(uuid(byte))),
    };
    for byte in [73, 77] {
        assert!(
            recipients.scope_for(&rule(byte)).is_some(),
            "the control: before either deadline the rule admits its recipient"
        );
    }

    wall.store(NOW + 61_000, Ordering::SeqCst);
    assert!(
        recipients.scope_for(&rule(73)).is_none(),
        "the next message after its expiry admits nothing"
    );
    assert!(recipients.scope_for(&rule(77)).is_some());
    continuous.advance(std::time::Duration::from_secs(121));
    assert!(
        recipients.scope_for(&rule(77)).is_none(),
        "the next message after its anchor on the continuous clock admits nothing"
    );
    assert_eq!(
        policy
            .lock()
            .expect("the policy is not poisoned")
            .authority_revision(),
        AuthorityRevision::new(1),
        "no revision moves"
    );
}

/// An organisation delivery rule admits its recipient while the device its grant names is bound
/// to a member with a live lease. The control: another member's live lease, on that member's own
/// device, admits nothing for it.
#[test]
fn an_organisation_delivery_rule_admits_its_bound_recipient_with_a_live_lease() {
    use kr_controller::grants::organisation::LeasePresentation;
    use organisation_support::{Organisation, T, member, presented};

    let host = DeviceId::new(uuid(1));
    let recipient = DeviceId::new(uuid(75));
    let sharing =
        Arc::new(kr_controller::sharing::SharingService::in_memory(host).expect("a grant store"));
    let environment_id = kr_protocol::ids::EnvironmentId::new(uuid(70));
    let mut policy = kr_controller::grants::HostPolicy::personal(AuthorityRevision::new(1));
    let mut organisation = Organisation::new(0x61, T - 2 * 24 * 60 * 60 * 1000);
    organisation.rotate(T - 24 * 60 * 60 * 1000);
    organisation.enrol(&mut policy, T);
    let view = [kr_protocol::rights::ActionRight::SessionView];
    sharing
        .grants()
        .issue(
            &kr_controller::grants::GrantRecord {
                grant: Grant {
                    grant_id: GrantId::new(uuid(76)),
                    issuer_device_id: host,
                    actions: view.into_iter().collect(),
                    organisation: Nullable::some(kr_protocol::grant::OrganisationRequirement {
                        organisation_id: organisation.organisation_id,
                        policy_revision: AuthorityRevision::new(1),
                    }),
                    ..dummy_grant(recipient)
                },
                session_id: None,
                issued_at_ms: T - 1_000,
                activated_at_ms: Some(T - 500),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is written");
    let clock = kr_transport::clock::ManualClock::new();
    let now = kr_transport::clock::ContinuousClock::now(&clock);

    // Another member holds a live lease, on that member's own device.
    let (laptop, phone) = (
        organisation_support::device(),
        organisation_support::device(),
    );
    let other = organisation.lease(2, &member("bea"), *laptop.public(), T, &view);
    policy
        .install_lease(presented(&other, laptop.public(), T, now, 1))
        .expect("the other member's lease installs");
    let shared = Arc::new(Mutex::new(policy.clone()));
    let recipients = kr_controller::push::authority::GrantedRecipients::at(
        Arc::clone(&sharing),
        Arc::clone(&shared),
        environment_id,
        Arc::new(clock.clone()),
        || T + 60_000,
    );
    let rule = DeliveryRule {
        name: "on a question".to_owned(),
        grant_id: Some(GrantId::new(uuid(76))),
    };
    assert!(
        recipients.scope_for(&rule).is_none(),
        "the control: another member's lease admits nothing for this recipient"
    );

    // The recipient's device binds on its own lease.
    let own = organisation.lease(2, &member("ada"), *phone.public(), T, &view);
    policy
        .install_lease(LeasePresentation {
            device_id: recipient,
            ..presented(&own, phone.public(), T, now, 1)
        })
        .expect("the recipient's lease installs and binds its device");
    *shared.lock().expect("the policy is not poisoned") = policy;
    assert!(
        recipients.scope_for(&rule).is_some(),
        "its bound recipient's live lease admits it"
    );
}

// ----- A paired device's standing, asked at the effect ------------------------------------------

/// What a test needs to give a paired device a grant and to move the clocks that decide it.
struct Paired {
    recipients: Arc<kr_controller::push::authority::GrantedRecipients>,
    wall: Arc<std::sync::atomic::AtomicU64>,
    continuous: kr_transport::clock::ManualClock,
    device_id: DeviceId,
    grant_id: GrantId,
}

impl Paired {
    /// A host with a paired device whose grant carries `rights` and ends at `NOW + 60 s`, and a
    /// stand-in for the grant store that holds nothing: the grant is the device's own.
    fn with(rights: &[kr_protocol::rights::ActionRight]) -> Self {
        Self::at(
            rights,
            GrantExpiry::At {
                expires_at_ms: TimestampMs::new(NOW + 60_000),
            },
            None,
        )
    }

    /// As [`Self::with`], under the rights ceiling the host's configuration holds.
    fn under(
        rights: &[kr_protocol::rights::ActionRight],
        ceiling: &[kr_protocol::rights::ActionRight],
    ) -> Self {
        Self::at(
            rights,
            GrantExpiry::Never,
            Some(Arc::new(Mutex::new(Some(
                ceiling.iter().copied().collect(),
            )))),
        )
    }

    fn at(
        rights: &[kr_protocol::rights::ActionRight],
        expiry: GrantExpiry,
        ceiling: Option<Arc<Mutex<Option<CanonicalSet<kr_protocol::rights::ActionRight>>>>>,
    ) -> Self {
        let device_id = DeviceId::new(uuid(10));
        Self::from_grant(
            Grant {
                grant_id: GrantId::new(uuid(100)),
                actions: rights.iter().copied().collect(),
                expiry,
                ..dummy_grant(device_id)
            },
            ceiling,
        )
    }

    /// A host with a paired device holding `grant`, which is issued to the device named by it.
    fn from_grant(
        grant: Grant,
        ceiling: Option<Arc<Mutex<Option<CanonicalSet<kr_protocol::rights::ActionRight>>>>>,
    ) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        let host = DeviceId::new(uuid(1));
        let sharing = Arc::new(
            kr_controller::sharing::SharingService::in_memory(host).expect("a grant store"),
        );
        let policy = Arc::new(Mutex::new(kr_controller::grants::HostPolicy::personal(
            AuthorityRevision::new(1),
        )));
        let wall = Arc::new(AtomicU64::new(NOW));
        let continuous = kr_transport::clock::ManualClock::new();
        let recipients = kr_controller::push::authority::GrantedRecipients::at(
            sharing,
            policy,
            kr_protocol::ids::EnvironmentId::new(uuid(70)),
            Arc::new(continuous.clone()),
            {
                let wall = Arc::clone(&wall);
                move || wall.load(Ordering::SeqCst)
            },
        );
        let recipients = Arc::new(match ceiling {
            Some(ceiling) => recipients.with_ceiling(ceiling),
            None => recipients,
        });
        let paired = Self {
            recipients,
            wall,
            continuous,
            device_id: grant.recipient_device_id,
            grant_id: grant.grant_id,
        };
        paired.pair(grant);
        paired
    }

    /// Commits the device's record with `grant`, paired a second before the test's time.
    fn pair(&self, grant: Grant) {
        self.recipients
            .lifetimes()
            .devices()
            .commit(&DeviceRecord {
                device_id: self.device_id,
                endpoint_id: EndpointKey::from_bytes([1; 32]),
                device_key_revision: DeviceKeyRevision::new(1),
                authorisation: AuthorisationKey::from_bytes([2; 32]),
                stored_envelope: None,
                device_name: DeviceName::new("phone").expect("a name"),
                platform: DevicePlatform::Ios,
                grant,
                paired_at_ms: TimestampMs::new(NOW - 1_000),
                revoked_at_ms: None,
                expired_at_ms: None,
                committed_invitation_id: None,
                notification_preview: None,
            })
            .expect("a device record");
    }

    /// The device's destination, named by its identifier, under a rule that names its grant.
    fn destination(&self, environment: &Environment) -> DestinationRecord {
        DestinationRecord {
            id: DestinationId::new(self.device_id.to_string()).expect("an identifier"),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: Some(self.grant_id),
            }),
            ..push_destination(environment, true)
        }
    }

    fn move_to(&self, wall_ms: u64, continuous: std::time::Duration) {
        self.wall
            .store(wall_ms, std::sync::atomic::Ordering::SeqCst);
        self.continuous.advance(continuous);
    }
}

/// Credentials inside their renewal window, whose renewal waits on the gateway for as long as the
/// test says: it runs `during` before it answers.
struct SlowRenewal<F: Fn() + Send + Sync> {
    held: PushDeliveryCredential,
    renewed: PushDeliveryCredential,
    during: F,
}

impl<F: Fn() + Send + Sync> std::fmt::Debug for SlowRenewal<F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SlowRenewal")
    }
}

impl<F: Fn() + Send + Sync> SenderCredentials for SlowRenewal<F> {
    fn current(&self, _sender_record_id: PushSenderRecordId) -> Option<PushDeliveryCredential> {
        Some(self.held.clone())
    }

    fn renew(
        &self,
        _held: &PushDeliveryCredential,
    ) -> Result<PushDeliveryCredential, kr_delivery::DeliveryError> {
        (self.during)();
        Ok(self.renewed.clone())
    }
}

/// Produces one notification for `destination` under `authority`, from a notice about the one
/// session, and returns its identifier.
fn produce_under(
    environment: &Environment,
    authority: &dyn RecipientAuthority,
    destination: &DestinationRecord,
    notice: &Notice,
) -> kr_delivery::producer::Produced {
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, NOW)
                .expect("a page");
            Ok(producer
                .produce(
                    notice,
                    std::slice::from_ref(destination),
                    authority,
                    &[],
                    NOW,
                )
                .expect("a decision"))
        })
        .expect("the producer")
}

/// One pass over everything due, at `NOW`, under `authority` and `credentials`.
fn pass_under(
    environment: &Environment,
    authority: &dyn RecipientAuthority,
    credentials: &dyn SenderCredentials,
) -> GatewayDouble {
    let gateway = GatewayDouble::queued();
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            credentials,
            &ExternalDouble::answering(Vec::new()),
            authority,
            &at(NOW),
        )
        .expect("a pass");
    gateway
}

fn one_record(environment: &Environment) -> kr_delivery::journal::DeliveryRecord {
    environment
        .module
        .with(|producer| Ok(producer.journal().deliveries().expect("a read").remove(0)))
        .expect("a read")
}

/// KR-REQ-16.12: a notification to a paired device is decided against the device's own
/// grant at the moment it is presented. It is claimed while the grant holds, its credential is
/// renewed, which waits on the gateway, and the grant's deadline passes during that wait, in UTC or
/// on the continuous clock: nothing is presented, and the record says the authority is gone. The
/// control: with the deadline still ahead when the renewal ends, it is presented.
#[test]
fn a_notification_is_not_presented_to_a_device_whose_grant_ran_out_while_the_credential_renewed() {
    use kr_protocol::rights::ActionRight;

    for (name, wall_ms, continuous) in [
        ("held", NOW, std::time::Duration::ZERO),
        ("in UTC", NOW + 61_000, std::time::Duration::ZERO),
        (
            "on the continuous clock",
            NOW,
            std::time::Duration::from_secs(61),
        ),
    ] {
        let environment = environment();
        let paired = Paired::with(&[ActionRight::SessionView]);
        let destination = paired.destination(&environment);
        environment
            .module
            .configure(&destination)
            .expect("a destination");
        produce_under(
            &environment,
            paired.recipients.as_ref(),
            &destination,
            &notice(1, "an approval is waiting"),
        );
        assert_eq!(
            one_record(&environment).state,
            DeliveryState::Admitted,
            "{name}: admitted while the grant held"
        );
        let credentials = SlowRenewal {
            held: credential(NOW + 2 * 24 * 60 * 60 * 1000),
            renewed: credential(NOW + 30 * 24 * 60 * 60 * 1000),
            during: || paired.move_to(wall_ms, continuous),
        };
        let gateway = pass_under(&environment, paired.recipients.as_ref(), &credentials);
        if name == "held" {
            assert_eq!(gateway.sent().len(), 1, "the control: presented");
            assert_eq!(one_record(&environment).state, DeliveryState::Accepted);
        } else {
            assert!(gateway.sent().is_empty(), "{name}: nothing was presented");
            let record = one_record(&environment);
            assert_eq!(record.state, DeliveryState::Revoked, "{name}");
            assert!(
                record
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("authority")),
                "{name}: {:?}",
                record.detail
            );
        }
    }
}

/// A device that is unpaired between the claim and the presentation is sent nothing, and so is one
/// whose grant lost the right the notification needs; a rule that names another device's grant
/// admits nothing at all, and neither does a grant the host's configuration has narrowed to
/// nothing a notification can ask for. The controls: the same device under its own grant, paired
/// and unnarrowed, is presented to.
#[test]
fn a_notification_is_presented_only_to_the_device_its_grant_names_while_it_is_paired() {
    use kr_protocol::rights::ActionRight;

    // Unpaired while the credential renews.
    let environment = self::environment();
    let paired = Paired::with(&[ActionRight::SessionView]);
    let destination = paired.destination(&environment);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    produce_under(
        &environment,
        paired.recipients.as_ref(),
        &destination,
        &notice(1, "an approval is waiting"),
    );
    let credentials = SlowRenewal {
        held: credential(NOW + 2 * 24 * 60 * 60 * 1000),
        renewed: credential(NOW + 30 * 24 * 60 * 60 * 1000),
        during: || {
            paired
                .recipients
                .lifetimes()
                .devices()
                .revoke(paired.device_id, TimestampMs::new(NOW))
                .expect("a revocation");
        },
    };
    let gateway = pass_under(&environment, paired.recipients.as_ref(), &credentials);
    assert!(
        gateway.sent().is_empty(),
        "an unpaired device is sent nothing"
    );
    assert_eq!(one_record(&environment).state, DeliveryState::Revoked);

    // A rule naming another device's grant: the destination is the phone's, the grant is not.
    let environment = self::environment();
    let paired = Paired::with(&[ActionRight::SessionView]);
    let other = Grant {
        grant_id: GrantId::new(uuid(101)),
        actions: [ActionRight::SessionView].into_iter().collect(),
        ..dummy_grant(DeviceId::new(uuid(11)))
    };
    paired
        .recipients
        .lifetimes()
        .devices()
        .commit(&DeviceRecord {
            device_id: DeviceId::new(uuid(11)),
            endpoint_id: EndpointKey::from_bytes([3; 32]),
            authorisation: AuthorisationKey::from_bytes([4; 32]),
            grant: other,
            paired_at_ms: TimestampMs::new(NOW - 1_000),
            revoked_at_ms: None,
            expired_at_ms: None,
            committed_invitation_id: None,
            notification_preview: None,
            stored_envelope: None,
            device_key_revision: DeviceKeyRevision::new(1),
            device_name: DeviceName::new("tablet").expect("a name"),
            platform: DevicePlatform::Ios,
        })
        .expect("another device");
    let mut destination = paired.destination(&environment);
    destination.rule = Some(DeliveryRule {
        name: "anything that wants a person".to_owned(),
        grant_id: Some(GrantId::new(uuid(101))),
    });
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced = produce_under(
        &environment,
        paired.recipients.as_ref(),
        &destination,
        &notice(1, "an approval is waiting"),
    );
    assert_eq!(produced.admitted, 0);
    assert_eq!(
        produced.refused.len(),
        1,
        "the rule names a grant that is not the device's"
    );
    assert_eq!(one_record(&environment).state, DeliveryState::Refused);

    // A configured ceiling that leaves the device's grant nothing a notification asks for.
    let environment = self::environment();
    let paired = Paired::under(&[ActionRight::SessionView], &[ActionRight::FilesRead]);
    let destination = paired.destination(&environment);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced = produce_under(
        &environment,
        paired.recipients.as_ref(),
        &destination,
        &notice(1, "an approval is waiting"),
    );
    assert_eq!(produced.admitted, 0);
    assert_eq!(produced.refused.len(), 1, "the ceiling took the right away");

    // The control: the device, paired, under its own grant, with a ceiling that leaves the right.
    let environment = self::environment();
    let paired = Paired::under(&[ActionRight::SessionView], &[ActionRight::SessionView]);
    let destination = paired.destination(&environment);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced = produce_under(
        &environment,
        paired.recipients.as_ref(),
        &destination,
        &notice(1, "an approval is waiting"),
    );
    assert_eq!(produced.admitted, 1);
    let gateway = pass_under(
        &environment,
        paired.recipients.as_ref(),
        &held(NOW + 30 * 24 * 60 * 60 * 1000),
    );
    assert_eq!(gateway.sent().len(), 1);
}

/// A notice about `audience`, produced under `paired`'s authority, and what became of it.
fn told(paired: &Paired, audience: Audience) -> (usize, usize, usize) {
    let environment = environment();
    let destination = paired.destination(&environment);
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let produced = produce_under(
        &environment,
        paired.recipients.as_ref(),
        &destination,
        &Notice {
            audience,
            ..notice(1, "something wants a person")
        },
    );
    let rows = environment
        .module
        .with(|producer| Ok(producer.journal().deliveries().expect("a read").len()))
        .expect("a read");
    (produced.admitted, produced.refused.len(), rows)
}

/// KR-REQ-16.12, section 10: a notice is told only to a device whose own grant reaches what it is
/// about, as the inbox decides what a device may see of an item: a session's notice needs
/// `session.view` over that session, a workflow's needs `automation.manage` and is the grant the
/// workflow acts under, the environment's needs `host.manage`; and earlier history is opt-in, so
/// a grant reaches what was first seen at or after its history cursor, or at or after its own
/// start when it carries none. A notice a device is not told writes no record at all: it is not a
/// refusal. Each control is the same notice to a grant that does reach it.
#[test]
fn a_notice_is_told_only_to_a_device_whose_grant_reaches_what_it_is_about() {
    use kr_protocol::rights::ActionRight::{AutomationManage, HostManage, SessionView};

    let sessions = |ids: &[u8]| Audience::Sessions {
        sessions: ids.iter().map(|byte| SessionId::new(uuid(*byte))).collect(),
        at_ms: NOW,
    };
    let view = Paired::at(&[SessionView], GrantExpiry::Never, None);
    // The session's right and the session: the control, then a session the grant does not select.
    assert_eq!(told(&view, sessions(&[1])), (1, 0, 1));
    let selected = Paired::from_grant(
        Grant {
            session_selector: SessionSelector::These {
                session_ids: [SessionId::new(uuid(2))].into_iter().collect(),
            },
            actions: [SessionView].into_iter().collect(),
            grant_id: GrantId::new(uuid(100)),
            ..dummy_grant(DeviceId::new(uuid(10)))
        },
        None,
    );
    assert_eq!(told(&selected, sessions(&[1])), (0, 0, 0));
    assert_eq!(told(&selected, sessions(&[2])), (1, 0, 1));
    assert_eq!(
        told(&selected, sessions(&[1, 2])),
        (0, 0, 0),
        "every session the notice is about has to be one the grant selects"
    );

    // History: a notice first seen before the grant began is earlier history, which a grant with
    // no cursor does not reach; a cursor before it reaches it; the grant's own start is reached.
    let before_the_grant = Audience::Sessions {
        sessions: vec![session()],
        at_ms: NOW - 5_000,
    };
    assert_eq!(told(&view, before_the_grant.clone()), (0, 0, 0));
    let with_cursor = Paired::from_grant(
        Grant {
            history: HistoryScope {
                lower_bound_ms: Nullable::some(TimestampMs::new(NOW - 10_000)),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            actions: [SessionView].into_iter().collect(),
            grant_id: GrantId::new(uuid(100)),
            ..dummy_grant(DeviceId::new(uuid(10)))
        },
        None,
    );
    assert_eq!(told(&with_cursor, before_the_grant), (1, 0, 1));
    let at_its_start = Audience::Sessions {
        sessions: vec![session()],
        at_ms: NOW - 1_000,
    };
    assert_eq!(told(&view, at_its_start), (1, 0, 1));

    // A workflow: the right, and the grant it acts under.
    let workflow = |grant: Option<GrantId>| Audience::Automation { grant, at_ms: NOW };
    let manager = Paired::at(&[SessionView, AutomationManage], GrantExpiry::Never, None);
    assert_eq!(told(&manager, workflow(Some(manager.grant_id))), (1, 0, 1));
    assert_eq!(
        told(&manager, workflow(Some(GrantId::new(uuid(55))))),
        (0, 0, 0),
        "a workflow acting under another grant is not this device's"
    );
    assert_eq!(
        told(&manager, workflow(None)),
        (0, 0, 0),
        "nor is one whose grant is unnamed"
    );
    assert_eq!(
        told(&view, workflow(Some(view.grant_id))),
        (0, 0, 0),
        "session.view is not automation.manage"
    );

    // The environment: host.manage.
    let host = Paired::at(&[SessionView, HostManage], GrantExpiry::Never, None);
    let environment = Audience::Environment { at_ms: NOW };
    assert_eq!(told(&host, environment.clone()), (1, 0, 1));
    assert_eq!(told(&view, environment), (0, 0, 0));
}

// ----- The environment's attention store feeds delivery ------------------------------------------

/// A pending approval in session `session`, recorded now in the environment's own source, which
/// the daemon's own reads of that source certify and the store then announces.
fn pending_approval_in(
    session_id: SessionId,
    sequence: u64,
    request: &str,
) -> kr_attention::SourceEvent {
    kr_attention::SourceEvent::new(
        kr_attention::EventCursor::new(kr_protocol::attention::AttentionSource::Receipts, sequence),
        TimestampMs::new(kr_ipc::now_ms().get()),
        kr_attention::EventKind::ApprovalRequested {
            request_id: kr_protocol::ids::ApprovalRequestId::new(request).expect("an identifier"),
            session_id,
            summary: "write /etc/hosts".to_owned(),
        },
    )
}

/// One paired device and its destination, under a grant that carries `session.view` over
/// `sessions`, with the credential its authorisation is delivered under held by the daemon.
fn pair_phone(
    controller: &Controller,
    byte: u8,
    sessions: SessionSelector,
) -> (
    DeviceId,
    PushSenderRecordId,
    kr_crypto::keys::NotificationPreviewKeyPair,
) {
    let device_id = DeviceId::new(uuid(byte));
    let grant = Grant {
        grant_id: GrantId::new(uuid(byte.wrapping_add(100))),
        authority_revision: controller.policy().authority_revision(),
        actions: [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect(),
        session_selector: sessions,
        ..dummy_grant(device_id)
    };
    let preview = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let now = kr_ipc::now_ms().get();
    controller
        .devices()
        .commit(&DeviceRecord {
            device_id,
            endpoint_id: EndpointKey::from_bytes([byte; 32]),
            device_key_revision: DeviceKeyRevision::new(1),
            authorisation: AuthorisationKey::from_bytes([byte; 32]),
            stored_envelope: None,
            device_name: DeviceName::new("phone").expect("a name"),
            platform: DevicePlatform::Ios,
            grant: grant.clone(),
            paired_at_ms: TimestampMs::new(now - 10_000),
            revoked_at_ms: None,
            expired_at_ms: None,
            committed_invitation_id: None,
            notification_preview: Some(*preview.public()),
        })
        .expect("a device record");
    let sender = PushSenderRecordId::new(uuid(byte.wrapping_add(50)));
    controller
        .delivery()
        .configure(&DestinationRecord {
            id: DestinationId::new(device_id.to_string()).expect("an identifier"),
            destination: Destination::Push(Box::new(PushDestination {
                installation_id: InstallationId::new(uuid(byte.wrapping_add(80))),
                sender_record_id: sender,
                preview_keys: PreviewKeys::only(*preview.public(), 1),
                previews_enabled: true,
                mailbox_key: None,
            })),
            rule: Some(DeliveryRule {
                name: "anything that wants a person".to_owned(),
                grant_id: Some(grant.grant_id),
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(now),
        })
        .expect("a destination");
    controller
        .delivery_runtime()
        .credentials()
        .hold(PushDeliveryCredential {
            sender_record_id: sender,
            ..current_credential(now)
        });
    (device_id, sender, preview)
}

/// Waits, on a condition and nothing else, until `holds`.
async fn until_holds(what: &str, holds: impl FnMut() -> bool) {
    until_holds_saying(what, holds, String::new).await;
}

/// Waits as [`until_holds`] does, and says what the daemon holds when the patience runs out.
async fn until_holds_saying(
    what: &str,
    mut holds: impl FnMut() -> bool,
    describe: impl Fn() -> String,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !holds() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} never held: {}",
            describe()
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// What the delivery journal holds, one line for each notification.
fn journal_of(controller: &Controller) -> String {
    controller
        .delivery()
        .with(|producer| {
            Ok(producer
                .journal()
                .deliveries()
                .expect("a read")
                .iter()
                .map(|record| {
                    format!(
                        "{} {} {} {:?}",
                        record.destination_id,
                        record.event.stored(),
                        record.state,
                        record.detail
                    )
                })
                .collect::<Vec<_>>()
                .join("; "))
        })
        .expect("a read")
}

/// The authorisations the gateway was asked to deliver for, once each notification it took.
fn delivered_to(gateway: &DeliveringGateway) -> Vec<PushSenderRecordId> {
    gateway
        .asked()
        .into_iter()
        .filter(|asked| asked.url.ends_with("/api/push/deliver"))
        .map(|asked| {
            serde_json::from_slice::<PushDeliveryRequest>(&asked.body)
                .expect("a delivery request")
                .sender_record_id
        })
        .collect()
}

/// KR-REQ-16.12, KR-REQ-16.13, KR-REQ-18.01: a pending approval raised in the environment's
/// attention store is delivered by the running daemon, with nothing calling a pass, to every paired
/// device whose grant reaches its session and to no other. What the gateway is given in the clear
/// is the generic alert and nothing the approval said, and the same item is not delivered twice.
/// The control: a device whose grant selects another session is told nothing, and no record is
/// written for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_item_raised_in_the_attention_store_is_delivered_to_each_device_its_grant_reaches() {
    let (_temp, controller) = start_controller().await;
    let session_id = SessionId::new(uuid(90));
    let (_, first, _) = pair_phone(&controller, 10, SessionSelector::Any);
    let (_, second, _) = pair_phone(
        &controller,
        11,
        SessionSelector::These {
            session_ids: [session_id].into_iter().collect(),
        },
    );
    let (_, elsewhere, _) = pair_phone(
        &controller,
        12,
        SessionSelector::These {
            session_ids: [SessionId::new(uuid(91))].into_iter().collect(),
        },
    );
    let gateway = Arc::new(DeliveringGateway::default());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));

    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-write-hosts")])
        .expect("the store records the approval");
    until_holds_saying(
        "both devices being told",
        || delivered_to(&gateway).len() >= 2,
        || {
            format!(
                "journal [{}], waiting {:?}",
                journal_of(&controller),
                announcements_waiting(&controller)
            )
        },
    )
    .await;
    // The item is settled with the store once the journal holds it, and is never offered again.
    until_holds("the store being settled with", || {
        controller
            .attention()
            .take_for_delivery(|store, _| store.awaiting_delivery().ok())
            .ok()
            .flatten()
            == Some(0)
    })
    .await;

    let told = delivered_to(&gateway);
    assert_eq!(told.len(), 2, "one notification for each device: {told:?}");
    assert!(told.contains(&first) && told.contains(&second));
    assert!(
        !told.contains(&elsewhere),
        "a grant over another session is told nothing"
    );
    let rows = controller
        .delivery()
        .with(|producer| Ok(producer.journal().deliveries().expect("a read").len()))
        .expect("a read");
    assert_eq!(rows, 2, "and no record is written for it");

    // What is in the clear: the alert, and nothing of the approval or its session.
    for asked in gateway
        .asked()
        .into_iter()
        .filter(|asked| asked.url.ends_with("/api/push/deliver"))
    {
        let text = String::from_utf8_lossy(&asked.body).into_owned();
        let request: PushDeliveryRequest =
            serde_json::from_slice(&asked.body).expect("a delivery request");
        assert_eq!(request.hints.alert, PushAlert::ApprovalWaiting);
        for private in [
            "req-write-hosts",
            "write /etc/hosts",
            &session_id.to_string(),
        ] {
            assert!(
                !text.contains(private),
                "the request holds {private}: {text}"
            );
        }
    }
}

// ----- Privacy mode and the attention feed ------------------------------------------------------

/// Turns privacy mode on or off at the daemon's local socket, and returns where it stands.
async fn set_privacy(
    host: &net_support::Host,
    enabled: bool,
) -> kr_protocol::privacy::PrivacyReport {
    let mut client = host.client().await;
    client
        .mutate(
            kr_protocol::method::Method::PrivacySet,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::privacy::PrivacySetParams { enabled },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("privacy mode changes")
        .to_typed()
        .expect("decodes")
}

/// Where privacy mode stands at the daemon's local socket.
async fn privacy_report(host: &net_support::Host) -> kr_protocol::privacy::PrivacyReport {
    let mut client = host.client().await;
    client
        .request(
            kr_protocol::method::Method::PrivacyStatus,
            &kr_protocol::privacy::PrivacyStatusParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect("privacy mode's report")
        .to_typed()
        .expect("decodes")
}

/// A command that failed in session `session`, recorded in the environment's own source.
fn failed_command_in(session_id: SessionId, sequence: u64) -> kr_attention::SourceEvent {
    kr_attention::SourceEvent::new(
        kr_attention::EventCursor::new(kr_protocol::attention::AttentionSource::Receipts, sequence),
        TimestampMs::new(kr_ipc::now_ms().get()),
        kr_attention::EventKind::CommandCompleted {
            session_id,
            command: "cargo test".to_owned(),
            exit_code: 101,
        },
    )
}

/// The requests the gateway was asked to deliver, in the order they came.
fn requests_to(gateway: &DeliveringGateway) -> Vec<PushDeliveryRequest> {
    gateway
        .asked()
        .into_iter()
        .filter(|asked| asked.url.ends_with("/api/push/deliver"))
        .map(|asked| serde_json::from_slice(&asked.body).expect("a delivery request"))
        .collect()
}

/// Whether the attention store still holds an announcement nothing has taken.
fn announcements_waiting(controller: &Controller) -> Option<usize> {
    controller
        .attention()
        .take_for_delivery(|store, _| store.awaiting_delivery().ok())
        .ok()
        .flatten()
}

/// KR-REQ-24.27, KR-REQ-24.28, KR-REQ-16.13, KR-REQ-24.29: privacy mode fences content-bearing
/// outboxes and no late result of an earlier generation is published, while a pending approval
/// still alerts, with no body and no preview. A command that failed while privacy mode was on is
/// never sent after it ends, and is settled with the store rather than held. The approval's alert
/// is the one copy that left, and `privacy.status` lists it with its reference and says the
/// gateway can be asked to delete its record. The control: a command that fails after privacy mode
/// ends is delivered, with its preview.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_approval_alerts_without_a_preview_and_what_was_decided_in_private_is_never_sent()
{
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let session_id = SessionId::new(uuid(90));
    let (device_id, _, _) = pair_phone(controller, 10, SessionSelector::Any);
    let gateway = Arc::new(DeliveringGateway::default());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));

    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[
            pending_approval_in(session_id, 1, "req-write-hosts"),
            failed_command_in(session_id, 2),
        ])
        .expect("the store records both");
    until_holds("the approval's alert reaching the gateway", || {
        !requests_to(&gateway).is_empty()
    })
    .await;
    until_holds("both announcements being settled with", || {
        announcements_waiting(controller) == Some(0)
    })
    .await;
    until_holds("the alert being recorded as accepted", || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .any(|record| record.state == DeliveryState::Accepted))
            })
            .unwrap_or(false)
    })
    .await;
    let alerts = requests_to(&gateway);
    assert_eq!(
        alerts.len(),
        1,
        "the approval alerts and the failed command does not"
    );
    assert_eq!(alerts[0].hints.alert, PushAlert::ApprovalWaiting);
    assert!(
        alerts[0].preview.as_ref().is_none(),
        "the alert carries no preview"
    );

    // The one copy that left is listed with its reference, and the gateway can be asked to delete
    // its record.
    let report = privacy_report(&host).await;
    assert_eq!(report.exported.len(), 1, "{:?}", report.exported);
    assert_eq!(report.exported[0].kind, "notification");
    assert!(
        report.exported[0]
            .reference
            .contains(&device_id.to_string())
    );
    assert!(
        report.exported[0].deletable,
        "the gateway can be asked to delete its record"
    );
    assert!(report.unlisted.is_empty(), "{:?}", report.unlisted);

    set_privacy(&host, false).await;
    // The control, once the clock has moved past the moment privacy mode ended: an approval that
    // is raised after it is decided after it, and is delivered with its preview.
    let lifted = controller
        .delivery()
        .with(|producer| Ok(producer.journal().lifted_at_ms().expect("a read")))
        .expect("a read");
    until_holds("the clock moving past the end of privacy mode", || {
        kr_ipc::now_ms().get() > lifted + 1
    })
    .await;
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 3, "req-after")])
        .expect("the store records the approval");
    until_holds("the control being delivered", || {
        requests_to(&gateway).len() >= 2
    })
    .await;
    until_holds("the store being settled with", || {
        announcements_waiting(controller) == Some(0)
    })
    .await;
    let sent = requests_to(&gateway);
    assert_eq!(
        sent.len(),
        2,
        "the alert and the control, and nothing decided in private: {sent:?}"
    );
    assert!(
        sent[1].preview.as_ref().is_some(),
        "after privacy mode, with its preview"
    );
    let rows = controller
        .delivery()
        .with(|producer| Ok(producer.journal().deliveries().expect("a read").len()))
        .expect("a read");
    assert_eq!(rows, 2);
    host.stop().await;
}

/// A daemon in privacy mode whose one pending approval has alerted a paired phone through
/// `gateway`, so that `privacy.status` lists the one notification that left.
async fn a_host_whose_alert_left(
    gateway: &Arc<DeliveringGateway>,
) -> (
    net_support::Host,
    kr_protocol::privacy::PrivacyExported,
    PushSenderRecordId,
) {
    a_host_whose_alert_left_over(Arc::new(OneTransport(
        Arc::clone(gateway) as Arc<dyn kr_client::services::ServiceHttp>
    )))
    .await
}

/// [`a_host_whose_alert_left`], with the alert and every later exchange going through
/// `transports`.
async fn a_host_whose_alert_left_over(
    transports: Arc<dyn kr_controller::push::transport::DeliveryTransports>,
) -> (
    net_support::Host,
    kr_protocol::privacy::PrivacyExported,
    PushSenderRecordId,
) {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let (_, sender, _) = pair_phone(controller, 10, SessionSelector::Any);
    assert!(controller.attach_delivery_transport(transports));
    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[pending_approval_in(
            SessionId::new(uuid(90)),
            1,
            "req-write-hosts",
        )])
        .expect("the store records the approval");
    until_holds("the alert being accepted", || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .any(|record| record.state == DeliveryState::Accepted))
            })
            .unwrap_or(false)
    })
    .await;
    let report = privacy_report(&host).await;
    assert_eq!(report.exported.len(), 1, "{:?}", report.exported);
    let copy = report.exported[0].clone();
    (host, copy, sender)
}

/// Asks the daemon to delete the copy `privacy.status` lists under `reference`, as a person at
/// this machine does.
async fn delete_retained(
    host: &net_support::Host,
    reference: &str,
) -> Result<kr_protocol::privacy::PrivacyRetainedDeleteResult, kr_protocol::error::ProtocolError> {
    let mut client = host.client().await;
    client
        .mutate(
            kr_protocol::method::Method::PrivacyRetainedDelete,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::privacy::PrivacyRetainedDeleteParams {
                reference: reference.to_owned(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("a result of the declared shape"))
}

/// KR-REQ-24.29: a notification the gateway was given is listed as a copy the host can ask the
/// gateway to delete the record of, and the person's deletion asks the gateway under the
/// credential of the device it went to, names that one notification and no other, and is not
/// stopped by privacy mode. The notification is still shown as one that may have left: the
/// deletion recalls nothing a provider accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_can_have_the_gateway_delete_what_it_holds_for_a_notification_that_left() {
    let gateway = Arc::new(DeliveringGateway::default());
    let (host, copy, _) = a_host_whose_alert_left(&gateway).await;
    assert!(copy.deletable);
    let delivered = gateway.delivered();
    assert_eq!(delivered.len(), 1);
    assert!(
        gateway.forgets().is_empty(),
        "nothing is asked until the person asks"
    );

    let result = delete_retained(&host, &copy.reference)
        .await
        .expect("the gateway answered");

    assert!(result.deleted);
    let forgets = gateway.forgets();
    assert_eq!(forgets.len(), 1, "one request to delete");
    let asked: serde_json::Value = serde_json::from_slice(&forgets[0].body).expect("a request");
    assert_eq!(
        asked["notification_ids"],
        serde_json::json!([delivered[0]]),
        "it names the one notification that was listed and no other"
    );
    let credential = forgets[0]
        .headers
        .iter()
        .find(|(name, _)| name == "authorization")
        .expect("the request carries the device's credential");
    assert!(credential.1.starts_with("Bearer "));
    assert!(
        result
            .report
            .exported
            .iter()
            .any(|listed| listed.reference == copy.reference),
        "a copy that may have left is still shown"
    );
    host.stop().await;
}

/// KR-REQ-24.29: a deletion the gateway did not carry out is not reported as one. A gateway that
/// refuses the credential, one whose answer is about another notification, one that does not
/// answer, one that refuses the request under a code it publishes or under one it does not, and one
/// that takes no more deletions for now each leave the copy listed as it was, and the person is
/// told the gateway did not delete. Of a refusal the person is shown a published code and never
/// the gateway's own words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_the_gateway_did_not_carry_out_is_not_reported_as_one() {
    for (script, code, published) in [
        (
            ForgetScript::RefusesTheCredential,
            kr_protocol::error::ErrorCode::StorageUnavailable,
            None,
        ),
        (
            ForgetScript::AnswersAboutAnother(NotificationId::new(uuid(200))),
            kr_protocol::error::ErrorCode::StorageUnavailable,
            None,
        ),
        (
            ForgetScript::DoesNotAnswer,
            kr_protocol::error::ErrorCode::StorageUnavailable,
            None,
        ),
        (
            ForgetScript::Refuses("INTERNAL"),
            kr_protocol::error::ErrorCode::StorageUnavailable,
            Some("INTERNAL"),
        ),
        (
            ForgetScript::Refuses("A_CODE_THE_GATEWAY_NEVER_PUBLISHED"),
            kr_protocol::error::ErrorCode::StorageUnavailable,
            None,
        ),
        (
            ForgetScript::RateLimited,
            kr_protocol::error::ErrorCode::RateLimited,
            None,
        ),
    ] {
        let gateway = Arc::new(DeliveringGateway::forgetting(script));
        let (host, copy, _) = a_host_whose_alert_left(&gateway).await;

        let error = delete_retained(&host, &copy.reference)
            .await
            .expect_err("the gateway did not delete");

        assert_eq!(error.code, code, "{script:?}: {error:?}");
        assert!(
            !error.message.contains(GATEWAY_WORDS)
                && !error.message.contains("A_CODE_THE_GATEWAY_NEVER_PUBLISHED"),
            "{script:?}: only a published code is repeated: {}",
            error.message
        );
        if let Some(published) = published {
            assert!(
                error.message.contains(published),
                "{script:?}: the person is told the published code: {}",
                error.message
            );
        }
        assert_eq!(gateway.forgets().len(), 1, "{script:?}");
        let report = privacy_report(&host).await;
        assert_eq!(
            report.exported,
            vec![copy],
            "{script:?}: the copy is as it was"
        );
        host.stop().await;
    }
}

/// KR-REQ-24.29: whatever the gateway says it held, queued, settled or nothing, once it has
/// answered for the one notification the deletion is done: it holds nothing for it now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gateway_that_answers_for_the_notification_has_nothing_left_to_delete() {
    for held in ["queued", "settled", "none"] {
        let gateway = Arc::new(DeliveringGateway::forgetting(ForgetScript::Holds(held)));
        let (host, copy, _) = a_host_whose_alert_left(&gateway).await;

        let result = delete_retained(&host, &copy.reference)
            .await
            .unwrap_or_else(|error| panic!("{held}: {error:?}"));

        assert!(result.deleted, "{held}");
        assert_eq!(gateway.forgets().len(), 1, "{held}");
        host.stop().await;
    }
}

/// KR-REQ-24.29: the request for each notification is made under the credential of the device the
/// notification went to and no other. Two paired phones hold credentials of their own, one alert
/// reaches both, and each deletion carries the bearer that phone's alert was delivered under.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_deletion_is_asked_under_the_credential_of_the_device_its_notification_went_to() {
    let gateway = Arc::new(DeliveringGateway::default());
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let now = kr_ipc::now_ms().get();
    for byte in [10, 11] {
        let (_, sender, _) = pair_phone(controller, byte, SessionSelector::Any);
        controller
            .delivery_runtime()
            .credentials()
            .hold(PushDeliveryCredential {
                sender_record_id: sender,
                secret: SecretBytes32::from_bytes([byte; 32]),
                ..current_credential(now)
            });
    }
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[pending_approval_in(
            SessionId::new(uuid(90)),
            1,
            "req-write-hosts",
        )])
        .expect("the store records the approval");
    until_holds("the alert reaching both phones", || {
        gateway.delivered().len() == 2
    })
    .await;
    until_holds("both alerts being accepted", || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .filter(|record| record.state == DeliveryState::Accepted)
                    .count()
                    == 2)
            })
            .unwrap_or(false)
    })
    .await;
    let report = privacy_report(&host).await;
    assert_eq!(report.exported.len(), 2, "{:?}", report.exported);
    // The bearer each notification was delivered under.
    let delivered_under = |notification: &NotificationId| {
        gateway
            .asked()
            .into_iter()
            .filter(|asked| asked.url.ends_with("/api/push/deliver"))
            .find(|asked| {
                serde_json::from_slice::<PushDeliveryRequest>(&asked.body)
                    .is_ok_and(|request| request.notification_id == *notification)
            })
            .and_then(|asked| {
                asked
                    .headers
                    .into_iter()
                    .find(|(name, _)| name == "authorization")
            })
            .map(|(_, bearer)| bearer)
            .expect("the delivery carried a bearer")
    };

    for copy in &report.exported {
        delete_retained(&host, &copy.reference)
            .await
            .expect("the gateway answered");
    }

    let forgets = gateway.forgets();
    assert_eq!(forgets.len(), 2);
    let mut bearers = BTreeSet::new();
    for asked in &forgets {
        let notification = question_about_ids(&asked.body);
        let bearer = asked
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, bearer)| bearer.clone())
            .expect("the request carried a bearer");
        assert_eq!(
            bearer,
            delivered_under(&notification),
            "the deletion is asked under the credential its notification was delivered under"
        );
        bearers.insert(bearer);
    }
    assert_eq!(bearers.len(), 2, "the two phones' credentials differ");
    host.stop().await;
}

/// The one notification a request to delete names.
fn question_about_ids(body: &[u8]) -> NotificationId {
    let asked: serde_json::Value = serde_json::from_slice(body).expect("a JSON request");
    serde_json::from_value(asked["notification_ids"][0].clone()).expect("an identifier")
}

/// KR-REQ-24.29: the host asks the gateway about what it listed and nothing else. A reference no
/// copy carries asks nothing, and neither does a notification of a device whose credential this
/// host no longer holds, such as one unpaired since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_gateway_is_asked_only_about_a_listed_notification_the_host_holds_a_credential_for() {
    let gateway = Arc::new(DeliveringGateway::default());
    let (host, copy, sender) = a_host_whose_alert_left(&gateway).await;

    let error = delete_retained(&host, "a notification nobody listed")
        .await
        .expect_err("no copy carries that reference");
    assert_eq!(error.code, kr_protocol::error::ErrorCode::InvalidArgument);
    assert!(gateway.forgets().is_empty());

    host.controller()
        .delivery_runtime()
        .credentials()
        .forget(sender)
        .expect("the credential is let go of");
    let error = delete_retained(&host, &copy.reference)
        .await
        .expect_err("the host holds no credential to ask under");
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(gateway.forgets().is_empty(), "nothing left the host");
    host.stop().await;
}

/// KR-REQ-24.29: a notification stays offered for deletion when its device's destination is put
/// out of service by a rejected token, and the offer holds through a start of the daemon. A
/// destination out of service keeps its rule and the authorisation behind it, so the credential
/// the host asks the gateway under is still the host's to hold when the daemon starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_notification_of_a_destination_out_of_service_is_still_deleted_after_a_start() {
    let gateway = Arc::new(DeliveringGateway::default());
    let (host, copy, sender) = a_host_whose_alert_left(&gateway).await;
    assert!(copy.deletable);
    let controller = host.controller();
    // The credential is kept where a daemon that starts again reads it from.
    let credentials = controller.delivery_runtime().credentials();
    credentials
        .keep(credentials.held(sender).expect("a credential is held"))
        .expect("the credential is kept");
    let phone = DestinationId::new(DeviceId::new(uuid(10)).to_string()).expect("an identifier");
    let record = controller
        .delivery()
        .with(|producer| Ok(producer.journal().destination(&phone).expect("a read")))
        .expect("a read")
        .expect("the phone is a destination");
    controller
        .delivery()
        .disable(&record)
        .expect("the provider rejects the token");

    let host = host.restart().await;
    assert!(
        host.controller()
            .attach_delivery_transport(Arc::new(OneTransport(
                Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
            )))
    );

    let listed = privacy_report(&host).await.exported;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(
        listed[0].deletable,
        "the destination is out of service, not ended"
    );
    let result = delete_retained(&host, &copy.reference)
        .await
        .expect("the host still holds the credential to ask under");
    assert!(result.deleted);
    assert_eq!(gateway.forgets().len(), 1, "the gateway was asked");
    host.stop().await;
}

/// KR-REQ-24.29: the request is made under the authorisation the notification was sent under. The
/// journal keeps only a digest of the destination the notification was admitted for, so a device
/// that registers under another authorisation leaves the host unable to show which authorisation
/// sent it. The notification is listed as one the host holds no way to ask about, and the call
/// that names it asks the gateway nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_notification_sent_under_a_registration_since_replaced_is_not_deleted_under_the_new_one()
{
    let gateway = Arc::new(DeliveringGateway::default());
    let (host, copy, _) = a_host_whose_alert_left(&gateway).await;
    assert!(copy.deletable);
    let controller = host.controller();
    let phone = DestinationId::new(DeviceId::new(uuid(10)).to_string()).expect("an identifier");
    let mut record = controller
        .delivery()
        .with(|producer| Ok(producer.journal().destination(&phone).expect("a read")))
        .expect("a read")
        .expect("the phone is a destination");
    let registered_again = PushSenderRecordId::new(uuid(99));
    let Destination::Push(push) = &mut record.destination else {
        panic!("a paired device is a push destination");
    };
    push.sender_record_id = registered_again;
    controller
        .delivery()
        .configure(&record)
        .expect("the device registers again");
    controller
        .delivery_runtime()
        .credentials()
        .hold(PushDeliveryCredential {
            sender_record_id: registered_again,
            ..current_credential(kr_ipc::now_ms().get())
        });

    let listed = privacy_report(&host).await.exported;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].reference, copy.reference);
    assert!(
        !listed[0].deletable,
        "the credential the host holds now is another authorisation's"
    );
    let error = delete_retained(&host, &copy.reference)
        .await
        .expect_err("the host cannot say it deleted what it asked nothing about");
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(gateway.forgets().is_empty(), "nothing left the host");
    host.stop().await;
}

/// KR-REQ-24.29: the host asks the gateway to delete only a notification it will not present
/// again. A send on the wire whose detail is in a mailbox is listed and is not offered, because an
/// answer that the gateway holds nothing would stop no send still to come, and the host would
/// report a deletion that stopped nothing. The call that names it is refused and asks the gateway
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listed_notification_the_host_may_still_send_is_not_deleted_at_the_gateway() {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    pair_phone(controller, 10, SessionSelector::Any);
    let gateway = Arc::new(DeliveringGateway::holding());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    let on_the_wire = || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .any(|record| record.state == DeliveryState::InFlight))
            })
            .unwrap_or(false)
    };
    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[pending_approval_in(
            SessionId::new(uuid(90)),
            1,
            "req-write-hosts",
        )])
        .expect("the store records the approval");
    until_holds("the alert being on the wire", on_the_wire).await;
    // The alert's detail went into the device's mailbox, which is what lists a copy that has not
    // been answered.
    let path = host
        .tree()
        .environment()
        .state_dir()
        .join("delivery.sqlite3");
    rusqlite::Connection::open(&path)
        .expect("a second connection")
        .execute(
            "UPDATE delivery_notifications SET detail_left = 1 WHERE state = 'in_flight'",
            [],
        )
        .expect("the detail is recorded as left");

    let listed = privacy_report(&host).await.exported;
    let answer = match listed.first() {
        Some(copy) => Some(delete_retained(&host, &copy.reference).await),
        None => None,
    };
    let asked = gateway.forgets();
    // The held send is let go before anything is asserted, so a failure here ends the case and
    // does not leave a send that nothing will answer.
    gateway.release();
    until_holds("the held send being answered", || !on_the_wire()).await;
    host.stop().await;

    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(!listed[0].deletable, "its send is still to be answered");
    let error = answer
        .expect("the copy was listed")
        .expect_err("a send that may still be made is not deleted");
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(asked.is_empty(), "nothing left the host");
}

/// Transports that wait, once armed, at the moment a deletion asks where to send, until
/// released.
#[derive(Debug)]
struct HeldWhereToSend {
    gateway: Arc<dyn kr_client::services::ServiceHttp>,
    hold: Mutex<Hold>,
    changed: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct Hold {
    armed: bool,
    waiting: bool,
    released: bool,
}

impl HeldWhereToSend {
    fn over(gateway: Arc<dyn kr_client::services::ServiceHttp>) -> Self {
        Self {
            gateway,
            hold: Mutex::new(Hold::default()),
            changed: std::sync::Condvar::new(),
        }
    }

    /// The next request for a transport waits.
    fn arm(&self) {
        self.hold.lock().expect("not poisoned").armed = true;
    }

    /// Whether a request for a transport is waiting.
    fn waiting(&self) -> bool {
        self.hold.lock().expect("not poisoned").waiting
    }

    fn release(&self) {
        self.hold.lock().expect("not poisoned").released = true;
        self.changed.notify_all();
    }
}

impl kr_controller::push::transport::DeliveryTransports for HeldWhereToSend {
    fn to(
        &self,
        _origin: &kr_protocol::service::GatewayOrigin,
    ) -> Result<Arc<dyn kr_client::services::ServiceHttp>, String> {
        let mut hold = self.hold.lock().expect("not poisoned");
        if hold.armed {
            hold.armed = false;
            hold.waiting = true;
            while !hold.released {
                hold = self.changed.wait(hold).expect("not poisoned");
            }
            hold.waiting = false;
        }
        Ok(Arc::clone(&self.gateway))
    }

    fn outbound(&self) -> kr_controller::config::Outbound {
        kr_controller::config::Outbound::Direct
    }
}

/// KR-REQ-24.29: the authority a deletion was admitted under is asked again immediately before
/// the request is put, after the credential is found and the transport is resolved. A person whose
/// registration is withdrawn while the host works out where to send has nothing sent, and is not
/// shown the call's answer: the deletion's whole answer is a copy of older export records, so the
/// door tells it as an outcome that is not shown once the registration it was admitted under is
/// gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registration_withdrawn_while_a_deletion_finds_its_transport_sends_nothing() {
    let gateway = Arc::new(DeliveringGateway::default());
    let transports = Arc::new(HeldWhereToSend::over(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ));
    let (host, copy, _) = a_host_whose_alert_left_over(
        Arc::clone(&transports) as Arc<dyn kr_controller::push::transport::DeliveryTransports>
    )
    .await;
    assert!(copy.deletable);
    transports.arm();

    let (answer, ()) = tokio::join!(delete_retained(&host, &copy.reference), async {
        until_holds("the deletion waiting for its transport", || {
            transports.waiting()
        })
        .await;
        host.controller()
            .revoke_authority()
            .await
            .expect("the revocation is recorded");
        transports.release();
    });

    let error = answer.expect_err("the registration the call was admitted under is gone");
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error:?}"
    );
    assert!(
        error.message.contains("may have been carried out"),
        "{}",
        error.message
    );
    assert!(gateway.forgets().is_empty(), "nothing left the host");
    host.stop().await;
}

/// KR-REQ-24.27, KR-REQ-24.28: an alert privacy mode lets through, while it is on the wire, is not
/// cleanup of content captured before the boundary, so `privacy.status` reports the change complete
/// rather than waiting on it. The control: the same report names the work still outstanding while a
/// send of content from before the boundary is on the wire.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alert_on_the_wire_is_not_cleanup_privacy_mode_waits_for() {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let session_id = SessionId::new(uuid(90));
    pair_phone(controller, 10, SessionSelector::Any);
    let gateway = Arc::new(DeliveringGateway::holding());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    let on_the_wire = || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .any(|record| record.state == DeliveryState::InFlight))
            })
            .unwrap_or(false)
    };

    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-during")])
        .expect("the store records the approval");
    until_holds("the alert being on the wire", on_the_wire).await;
    let report = privacy_report(&host).await;
    assert_eq!(
        report.completion,
        kr_protocol::privacy::PrivacyCompletion::Complete,
        "an alert on the wire is not cleanup"
    );

    // The control: the same send, recorded as one admitted before the boundary, is cleanup the
    // report waits for.
    let path = host
        .tree()
        .environment()
        .state_dir()
        .join("delivery.sqlite3");
    let second = rusqlite::Connection::open(&path).expect("a second connection");
    second
        .execute(
            "UPDATE delivery_notifications SET privacy_generation = 0 WHERE state = 'in_flight'",
            [],
        )
        .expect("the send is recorded as one from before the boundary");
    let report = privacy_report(&host).await;
    assert!(
        matches!(
            report.completion,
            kr_protocol::privacy::PrivacyCompletion::Reconciling { .. }
        ),
        "{:?}",
        report.completion
    );
    second
        .execute(
            "UPDATE delivery_notifications SET privacy_generation = 1 WHERE state = 'in_flight'",
            [],
        )
        .expect("the record is put back");
    gateway.release();
    until_holds("the held send being answered", || !on_the_wire()).await;
    host.stop().await;
}

/// KR-REQ-24.29, KR-REQ-16.13: an alert privacy mode let through, whose outcome nobody knows, is
/// asked about while privacy mode is on, because it is of the generation in force and carries no
/// content; the answer settles it, and it is still listed as a copy that left. Once privacy mode is
/// off the alert's own generation has ended, and an alert left unknown is not asked about. The
/// sweeps here are the test's own, on a clock past the daemon's question backoff, so whether the
/// daemon's own sweep has asked first decides nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alert_whose_outcome_is_unknown_is_asked_about_while_privacy_mode_is_on() {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let session_id = SessionId::new(uuid(90));
    pair_phone(controller, 10, SessionSelector::Any);
    let gateway = Arc::new(DeliveringGateway::failing_with(503));
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));

    set_privacy(&host, true).await;
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-write-hosts")])
        .expect("the store records the approval");
    let alerts = || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .into_iter()
                    .map(|record| (record.notification_id, record.state))
                    .collect::<Vec<_>>())
            })
            .unwrap_or_default()
    };
    until_holds("the alert being left with an outcome nobody knows", || {
        alerts()
            .iter()
            .any(|(_, state)| *state == DeliveryState::OutcomeUnknown)
    })
    .await;
    let (alert, _) = alerts()[0];
    assert!(
        controller
            .delivery()
            .with(|producer| Ok(producer.journal().is_fenced().expect("a read")))
            .expect("a read"),
        "the journal is fenced, and the alert is of the fence's own generation"
    );

    // Asked about while privacy mode is on: the gateway holds it, and the record settles.
    let later = || kr_ipc::now_ms().get() + kr_delivery::push::QUESTION_BACKOFF_MS + 1;
    let status = GatewayDouble::queued();
    let resolved = controller
        .delivery()
        .resolve_unknown(
            &status,
            controller.delivery_runtime().credentials().as_ref(),
            &later,
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a sweep");
    assert_eq!(resolved, 1, "the question about the alert was asked");
    assert_eq!(status.questions(), 1);
    assert!(
        alerts()
            .iter()
            .any(|(id, state)| *id == alert && *state == DeliveryState::Accepted)
    );
    let again = controller
        .delivery()
        .resolve_unknown(
            &status,
            controller.delivery_runtime().credentials().as_ref(),
            &later,
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a second sweep");
    assert_eq!(
        (again, status.questions()),
        (0, 1),
        "nothing is left to ask"
    );
    let report = privacy_report(&host).await;
    assert_eq!(report.exported.len(), 1, "{:?}", report.exported);

    // A second alert left unknown, and then privacy mode ends: its generation has ended with it,
    // and nothing asks the gateway about it.
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 2, "req-second")])
        .expect("the store records the approval");
    until_holds(
        "the second alert being left with an outcome nobody knows",
        || {
            alerts()
                .iter()
                .any(|(id, state)| *id != alert && *state == DeliveryState::OutcomeUnknown)
        },
    )
    .await;
    set_privacy(&host, false).await;
    let silent = GatewayDouble::queued();
    let resolved = controller
        .delivery()
        .resolve_unknown(
            &silent,
            controller.delivery_runtime().credentials().as_ref(),
            &later,
            64,
            std::time::Duration::from_secs(60),
        )
        .expect("a sweep");
    assert_eq!(
        (resolved, silent.questions()),
        (0, 0),
        "an alert of a generation that has ended is not asked about"
    );
    assert!(
        alerts()
            .iter()
            .any(|(id, state)| *id != alert && *state == DeliveryState::OutcomeUnknown),
        "and it is left as it was"
    );
    host.stop().await;
}

/// KR-REQ-16.12, KR-REQ-10.40: a destination whose rule names a grant issued to a paired device, a
/// grant of the grant store, receives nothing once that device's pairing has ended, as a request
/// of the device's own would not be served either. The control: while the device is paired, the
/// same webhook under the same grant is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_webhook_under_a_grant_issued_to_a_device_is_told_nothing_once_the_device_is_unpaired() {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let session_id = SessionId::new(uuid(90));
    let (device_id, _, _) = pair_phone(controller, 10, SessionSelector::Any);
    let now = kr_ipc::now_ms().get();
    let issued = Grant {
        grant_id: GrantId::new(uuid(150)),
        authority_revision: controller.policy().authority_revision(),
        actions: [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect(),
        ..dummy_grant(device_id)
    };
    controller
        .sharing()
        .grants()
        .issue(
            &kr_controller::grants::GrantRecord {
                grant: issued.clone(),
                session_id: None,
                issued_at_ms: now - 20_000,
                activated_at_ms: Some(now - 10_000),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is issued");
    controller
        .delivery()
        .configure(&DestinationRecord {
            id: DestinationId::new("hook").expect("an identifier"),
            destination: Destination::External(ExternalDestination {
                kind: DestinationKind::Webhook,
                endpoint: "https://example.invalid/hook".to_owned(),
                idempotency: Idempotency::Unsupported,
                credential: None,
            }),
            rule: Some(DeliveryRule {
                name: "on a pending approval".to_owned(),
                grant_id: Some(issued.grant_id),
            }),
            enabled: true,
            configured_at_ms: TimestampMs::new(now),
        })
        .expect("a destination");
    let gateway = Arc::new(DeliveringGateway::default());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    let posts_to_the_webhook = || {
        gateway
            .asked()
            .iter()
            .filter(|asked| asked.url == "https://example.invalid/hook")
            .count()
    };

    // The control: the device is paired, and the webhook is told.
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-before")])
        .expect("the store records the approval");
    until_holds("the webhook being told while the device is paired", || {
        posts_to_the_webhook() == 1
    })
    .await;
    until_holds("the announcement being settled with", || {
        announcements_waiting(controller) == Some(0)
    })
    .await;

    // The device is unpaired: its pairing ends, and the grant issued to it stands in the store.
    controller
        .devices()
        .revoke(device_id, TimestampMs::new(kr_ipc::now_ms().get()))
        .expect("the device is unpaired");
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 2, "req-after")])
        .expect("the store records the approval");
    until_holds("the second announcement being settled with", || {
        announcements_waiting(controller) == Some(0)
    })
    .await;
    let for_the_webhook = || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .into_iter()
                    .filter(|record| record.destination_id.as_str() == "hook")
                    .map(|record| record.state)
                    .collect::<Vec<_>>())
            })
            .unwrap_or_default()
    };
    until_holds("the webhook's second notification being decided", || {
        for_the_webhook().len() == 2
    })
    .await;
    let states = for_the_webhook();
    assert!(
        states.contains(&DeliveryState::Refused),
        "the second notification is refused, not sent: {states:?}"
    );
    assert_eq!(
        posts_to_the_webhook(),
        1,
        "nothing more was sent to the webhook after the device was unpaired"
    );
    host.stop().await;
}

/// KR-REQ-24.29: a journal that cannot list what has left says so, under `unlisted` with its
/// reason, and never by an empty list. The control: the same daemon, with its journal whole, lists
/// the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_journal_that_cannot_list_what_left_says_so_rather_than_listing_nothing() {
    let host = net_support::Host::start_unowned().await;
    let controller = host.controller();
    let session_id = SessionId::new(uuid(90));
    pair_phone(controller, 10, SessionSelector::Any);
    let gateway = Arc::new(DeliveringGateway::default());
    assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
        Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
    ))));
    controller
        .attention()
        .observe(&[pending_approval_in(session_id, 1, "req-write-hosts")])
        .expect("the store records the approval");
    until_holds("the notification being accepted", || {
        controller
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .deliveries()
                    .expect("a read")
                    .iter()
                    .any(|record| record.state == DeliveryState::Accepted))
            })
            .unwrap_or(false)
    })
    .await;

    let report = privacy_report(&host).await;
    assert_eq!(report.exported.len(), 1, "{:?}", report.exported);
    assert!(report.unlisted.is_empty(), "{:?}", report.unlisted);

    // The journal loses the table the list is read from, as a store that has gone wrong does.
    let path = host
        .tree()
        .environment()
        .state_dir()
        .join("delivery.sqlite3");
    let second = rusqlite::Connection::open(&path).expect("a second connection");
    second
        .execute_batch("ALTER TABLE delivery_notifications RENAME TO delivery_notifications_gone")
        .expect("the table goes");
    let report = privacy_report(&host).await;
    second
        .execute_batch("ALTER TABLE delivery_notifications_gone RENAME TO delivery_notifications")
        .expect("the table comes back");
    assert!(
        report
            .unlisted
            .iter()
            .any(|gap| gap.subsystem == "delivery"),
        "the gap is reported: {:?}",
        report.unlisted
    );
    assert!(
        report
            .exported
            .iter()
            .all(|copy| !copy.kind.contains("notification")),
        "and nothing is listed in its place: {:?}",
        report.exported
    );
    host.stop().await;
}

/// KR-REQ-24.27, KR-REQ-18.08: privacy mode turned on between the take and the send sends nothing:
/// the notification the feed produced and no transport has presented yet is taken back at the
/// boundary, and the gateway is never asked about it. The control: with privacy mode left off, the
/// same notification is presented once a transport is attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_turned_on_between_the_take_and_the_send_sends_nothing() {
    for private in [false, true] {
        let host = net_support::Host::start_unowned().await;
        let controller = host.controller();
        let session_id = SessionId::new(uuid(90));
        pair_phone(controller, 10, SessionSelector::Any);
        controller
            .attention()
            .observe(&[pending_approval_in(session_id, 1, "req-write-hosts")])
            .expect("the store records the approval");
        // Taken and produced, and waiting for a transport.
        until_holds("the notification being queued", || {
            controller
                .delivery()
                .with(|producer| {
                    Ok(producer
                        .journal()
                        .deliveries()
                        .expect("a read")
                        .iter()
                        .any(|record| record.state == DeliveryState::Admitted))
                })
                .unwrap_or(false)
        })
        .await;
        if private {
            set_privacy(&host, true).await;
        }
        let gateway = Arc::new(DeliveringGateway::default());
        assert!(controller.attach_delivery_transport(Arc::new(OneTransport(
            Arc::clone(&gateway) as Arc<dyn kr_client::services::ServiceHttp>
        ))));
        let wanted = if private {
            DeliveryState::Cancelled
        } else {
            DeliveryState::Accepted
        };
        until_holds_saying(
            "the notification reaching its end",
            || {
                controller
                    .delivery()
                    .with(|producer| {
                        Ok(producer
                            .journal()
                            .deliveries()
                            .expect("a read")
                            .iter()
                            .any(|record| record.state == wanted))
                    })
                    .unwrap_or(false)
            },
            || journal_of(controller),
        )
        .await;
        assert_eq!(
            requests_to(&gateway).len(),
            usize::from(!private),
            "private {private}"
        );
        host.stop().await;
    }
}

// ----- Revocations owed to a gateway ------------------------------------------------------------

/// A gateway's answers to a host asking it to revoke, in the order they are given.
#[derive(Debug, Default)]
struct Revoking {
    answers: Mutex<std::collections::VecDeque<kr_controller::push::sender::RevocationAnswer>>,
    asked: Mutex<Vec<PushSenderRecordId>>,
}

impl kr_controller::push::sender::SenderRevocation for Revoking {
    fn revoke(
        &self,
        _origin: &kr_protocol::service::GatewayOrigin,
        sender_record_id: PushSenderRecordId,
    ) -> kr_controller::push::sender::RevocationAnswer {
        self.asked
            .lock()
            .expect("not poisoned")
            .push(sender_record_id);
        self.answers
            .lock()
            .expect("not poisoned")
            .pop_front()
            .expect("an answer the test gave")
    }
}

/// KR-REQ-16.10: a revocation the gateway did not take is asked for again, further apart each
/// time, until the gateway takes it; one the gateway says it never will take is not asked for
/// again; one owed for as long as a credential lives is given up, but only after it was asked for
/// a few times; and whatever the host still keeps of the authorisation goes before each ask.
#[test]
fn an_owed_revocation_is_asked_for_until_the_gateway_takes_it_or_says_it_never_will() {
    use kr_controller::push::sender::RevocationAnswer::{Gone, Later, Revoked};

    const MINUTE: u64 = 60_000;
    const DAY: u64 = 24 * 60 * MINUTE;
    let directory = tempfile::tempdir().expect("a directory");
    let module = DeliveryModule::open_at(
        &directory.path().join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    let t0 = 1_700_000_000_000_u64;
    let taken = PushSenderRecordId::new(uuid(1));
    let refused = PushSenderRecordId::new(uuid(2));
    let abandoned = PushSenderRecordId::new(uuid(3));
    module
        .with(|producer| {
            for id in [taken, refused, abandoned] {
                producer
                    .journal_mut()
                    .owe_revocation(id, "https://reach.invalid", t0)
                    .expect("a debt");
            }
            Ok(())
        })
        .expect("the debts are written");
    let due = |at: u64| -> Vec<PushSenderRecordId> {
        module
            .with(|producer| {
                Ok(producer
                    .journal()
                    .revocations_due(at, 16)
                    .expect("a read")
                    .into_iter()
                    .map(|owed| owed.sender_record_id)
                    .collect())
            })
            .expect("a read")
    };
    let forgotten = Mutex::new(Vec::new());
    let sweep = |at: u64, answers: Vec<kr_controller::push::sender::RevocationAnswer>| {
        let revoking = Revoking::default();
        *revoking.answers.lock().expect("not poisoned") = answers.into();
        let settled = module
            .settle_revocations(
                &revoking,
                &|id| {
                    forgotten.lock().expect("not poisoned").push(id);
                    true
                },
                &move || at,
            )
            .expect("a sweep");
        (
            settled,
            revoking.asked.lock().expect("not poisoned").clone(),
        )
    };

    // The first sweep: one the gateway cannot answer, one it refuses for good and one it cannot
    // answer either. The host's own copy of each goes before the gateway is asked.
    let (settled, asked) = sweep(
        t0,
        vec![
            Later("no answer".to_owned()),
            Gone("none".to_owned()),
            Later("no".to_owned()),
        ],
    );
    assert_eq!(settled, 1, "the refusal for good is settled");
    assert_eq!(asked.len(), 3);
    assert_eq!(
        forgotten.lock().expect("not poisoned").len(),
        3,
        "and each was forgotten first"
    );
    assert_eq!(due(t0), Vec::<PushSenderRecordId>::new(), "the rest wait");
    assert_eq!(due(t0 + 5 * MINUTE - 1).len(), 0);
    assert_eq!(
        due(t0 + 5 * MINUTE).len(),
        2,
        "five minutes later they are asked again"
    );

    // The second: the gateway takes one, and the other waits twice as long.
    let (settled, _) = sweep(t0 + 5 * MINUTE, vec![Revoked, Later("no".to_owned())]);
    assert_eq!(settled, 1);
    assert_eq!(due(t0 + 15 * MINUTE).len(), 1);
    assert_eq!(due(t0 + 15 * MINUTE - 1).len(), 0, "the wait doubled");

    // One the gateway never takes is asked for at least three times, and is given up only once it
    // has been owed for thirty days: a host that was off for a month has not been refused.
    let mut at = t0 + 15 * MINUTE;
    let mut times = 0;
    while !due(u64::MAX).is_empty() {
        let early = at < t0 + 30 * DAY;
        let (settled, _) = sweep(at, vec![Later("still no".to_owned())]);
        times += 1;
        assert!(times < 20, "the debt is given up");
        assert!(!early || settled == 0, "not given up before thirty days");
        // Three asks a few hours apart, and then a host that has been off for a month.
        at = if times < 3 {
            at + 7 * 60 * MINUTE
        } else {
            t0 + 31 * DAY
        };
    }
    assert!(
        times >= 4,
        "after the first ask, at least three more were made: {times}"
    );
}

/// KR-REQ-16.10: a debt is paid when the gateway has taken it and the host has let go of what it
/// kept of the authorisation. While the secret store refuses to give the credential up, the debt
/// stays owed, though the gateway has revoked the authorisation and whatever the debt has waited,
/// so a stored item that nothing else names is not forgotten.
#[test]
fn a_debt_stays_owed_while_the_host_cannot_let_go_of_what_it_kept() {
    use kr_controller::push::sender::RevocationAnswer::{Later, Revoked};

    const DAY: u64 = 24 * 60 * 60 * 1000;
    let directory = tempfile::tempdir().expect("a directory");
    let module = DeliveryModule::open_at(
        &directory.path().join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    let id = PushSenderRecordId::new(uuid(1));
    let t0 = 1_000;
    module
        .with(|producer| {
            producer
                .journal_mut()
                .owe_revocation(id, "https://reach.invalid", t0)
                .expect("a debt");
            Ok(())
        })
        .expect("the debt is written");
    let owed = || {
        module
            .with(|producer| Ok(producer.journal().owed_revocations().expect("a read").len()))
            .expect("a read")
    };
    let sweep = |at: u64, can_let_go: bool, answer| {
        let revoking = Revoking::default();
        *revoking.answers.lock().expect("not poisoned") = [answer].into();
        module
            .settle_revocations(&revoking, &|_| can_let_go, &move || at)
            .expect("a sweep")
    };
    assert_eq!(
        sweep(t0, false, Revoked),
        0,
        "the gateway revoked it, and the host kept its item"
    );
    assert_eq!(owed(), 1);

    // Asked again for as many days as it takes, with the gateway taking it or not answering: the
    // item is still there, so the debt is the only record that it is not to be kept.
    for (ask, answer) in [
        Later("no answer".to_owned()),
        Revoked,
        Later("no".to_owned()),
    ]
    .into_iter()
    .enumerate()
    {
        let at = t0 + (1 + u64::try_from(ask).expect("a few")) * DAY;
        assert_eq!(sweep(at, false, answer), 0);
    }
    for (ask, answer) in [Later("no answer".to_owned()), Revoked]
        .into_iter()
        .enumerate()
    {
        let at = t0 + 31 * DAY + u64::try_from(ask).expect("a few") * DAY;
        assert_eq!(
            sweep(at, false, answer),
            0,
            "not given up after thirty days and some asks while the item is kept"
        );
        assert_eq!(owed(), 1);
    }

    assert_eq!(
        sweep(t0 + 40 * DAY, true, Revoked),
        1,
        "and once the store lets go it is paid"
    );
    assert_eq!(owed(), 0);
}

/// KR-REQ-16.10: a host that was off for a month has not been refused by anyone. A revocation
/// first asked for after thirty days is asked for a few times more before it is given up.
#[test]
fn a_revocation_is_asked_for_a_few_times_before_it_is_given_up() {
    use kr_controller::push::sender::RevocationAnswer::Later;

    const HOUR: u64 = 60 * 60 * 1000;
    let directory = tempfile::tempdir().expect("a directory");
    let module = DeliveryModule::open_at(
        &directory.path().join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    let id = PushSenderRecordId::new(uuid(1));
    let t0 = 1_700_000_000_000_u64;
    module
        .with(|producer| {
            producer
                .journal_mut()
                .owe_revocation(id, "https://reach.invalid", t0)
                .expect("a debt");
            Ok(())
        })
        .expect("the debt is written");
    let still_owed = || {
        module
            .with(|producer| Ok(producer.journal().owed_revocations().expect("a read").len() == 1))
            .expect("a read")
    };
    // Nothing asked until a month and a day have gone by; then four asks, each after the last
    // one's wait, and only the fourth gives it up.
    let mut at = t0 + 31 * 24 * HOUR;
    for ask in 1..=4 {
        let revoking = Revoking::default();
        *revoking.answers.lock().expect("not poisoned") = [Later("no answer".to_owned())].into();
        module
            .settle_revocations(&revoking, &|_| true, &move || at)
            .expect("a sweep");
        assert_eq!(still_owed(), ask < 4, "after ask {ask}");
        at += 7 * HOUR;
    }
}

// ---------------------------------------------------------------------------------------------
// The encrypted object a preview refers to, placed in the device's mailbox
// ---------------------------------------------------------------------------------------------

/// A mailbox service a real placer reaches, and the device whose mailbox it holds.
///
/// The service is the stand-in that answers as the Worker's mailbox does; nothing between the
/// delivery module and it is a double.
struct MailboxService {
    web: Arc<kr_service_stand_in::ServiceWeb>,
    device: kr_crypto::keys::StoredEnvelopeKeyPair,
    placer: Arc<kr_controller::push::mailbox::MailboxPlacer>,
    _runtime: tokio::runtime::Runtime,
}

/// What a transport does as a request reaches the mailbox service, before the service answers it.
type OnRequest = Box<dyn Fn() + Send + Sync>;

/// The mailbox service, reached through a transport that lets a test act as a request arrives.
struct Reached {
    web: Arc<kr_service_stand_in::ServiceWeb>,
    on_request: OnRequest,
}

impl std::fmt::Debug for Reached {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Reached")
    }
}

impl kr_client::services::ServiceHttp for Reached {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [kr_client::services::ServiceHeader<'a>],
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::ServiceHttpAnswer> {
        (self.on_request)();
        self.web.post_json(url, body, headers)
    }
}

impl MailboxService {
    /// The route a delivery goes to.
    const DELIVER: &'static str = "/api/mailbox/deliver";

    /// A service and a device whose mailbox it holds, with a placer that reaches it, not yet
    /// selected by any delivery module. `on_request` runs as each request arrives.
    fn standing(on_request: OnRequest) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let web = Arc::new(kr_service_stand_in::ServiceWeb::new());
        let placer = Arc::new(kr_controller::push::mailbox::MailboxPlacer::new(
            kr_protocol::service::GatewayOrigin::new(web.origin()).expect("an origin"),
            Arc::new(OneTransport(Arc::new(Reached {
                web: Arc::clone(&web),
                on_request,
            }))),
            Arc::new(kr_controller::push::sender::HostSigner::new(
                kr_crypto::keys::AuthorisationKeyPair::generate().expect("a keypair"),
            )),
            runtime.handle().clone(),
        ));
        Self {
            web,
            device: kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
            placer,
            _runtime: runtime,
        }
    }

    /// Selects the service for the environment's delivery module, the way the daemon does when its
    /// configuration document names a mailbox service.
    fn attach(environment: &Environment) -> Self {
        Self::attach_acting(environment, Box::new(|| {}))
    }

    /// As [`Self::attach`], with `on_request` run as each request arrives.
    fn attach_acting(environment: &Environment, on_request: OnRequest) -> Self {
        let service = Self::standing(on_request);
        assert!(
            environment
                .module
                .attach_placer(Arc::clone(&service.placer) as Arc<_>)
        );
        service
    }

    /// What the device's mailbox holds.
    fn held(&self) -> Vec<kr_protocol::mailbox::SealedEnvelope> {
        self.web.mailbox_envelopes(self.device.public())
    }

    /// How many deliveries the service was asked for.
    fn asked(&self) -> usize {
        self.web.requests_to(Self::DELIVER)
    }

    /// Fills the device's mailbox to what one writer may hold of it, with items from the key this
    /// host signs its requests with, as a host does that has left it as many notifications.
    fn fill_what_one_writer_may_hold(&self, now: u64) {
        use kr_controller::push::mailbox::ObjectPlacer as _;
        let host = kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair");
        let host = &host;
        for number in 0..128_u8 {
            let item = kr_crypto::envelope::seal_envelope(
                host,
                self.device.public(),
                &kr_protocol::mailbox::EnvelopePlaintext {
                    version: kr_protocol::mailbox::EnvelopeVersion::V1,
                    envelope_id: kr_protocol::ids::EnvelopeId::new(uuid(number)),
                    sender_key_id: kr_crypto::keys::key_id(
                        kr_protocol::pairing::KeyPurpose::StoredEnvelope,
                        host.public().as_bytes(),
                    ),
                    recipient_key_id: kr_crypto::keys::key_id(
                        kr_protocol::pairing::KeyPurpose::StoredEnvelope,
                        self.device.public().as_bytes(),
                    ),
                    payload_type: kr_protocol::mailbox::MailboxPayloadType::StateReference,
                    created_at_ms: TimestampMs::new(now),
                    expires_at_ms: TimestampMs::new(now + 60 * 60 * 1000),
                    grant_id: Nullable::null(),
                    environment_id: Nullable::null(),
                    session_id: Nullable::null(),
                    session_epoch: Nullable::null(),
                    thread_id: Nullable::null(),
                    payload: kr_protocol::scalars::Bytes::new(vec![number; 64]),
                },
            )
            .expect("a sealed item");
            assert_eq!(
                self.placer.place(self.device.public(), &item),
                kr_controller::push::mailbox::Placement::Placed,
                "item {number}"
            );
        }
    }
}

/// A gateway that records how many objects the device's mailbox held each time a push was
/// presented, which is how a test sees which came first.
#[derive(Debug)]
struct WatchedGateway {
    inner: GatewayDouble,
    web: Arc<kr_service_stand_in::ServiceWeb>,
    device: kr_protocol::scalars::StoredEnvelopeKey,
    held_at_the_push: Mutex<Vec<usize>>,
}

impl WatchedGateway {
    fn over(service: &MailboxService) -> Self {
        Self::over_answering(service, Vec::new())
    }

    /// A gateway that answers the pushes it is presented with as `answers` say, and takes the
    /// ones after them.
    fn over_answering(service: &MailboxService, answers: Vec<SendOutcome>) -> Self {
        Self {
            inner: GatewayDouble::answering(answers),
            web: Arc::clone(&service.web),
            device: *service.device.public(),
            held_at_the_push: Mutex::new(Vec::new()),
        }
    }

    fn held_at_the_push(&self) -> Vec<usize> {
        self.held_at_the_push
            .lock()
            .expect("the double is not poisoned")
            .clone()
    }
}

impl PushSender for WatchedGateway {
    fn send(
        &self,
        _credential: &PushDeliveryCredential,
        request: &PushDeliveryRequest,
    ) -> SendOutcome {
        self.held_at_the_push
            .lock()
            .expect("the double is not poisoned")
            .push(self.web.mailbox_envelopes(&self.device).len());
        self.inner.next(request)
    }
}

impl DeliveryStatus for WatchedGateway {
    fn status(
        &self,
        credential: &PushDeliveryCredential,
        notification_id: NotificationId,
    ) -> StatusAnswer {
        self.inner.status(credential, notification_id)
    }
}

/// A delivery module whose host mailbox key the test keeps, so that it can open what the host
/// sealed to a device.
fn environment_keeping_the_hosts_mailbox_key()
-> (Environment, kr_protocol::scalars::StoredEnvelopeKey) {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("delivery.sqlite3");
    let host_mailbox = kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair");
    let host_public = *host_mailbox.public();
    let module = DeliveryModule::open_at(
        &path,
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        host_mailbox,
        secrets(),
    )
    .expect("a delivery module");
    (
        Environment {
            module,
            device_preview: kr_crypto::keys::NotificationPreviewKeyPair::generate()
                .expect("a keypair"),
            _directory: directory,
            path,
        },
        host_public,
    )
}

/// A paired device that wants previews, reachable at `mailbox` and no other mailbox.
fn phone_at(
    environment: &Environment,
    mailbox: kr_protocol::scalars::StoredEnvelopeKey,
) -> DestinationRecord {
    let mut destination = push_destination(environment, true);
    if let Destination::Push(push) = &mut destination.destination {
        push.mailbox_key = Some(mailbox);
    }
    destination
}

/// The time on this machine's clock, which is the clock the mailbox service judges an item's
/// expiry by.
fn real_now() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a clock after 1970")
            .as_millis(),
    )
    .expect("a time in range")
}

/// Queues a notification whose detail does not fit in a push, at `now`, for a device whose mailbox
/// is `service`'s, and returns the identifier of the object its preview refers to.
fn queue_an_oversized_notification(
    environment: &Environment,
    service: &MailboxService,
    now: u64,
) -> kr_protocol::ids::EnvelopeId {
    queue_an_oversized_notification_living(
        environment,
        service,
        now,
        DEFAULT_NOTIFICATION_LIFETIME_MS,
    )
}

/// As [`queue_an_oversized_notification`], for a notification that is worth presenting for
/// `lifetime_ms`.
fn queue_an_oversized_notification_living(
    environment: &Environment,
    service: &MailboxService,
    now: u64,
    lifetime_ms: u64,
) -> kr_protocol::ids::EnvelopeId {
    let destination = phone_at(environment, *service.device.public());
    environment
        .module
        .configure(&destination)
        .expect("a destination");
    let mut notice = notice(1, &"x".repeat(1_400));
    notice.observed_at_ms = TimestampMs::new(now);
    notice.expires_at_ms = TimestampMs::new(now + lifetime_ms);
    notice.audience = Audience::Sessions {
        sessions: vec![session()],
        at_ms: now,
    };
    environment
        .module
        .with(|producer| {
            let taken = notice.taken(1).expect("an event record");
            producer
                .take(EventSource::Attention, "session-1", &[taken], 1, now)
                .expect("a page");
            producer
                .produce(
                    &notice,
                    std::slice::from_ref(&destination),
                    &Granted(BTreeSet::new()),
                    &[],
                    now,
                )
                .expect("a decision");
            let record = producer.journal().deliveries().expect("a read").remove(0);
            let request: PushDeliveryRequest =
                serde_json::from_slice(record.content.as_ref().expect("a body"))
                    .expect("a request");
            let body = kr_delivery::preview::open_preview(
                &environment.device_preview,
                producer.preview_public(),
                request.preview.as_ref().expect("a preview"),
                now + 1,
            )
            .expect("the preview opens");
            let object = *body.detail_object.as_ref().expect("a reference");
            assert!(
                producer.journal().object(object).expect("a read").is_some(),
                "the object is owed to the mailbox"
            );
            Ok(object)
        })
        .expect("a read")
}

/// Runs one pass at `now_ms`, with the push going through `gateway`.
fn pass_at(environment: &Environment, gateway: &WatchedGateway, now_ms: u64) -> usize {
    environment
        .module
        .run_due(
            gateway,
            gateway,
            &held(now_ms + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &move || now_ms,
        )
        .expect("a pass")
}

/// The state the one notification is in.
fn the_notification_is(environment: &Environment) -> (DeliveryState, String) {
    environment
        .module
        .with(|producer| {
            let record = producer.journal().deliveries().expect("a read").remove(0);
            Ok((record.state, record.detail.unwrap_or_default()))
        })
        .expect("a read")
}

/// Whether the host still owes the mailbox the object.
fn the_object_is_owed(environment: &Environment, object: kr_protocol::ids::EnvelopeId) -> bool {
    environment
        .module
        .with(|producer| Ok(producer.journal().object(object).expect("a read").is_some()))
        .expect("a read")
}

/// KR-REQ-09.21: the detail a preview refers to is in the device's mailbox before the push that
/// refers to it is presented, sealed so that only the device opens it, and the host owes the
/// mailbox nothing after it.
#[test]
fn a_detail_that_does_not_fit_is_in_the_devices_mailbox_before_the_push_that_refers_to_it() {
    let (environment, host_public) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    let object = queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(
        gateway.held_at_the_push(),
        [1],
        "the mailbox held the object when the push was presented"
    );
    let held = service.held();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].routing.envelope_id, object);
    let opened =
        kr_crypto::envelope::open_envelope(&service.device, &host_public, &held[0], now + 1)
            .expect("the device opens the object");
    let body: kr_delivery::preview::PreviewBody =
        kr_cbor::from_canonical_slice(opened.payload.as_slice(), &kr_cbor::Limits::DEFAULT)
            .expect("the whole body");
    assert_eq!(body.summary.len(), 1_400, "nothing was trimmed");
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
    assert!(
        !the_object_is_owed(&environment, object),
        "what is in the mailbox is not owed to it"
    );
}

/// KR-REQ-09.21: a mailbox service that cannot take the object holds the push back, and the push
/// is not presented before the service said it would take requests again; once it has, the object
/// is placed and then the push is presented.
#[test]
fn a_mailbox_service_that_asks_for_later_holds_the_push_back_until_it_has() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    let object = queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(120),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);
    assert!(
        gateway.held_at_the_push().is_empty(),
        "no push was presented"
    );
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Retrying);
    assert!(the_object_is_owed(&environment, object));

    // Not before the service's delay, though the notification's own backoff is shorter.
    assert_eq!(pass_at(&environment, &gateway, now + 119_000), 0);
    assert_eq!(service.asked(), 1);

    assert_eq!(pass_at(&environment, &gateway, now + 121_000), 1);
    assert_eq!(gateway.held_at_the_push(), [1]);
    assert_eq!(service.held().len(), 1);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// KR-REQ-09.21: a delivery whose answer was lost is placed again and stored once: the service
/// recognises the envelope, and the push waits for the answer that tells the host it is there.
#[test]
fn a_delivery_whose_answer_was_lost_is_placed_again_and_stored_once() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::After,
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);
    assert_eq!(service.held().len(), 1, "the service did store it");
    assert!(
        gateway.held_at_the_push().is_empty(),
        "and the host, not knowing, presented nothing"
    );

    assert_eq!(pass_at(&environment, &gateway, now + 60 * 60 * 1000), 1);
    assert_eq!(service.asked(), 2);
    assert_eq!(service.held().len(), 1, "stored once");
    assert_eq!(gateway.held_at_the_push(), [1]);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// KR-REQ-09.21: a mailbox that will not take the object does not keep a person from being told:
/// the push is presented without its detail, nothing is dropped silently, and the record says the
/// mailbox did not take it. The mailbox is full, by what one writer may leave in it.
#[test]
fn a_mailbox_that_is_full_does_not_hold_the_push_back() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    service.fill_what_one_writer_may_hold(now);
    let filled = service.held().len();
    let object = queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(
        gateway.held_at_the_push(),
        [filled],
        "presented, without its detail"
    );
    assert_eq!(service.held().len(), filled, "and nothing more was stored");
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(detail.contains("mailbox"), "the record says why: {detail}");
    assert!(
        !the_object_is_owed(&environment, object),
        "and the host does not ask a mailbox that said no again"
    );
    assert_eq!(service.asked(), filled + 1);
}

/// KR-REQ-09.21: a mailbox service that stays down does not keep a person from being told. The push
/// waits through four attempts, the fifth asks the mailbox once more and goes without the detail,
/// and the gateway keeps its last attempts.
#[test]
fn a_mailbox_that_stays_down_does_not_keep_a_person_from_being_told() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);
    let waiting = kr_delivery::push::MAX_ATTEMPTS - 3;
    for nth in 1..=kr_delivery::push::MAX_ATTEMPTS {
        service.web.fail(
            MailboxService::DELIVER,
            u32::try_from(nth).expect("a small count"),
            kr_service_stand_in::Moment::Refuse {
                status: 503,
                code: "SERVICE_UNAVAILABLE",
                retry_after_seconds: None,
            },
        );
    }

    for attempt in 0..waiting - 1 {
        assert_eq!(pass_at(&environment, &gateway, now + attempt * 600_000), 1);
        assert!(gateway.held_at_the_push().is_empty(), "attempt {attempt}");
        assert_eq!(the_notification_is(&environment).0, DeliveryState::Retrying);
    }
    assert_eq!(
        pass_at(&environment, &gateway, now + (waiting - 1) * 600_000),
        1
    );

    assert_eq!(
        gateway.held_at_the_push(),
        [0],
        "presented, without its detail"
    );
    assert!(service.held().is_empty());
    assert_eq!(
        service.asked(),
        usize::try_from(waiting).expect("a small count"),
        "and the mailbox was asked in the attempts it may wait for and no other"
    );
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(detail.contains("mailbox"), "the record says why: {detail}");
}

/// KR-REQ-09.21: a wait that would leave the notification no more than the longest wait of its own
/// schedule is not made. The service asks for five minutes, which is as long as a wait is
/// honoured, and the notification has six, so the push is presented at once, without its detail.
#[test]
fn a_wait_that_would_leave_the_notification_less_than_the_room_is_not_made() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 6 * 60_000);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(300),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(gateway.held_at_the_push(), [0]);
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(detail.contains("mailbox"), "{detail}");
}

/// KR-REQ-09.21: a wait that would leave the notification exactly the room is not made either: the
/// edge is exclusive here as it is for the first look. The service asks for five minutes and the
/// notification has ten, so the next attempt would leave exactly five minutes; the mailbox was
/// asked once, and the push goes at once without its detail.
#[test]
fn a_wait_that_would_leave_the_notification_exactly_the_room_is_not_made() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 10 * 60_000);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(300),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(service.asked(), 1);
    assert_eq!(gateway.held_at_the_push(), [0]);
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(detail.contains("mailbox"), "{detail}");
}

/// KR-REQ-09.21: the deadline is asked again when the placement ends. A notification whose
/// placement takes far longer than a request may, so that it has expired when the exchange ends,
/// is not presented; its detail did reach the mailbox, so the journal keeps it among the copies
/// that left.
#[test]
fn a_notification_that_expires_while_its_detail_is_placed_is_not_presented() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let time = Arc::new(std::sync::atomic::AtomicU64::new(now));
    let service = MailboxService::attach_acting(&environment, {
        let time = Arc::clone(&time);
        Box::new(move || {
            time.store(now + 7 * 60_000, std::sync::atomic::Ordering::SeqCst);
        })
    });
    queue_an_oversized_notification_living(&environment, &service, now, 6 * 60_000);
    let gateway = WatchedGateway::over(&service);

    let clock = {
        let time = Arc::clone(&time);
        move || time.load(std::sync::atomic::Ordering::SeqCst)
    };
    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Granted(BTreeSet::new()),
            &clock,
        )
        .expect("a pass");

    assert_eq!(service.held().len(), 1, "the detail did reach the mailbox");
    assert!(
        gateway.held_at_the_push().is_empty(),
        "and the push was not presented"
    );
    let (state, _) = the_notification_is(&environment);
    assert_eq!(
        state,
        DeliveryState::Expired,
        "the push did not go, and the record says what it is: expired"
    );
    assert_eq!(
        exported_notifications(&environment),
        1,
        "and the journal lists the copy of its detail that left"
    );
}

/// A recipient authority that holds until it is told it has ended.
#[derive(Debug)]
struct Until(Arc<std::sync::atomic::AtomicBool>);

impl RecipientAuthority for Until {
    fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope> {
        (!self.0.load(std::sync::atomic::Ordering::SeqCst))
            .then(|| Granted(BTreeSet::new()).scope_for(rule))
            .flatten()
    }

    fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope> {
        (!self.0.load(std::sync::atomic::Ordering::SeqCst))
            .then(|| Granted(BTreeSet::new()).device_scope(destination))
            .flatten()
    }
}

/// How many notifications the journal lists among the copies that left this host.
fn exported_notifications(environment: &Environment) -> usize {
    environment
        .module
        .with(|producer| Ok(producer.journal().exported().expect("a read").len()))
        .expect("a read")
}

/// KR-REQ-09.21: the placement is made under the recipient's authority and the authority is asked
/// again when it ends. A grant that ends while the object is on the wire leaves the push unsent.
#[test]
fn a_grant_that_ends_while_its_detail_is_placed_leaves_the_push_unsent() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service = MailboxService::attach_acting(&environment, {
        let ended = Arc::clone(&ended);
        Box::new(move || ended.store(true, std::sync::atomic::Ordering::SeqCst))
    });
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    let attempted = environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Until(ended),
            &at(now),
        )
        .expect("a pass");

    assert_eq!(attempted, 1);
    assert_eq!(service.asked(), 1, "the object was placed");
    assert!(
        gateway.held_at_the_push().is_empty(),
        "and the push was not presented to a recipient whose grant had ended"
    );
    assert_eq!(
        the_notification_is(&environment).0,
        DeliveryState::Revoked,
        "the push did not go, and the record says what it is: revoked"
    );
    assert_eq!(
        exported_notifications(&environment),
        1,
        "and the journal lists the copy of its detail that left"
    );
}

/// KR-REQ-09.21: an object is owed to a mailbox only while a push can refer to it. A notification
/// that expires unsent leaves no object behind.
#[test]
fn an_object_is_not_kept_for_a_notification_that_will_not_be_presented() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::standing(Box::new(|| {}));
    let expiring = queue_an_oversized_notification_living(&environment, &service, now, 60_000);
    let gateway = WatchedGateway::over(&service);

    // The pass finds it past its expiry, as a host that was stopped does.
    assert_eq!(pass_at(&environment, &gateway, now + 61_000), 0);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Expired);
    assert!(!the_object_is_owed(&environment, expiring));
}

/// KR-REQ-09.21: a service that asks for five minutes, as long as a wait is honoured, is waited
/// for: the push is not presented before the time named, and goes with its detail after it.
#[test]
fn a_mailbox_that_asks_for_five_minutes_is_waited_for() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(300),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);
    assert!(gateway.held_at_the_push().is_empty());
    assert_eq!(
        pass_at(&environment, &gateway, now + 299_000),
        0,
        "not before the time named"
    );

    assert_eq!(pass_at(&environment, &gateway, now + 300_000), 1);
    assert_eq!(gateway.held_at_the_push(), [1], "and then with its detail");
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// KR-REQ-09.21: a notification with no more life left than the limit of its own schedule's waits
/// is presented without its detail, and the mailbox is not asked: the exchange and a wait could
/// each cost it the push.
#[test]
fn a_notification_with_little_life_left_is_sent_without_asking_the_mailbox() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 4 * 60_000);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(service.asked(), 0);
    assert_eq!(gateway.held_at_the_push(), [0]);
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(detail.contains("mailbox"), "the record says why: {detail}");
}

/// KR-REQ-09.21: a service that asks to be left alone for longer than the longest wait the
/// notification's own schedule makes is not waited for, whatever is left of the notification.
#[test]
fn a_mailbox_that_asks_for_an_hour_is_not_waited_for() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(3_600),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(gateway.held_at_the_push(), [0]);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// KR-REQ-09.21: a push that goes without its detail does not ask the mailbox again at its next
/// attempt. The service asks for an hour, the push goes, the gateway does not take it, and the
/// next attempt goes to the gateway alone.
#[test]
fn a_push_that_went_without_its_detail_does_not_ask_the_mailbox_again() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over_answering(
        &service,
        vec![SendOutcome::NotDispatched {
            detail: "the gateway could not be reached".to_owned(),
        }],
    );
    service.web.fail(
        MailboxService::DELIVER,
        1,
        kr_service_stand_in::Moment::Refuse {
            status: 503,
            code: "SERVICE_UNAVAILABLE",
            retry_after_seconds: Some(3_600),
        },
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Retrying);
    assert_eq!(pass_at(&environment, &gateway, now + 10 * 60_000), 1);

    assert_eq!(gateway.held_at_the_push(), [0, 0], "two pushes, no detail");
    assert_eq!(service.asked(), 1, "and the mailbox was asked once");
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// A transport whose proxy's login stops every request before it is sent, and that counts the
/// requests it was asked for.
#[derive(Debug, Default)]
struct StoppedByTheLogin {
    asked: std::sync::atomic::AtomicUsize,
}

impl kr_client::services::ServiceHttp for StoppedByTheLogin {
    fn post_json<'a>(
        &'a self,
        _url: &'a str,
        _body: &'a [u8],
        _headers: &'a [kr_client::services::ServiceHeader<'a>],
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::ServiceHttpAnswer> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            Err(kr_client::error::ClientError::ProxyLogin(
                kr_transport::proxy::ProxyLoginKind::Refused,
            ))
        })
    }
}

/// A mailbox service whose requests the proxy's login stops, attached to the environment: the
/// service stand-in is never reached, and the transport counts what the placer asked of it.
fn mailbox_behind_a_stopped_login(
    environment: &Environment,
) -> (MailboxService, Arc<StoppedByTheLogin>) {
    let service = MailboxService::standing(Box::new(|| {}));
    let transport = Arc::new(StoppedByTheLogin::default());
    let placer = Arc::new(kr_controller::push::mailbox::MailboxPlacer::new(
        kr_protocol::service::GatewayOrigin::new(service.web.origin()).expect("an origin"),
        Arc::new(OneTransport(
            Arc::clone(&transport) as Arc<dyn kr_client::services::ServiceHttp>
        )),
        Arc::new(kr_controller::push::sender::HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a keypair"),
        )),
        service._runtime.handle().clone(),
    ));
    assert!(environment.module.attach_placer(placer as Arc<_>));
    (service, transport)
}

/// KR-REQ-10.02: a mailbox request that the proxy's login stopped is held for the host's restart,
/// and the push does not wait for it: the push goes without its detail in the pass that found it,
/// its record says the mailbox service was not asked, and no later pass is made for it.
#[test]
fn a_detail_the_proxy_login_stopped_is_not_waited_for_and_no_later_pass_asks_for_it() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let (service, transport) = mailbox_behind_a_stopped_login(&environment);
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(
        gateway.held_at_the_push(),
        [0],
        "the push went with no detail"
    );
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(
        detail.contains("the mailbox service was not asked"),
        "the record says why: {detail}"
    );
    assert_eq!(
        pass_at(&environment, &gateway, now + 86_400_000),
        0,
        "nothing is scheduled for a day"
    );
    assert_eq!(service.asked(), 0, "the mailbox service was never reached");
    assert_eq!(transport.asked.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// KR-REQ-10.02: the host still owes the mailbox the object while the push that refers to it needs
/// another attempt, and that attempt goes without the detail again, with the same words, and
/// leaves nothing owed once the push is taken.
#[test]
fn a_held_detail_stays_owed_while_the_push_retries_and_is_given_up_with_it() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let (service, transport) = mailbox_behind_a_stopped_login(&environment);
    let object = queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over_answering(
        &service,
        vec![SendOutcome::NotDispatched {
            detail: "the gateway could not be reached".to_owned(),
        }],
    );

    assert_eq!(pass_at(&environment, &gateway, now), 1);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Retrying);
    assert!(
        the_object_is_owed(&environment, object),
        "the object is owed while the push retries"
    );
    assert_eq!(
        transport.asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the first pass asked the placer once"
    );

    assert_eq!(pass_at(&environment, &gateway, now + 10 * 60_000), 1);
    assert_eq!(gateway.held_at_the_push(), [0, 0], "two pushes, no detail");
    let (state, detail) = the_notification_is(&environment);
    assert_eq!(state, DeliveryState::Accepted);
    assert!(
        detail.contains("the mailbox service was not asked"),
        "{detail}"
    );
    assert!(
        !the_object_is_owed(&environment, object),
        "nothing is owed once the push is taken"
    );
    assert_eq!(service.asked(), 0, "the mailbox service was never reached");
    assert_eq!(
        transport.asked.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "each pass asks the placer once, and the transport stops each request before it is sent: \
         the first pass and the retry"
    );
}

/// A recipient authority that moves the clock on when it is asked for the `nth` time, as an
/// authority that takes a while to answer does.
#[derive(Debug)]
struct Slow {
    asked: std::sync::atomic::AtomicU64,
    nth: u64,
    time: Arc<std::sync::atomic::AtomicU64>,
    to: u64,
}

impl RecipientAuthority for Slow {
    fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope> {
        Granted(BTreeSet::new()).scope_for(rule)
    }

    fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope> {
        let asked = self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if asked == self.nth {
            self.time
                .store(self.to, std::sync::atomic::Ordering::SeqCst);
        }
        Granted(BTreeSet::new()).device_scope(destination)
    }
}

/// KR-REQ-09.21: the deadline is read under the admission the exchange is made under, immediately
/// before it. A notification that expires while its recipient's authority is being asked is not
/// placed anywhere: no request leaves for the mailbox service.
#[test]
fn a_notification_that_expires_before_its_detail_is_placed_asks_the_mailbox_nothing() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 6 * 60_000);
    let gateway = WatchedGateway::over(&service);
    let time = Arc::new(std::sync::atomic::AtomicU64::new(now));
    let authority = Slow {
        asked: std::sync::atomic::AtomicU64::new(0),
        // The question the pass puts after the claim is the first; the one in the attempt is the
        // second.
        nth: 2,
        time: Arc::clone(&time),
        to: now + 7 * 60_000,
    };
    let clock = {
        let time = Arc::clone(&time);
        move || time.load(std::sync::atomic::Ordering::SeqCst)
    };

    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &authority,
            &clock,
        )
        .expect("a pass");

    assert_eq!(service.asked(), 0, "nothing was asked of the mailbox");
    assert!(gateway.held_at_the_push().is_empty());
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Expired);
}

/// KR-REQ-09.21: an expiry seen when the placement is considered is not undone by a clock that is
/// set back afterwards. The clock reads the notification's end once, when the placement is
/// considered, and an earlier time after it.
#[test]
fn a_clock_set_back_after_an_expiry_was_seen_does_not_undo_it() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 6 * 60_000);
    let gateway = WatchedGateway::over(&service);
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let authority = Armed {
        asked: std::sync::atomic::AtomicU64::new(0),
        nth: 2,
        armed: Arc::clone(&armed),
    };
    let clock = {
        let armed = Arc::clone(&armed);
        move || {
            if armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                now + 7 * 60_000
            } else {
                now
            }
        }
    };

    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &authority,
            &clock,
        )
        .expect("a pass");

    assert_eq!(service.asked(), 0);
    assert!(
        gateway.held_at_the_push().is_empty(),
        "nothing was presented"
    );
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Expired);
}

/// A recipient authority that clears a flag when it is asked for the `nth` time. With a clock that
/// reads the flag once, it keeps any reading from being taken after that question.
#[derive(Debug)]
struct Disarming {
    asked: std::sync::atomic::AtomicU64,
    nth: u64,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl RecipientAuthority for Disarming {
    fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope> {
        Granted(BTreeSet::new()).scope_for(rule)
    }

    fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope> {
        if self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.nth {
            self.armed.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        Granted(BTreeSet::new()).device_scope(destination)
    }
}

/// A recipient authority that arms a flag when it is asked for the `nth` time, which a clock
/// reads once and clears.
#[derive(Debug)]
struct Armed {
    asked: std::sync::atomic::AtomicU64,
    nth: u64,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl RecipientAuthority for Armed {
    fn scope_for(&self, rule: &DeliveryRule) -> Option<RecipientScope> {
        Granted(BTreeSet::new()).scope_for(rule)
    }

    fn device_scope(&self, destination: &DestinationRecord) -> Option<RecipientScope> {
        if self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.nth {
            self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Granted(BTreeSet::new()).device_scope(destination)
    }
}

/// KR-REQ-09.21: the room is exclusive at its edge. A notification with exactly the limit of its own
/// schedule's waits left is not asked about; the push goes at once without its detail.
#[test]
fn a_notification_with_exactly_the_room_left_is_sent_without_asking_the_mailbox() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    queue_an_oversized_notification_living(&environment, &service, now, 300_000);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(service.asked(), 0);
    assert_eq!(gateway.held_at_the_push(), [0]);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// KR-REQ-09.21: an expiry seen when the placement ends is not undone by a clock set back
/// afterwards. The clock reads the notification's end once, right after the exchange, and an
/// earlier time after it. The reading is cleared at the pass's third question of the recipient's
/// authority, which comes after the exchange, so the expiry is seen only if the step that ends the
/// placement takes the reading itself: a step that kept the caller's reading would send the push.
#[test]
fn a_clock_set_back_after_a_placement_saw_the_expiry_does_not_undo_it() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service = MailboxService::attach_acting(&environment, {
        let armed = Arc::clone(&armed);
        Box::new(move || armed.store(true, std::sync::atomic::Ordering::SeqCst))
    });
    queue_an_oversized_notification_living(&environment, &service, now, 6 * 60_000);
    let gateway = WatchedGateway::over(&service);
    let clock = {
        let armed = Arc::clone(&armed);
        move || {
            if armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                now + 7 * 60_000
            } else {
                now
            }
        }
    };
    // The questions of the pass: one after the claim, one in the attempt, and the third after the
    // exchange.
    let authority = Disarming {
        asked: std::sync::atomic::AtomicU64::new(0),
        nth: 3,
        armed: Arc::clone(&armed),
    };

    environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &authority,
            &clock,
        )
        .expect("a pass");

    assert_eq!(service.asked(), 1, "the object was placed");
    assert!(
        gateway.held_at_the_push().is_empty(),
        "and nothing was presented"
    );
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Expired);
}

/// A host that selects no mailbox service presents the push as it always did and asks nobody.
#[test]
fn a_host_that_selects_no_mailbox_service_places_nothing() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    // The service exists, and no delivery module selects it.
    let service = MailboxService::standing(Box::new(|| {}));
    queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    assert_eq!(pass_at(&environment, &gateway, now), 1);

    assert_eq!(service.asked(), 0);
    assert_eq!(gateway.held_at_the_push(), [0]);
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Accepted);
}

/// A recipient authority under which nobody may be told anything: every grant has ended.
#[derive(Debug)]
struct Nobody;

impl RecipientAuthority for Nobody {
    fn scope_for(&self, _rule: &DeliveryRule) -> Option<RecipientScope> {
        None
    }

    fn device_scope(&self, _destination: &DestinationRecord) -> Option<RecipientScope> {
        None
    }
}

/// KR-REQ-09.21: the object is placed under the authority the push is presented under. A device
/// whose grant ended after the notification was queued is left nothing in its mailbox, and the host
/// owes the mailbox nothing for a notification it will not present.
#[test]
fn a_recipient_whose_grant_ended_is_left_no_object() {
    let (environment, _) = environment_keeping_the_hosts_mailbox_key();
    let now = real_now();
    let service = MailboxService::attach(&environment);
    let object = queue_an_oversized_notification(&environment, &service, now);
    let gateway = WatchedGateway::over(&service);

    let attempted = environment
        .module
        .run_due(
            &gateway,
            &gateway,
            &held(now + 30 * 24 * 60 * 60 * 1000),
            &ExternalDouble::answering(Vec::new()),
            &Nobody,
            &at(now),
        )
        .expect("a pass");

    assert_eq!(attempted, 0, "nothing was presented");
    assert_eq!(service.asked(), 0, "and nothing was placed");
    assert!(gateway.held_at_the_push().is_empty());
    assert_eq!(the_notification_is(&environment).0, DeliveryState::Revoked);
    assert!(!the_object_is_owed(&environment, object));
}

// ---------------------------------------------------------------------------------------------
// The gateways a credential may name
// ---------------------------------------------------------------------------------------------

/// A delivery module over a journal of its own in `directory`, with no gateways attached.
fn a_module_in(directory: &std::path::Path) -> DeliveryModule {
    DeliveryModule::open_at(
        &directory.join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module")
}

/// Runs a closure when it is dropped, which includes the drop during an unwind.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// KR-REQ-16.04: every exchange under a bearer is made through the gateways the host allows, and
/// is checked when it starts. A question a registration asks and a renewal never leave the host for
/// a gateway taken out of the list, whatever looked at the credential before; a revocation is the
/// one request that does, because it is how that gateway is told to end what it issued.
#[test]
fn an_exchange_under_a_bearer_never_leaves_for_a_gateway_taken_out_of_the_list_but_a_revocation_does()
 {
    use kr_client::services::ServiceHttp;
    use kr_controller::push::credentials::CredentialRenewal;
    use kr_controller::push::gateways::{AllowedGateways, GatedTransports};
    use kr_controller::push::sender::{GatewaySenders, HostSigner, SenderRevocation};
    use kr_controller::push::transport::DeliveryTransports;

    const LISTED: &str = "https://push.listed.invalid";
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let recorder = Arc::new(RecordingHttp::answering(Vec::new()));
    let raw: Arc<dyn DeliveryTransports> =
        Arc::new(OneTransport(Arc::clone(&recorder) as Arc<dyn ServiceHttp>));
    let gateways = Arc::new(AllowedGateways::new(
        "https://reach.invalid",
        &[LISTED.to_owned()],
    ));
    let gated: Arc<dyn DeliveryTransports> = Arc::new(GatedTransports::new(
        Arc::clone(&raw),
        Arc::clone(&gateways),
    ));
    let senders = GatewaySenders::new(
        gated,
        Arc::new(HostSigner::new(
            kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key"),
        )),
        runtime.handle().clone(),
    )
    .revoking_through(raw);
    let origin = kr_protocol::service::GatewayOrigin::new(LISTED).expect("an origin");
    let id = PushSenderRecordId::new(uuid(0x31));
    let mut held = credential(NOW + 2 * DAY);
    held.gateway_origin = origin.clone();
    held.sender_record_id = id;

    // The control: while the gateway is listed the question and the renewal are asked.
    let _ = senders.begin_renewal(&origin, id);
    let _ = senders.renew(&held);
    assert_eq!(recorder.asked().len(), 2);

    let directory = tempfile::tempdir().expect("a directory");
    let module = a_module_in(directory.path());
    assert!(module.attach_gateways(Arc::clone(&gateways)));
    module.replace_gateways(&[]);
    let before = recorder.asked().len();
    assert!(matches!(
        senders.begin_renewal(&origin, id),
        Err(kr_controller::push::Confirmation::NotAsked(_))
    ));
    assert!(senders.renew(&held).is_err());
    assert_eq!(
        recorder.asked().len(),
        before,
        "nothing left for a gateway that is not listed"
    );

    // The revocation does.
    let _ = senders.revoke(&origin, id);
    let asked = recorder.asked();
    assert!(asked.len() > before);
    assert!(
        asked[before..]
            .iter()
            .all(|request| request.url == format!("{LISTED}/api/push/sender/revoke"))
    );
}

/// KR-REQ-16.10, KR-REQ-16.04: a revocation owed to a gateway that was taken out of the list is
/// never given up, however long it goes unanswered, and ends when the gateway has made it. One
/// owed to an allowed gateway is given up after thirty days and some asks, as it always was.
#[test]
fn a_revocation_owed_to_a_gateway_taken_out_of_the_list_is_never_given_up() {
    use kr_controller::push::gateways::AllowedGateways;
    use kr_controller::push::sender::RevocationAnswer::{Later, Revoked};

    const DAY: u64 = 24 * 60 * 60 * 1000;
    let directory = tempfile::tempdir().expect("a directory");
    let module = DeliveryModule::open_at(
        &directory.path().join("delivery.sqlite3"),
        kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair"),
        kr_crypto::keys::StoredEnvelopeKeyPair::generate().expect("a keypair"),
        secrets(),
    )
    .expect("a delivery module");
    assert!(module.attach_gateways(Arc::new(AllowedGateways::new("https://reach.invalid", &[]))));
    let removed = PushSenderRecordId::new(uuid(1));
    let allowed = PushSenderRecordId::new(uuid(2));
    let t0 = 1_700_000_000_000_u64;
    module
        .with(|producer| {
            let journal = producer.journal_mut();
            journal
                .owe_revocation(removed, "https://push.removed.invalid", t0)
                .expect("a debt");
            journal
                .owe_revocation(allowed, "https://reach.invalid", t0)
                .expect("a debt");
            Ok(())
        })
        .expect("the debts are written");
    let owed = || {
        module
            .with(|producer| Ok(producer.journal().owed_revocations().expect("a read")))
            .expect("a read")
    };

    // Asked at 31, 80, 200 and 400 days, never answered: only the allowed gateway's is given up.
    for (ask, at) in [31, 80, 200, 400].into_iter().enumerate() {
        let revoking = Revoking::default();
        *revoking.answers.lock().expect("not poisoned") =
            [Later("no answer".to_owned()), Later("no answer".to_owned())].into();
        let at = t0 + at * DAY;
        module
            .settle_revocations(&revoking, &|_| true, &move || at)
            .expect("a sweep");
        assert!(owed().contains(&removed), "after ask {ask}");
        assert_eq!(owed().contains(&allowed), ask < 3, "after ask {ask}");
    }

    // It ends when the gateway has made it.
    let revoking = Revoking::default();
    *revoking.answers.lock().expect("not poisoned") = [Revoked].into();
    module
        .settle_revocations(&revoking, &|_| true, &move || t0 + 401 * DAY)
        .expect("a sweep");
    assert!(owed().is_empty());
}

/// KR-REQ-16.04, KR-REQ-16.10: a gateway taken out of the list while the sweep is settling a debt
/// owed to it keeps the debt. The sweep reads the list when it settles, not before it takes the
/// journal: a debt owed to a gateway that left the list ends only when the gateway has made it.
///
/// The host moves the list with `replace_gateways`, as it does in production. That the move takes
/// the journal's lock is shown by the next case.
#[test]
fn a_gateway_taken_out_of_the_list_as_the_sweep_settles_its_debt_keeps_the_debt() {
    use kr_controller::push::gateways::AllowedGateways;
    use kr_controller::push::sender::RevocationAnswer::Later;

    const LISTED: &str = "https://push.listed.invalid";
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let t0 = 1_700_000_000_000_u64;
    // Three asks the gateway never answers, then a fourth after more than thirty days, which gives
    // a debt owed to an allowed gateway up. The fourth is stopped once the sweep has its answer,
    // and the gateway is taken out of the list there when `remove` says so.
    let still_owed_after_the_fourth_ask = |remove: bool| {
        let directory = tempfile::tempdir().expect("a directory");
        let module = a_module_in(directory.path());
        let gateways = Arc::new(AllowedGateways::new(
            "https://reach.invalid",
            &[LISTED.to_owned()],
        ));
        assert!(module.attach_gateways(Arc::clone(&gateways)));
        let debt = PushSenderRecordId::new(uuid(1));
        module
            .with(|producer| {
                producer
                    .journal_mut()
                    .owe_revocation(debt, LISTED, t0)
                    .expect("a debt");
                Ok(())
            })
            .expect("the debt is written");
        let sweep = |at: u64| {
            let revoking = Revoking::default();
            *revoking.answers.lock().expect("not poisoned") =
                [Later("no answer".to_owned())].into();
            module
                .settle_revocations(&revoking, &|_| true, &move || at)
                .expect("a sweep");
        };
        for at in [31, 80, 200] {
            sweep(t0 + at * DAY);
        }
        let (arrived, release) = module.pause_before_a_debt_is_settled();
        std::thread::scope(|scope| {
            // Owned by the closure, so a case that fails before it lets the sweep go drops it and
            // the sweep goes on by itself.
            let release = release;
            let sweeping = scope.spawn(|| {
                // Arming again drops the end the case waits on, if the sweep never used it. It
                // runs when the sweep ends, and when it panics, so a sweep that does not reach
                // the pause fails the case and does not hang it.
                let _closes_the_arrival = OnDrop(|| drop(module.pause_before_a_debt_is_settled()));
                sweep(t0 + 400 * DAY);
            });
            arrived
                .recv()
                .expect("the sweep reached the pause before it ended");
            if remove {
                module.replace_gateways(&[]);
            }
            release.send(()).expect("the sweep goes on");
            sweeping.join().expect("the sweep ends");
        });
        module
            .with(|producer| Ok(producer.journal().owed_revocations().expect("a read")))
            .expect("a read")
            .contains(&debt)
    };

    assert!(
        !still_owed_after_the_fourth_ask(false),
        "the control: a debt owed to a gateway still in the list is given up"
    );
    assert!(
        still_owed_after_the_fourth_ask(true),
        "a debt owed to a gateway taken out of the list as it is settled is kept"
    );
}

/// KR-REQ-16.04: the list moves in the journal's lock, which is where the sweep of owed revocations
/// reads it. The move is stopped once it holds the lock and before the list moves: the journal is
/// held then, and the list is still the old one. Taking the lock is what makes a removal either
/// seen by a sweep or settled after it.
#[test]
fn the_gateway_list_moves_while_the_journal_is_held() {
    use kr_controller::push::gateways::AllowedGateways;

    const LISTED: &str = "https://push.listed.invalid";
    let directory = tempfile::tempdir().expect("a directory");
    let module = a_module_in(directory.path());
    let gateways = Arc::new(AllowedGateways::new(
        "https://reach.invalid",
        &[LISTED.to_owned()],
    ));
    assert!(module.attach_gateways(Arc::clone(&gateways)));
    assert!(!module.journal_is_held(), "the control: nothing holds it");

    let (arrived, release) = module.pause_while_the_gateways_move();
    std::thread::scope(|scope| {
        // Owned by the closure, so a case that fails before it lets the move go drops it and the
        // move goes on by itself.
        let release = release;
        let moving = scope.spawn(|| {
            // Arming again drops the end the case waits on, if the move never used it. It runs
            // when the move ends, and when it panics, so a move that does not reach the pause
            // fails the case and does not hang it.
            let _closes_the_arrival = OnDrop(|| drop(module.pause_while_the_gateways_move()));
            module.replace_gateways(&[]);
        });
        arrived
            .recv()
            .expect("the move reached the pause before it ended");
        assert!(
            module.journal_is_held(),
            "the journal is held while the list moves"
        );
        assert!(gateways.allows(LISTED), "the list has not moved yet");
        release.send(()).expect("the move goes on");
        moving.join().expect("the move ends");
    });
    assert!(!gateways.allows(LISTED), "the list moved");
    assert!(!module.journal_is_held(), "and the journal is free again");
}

/// KR-REQ-16.04: the list moves in the set attached to the delivery service, which is the one the
/// sweep of owed revocations reads, and a move before any set is attached is refused: it would
/// otherwise do nothing and leave the sweep reading a list nobody moved.
#[test]
fn a_move_of_the_gateway_list_moves_the_attached_set_and_is_refused_with_none() {
    use kr_controller::push::gateways::AllowedGateways;

    const LISTED: &str = "https://push.listed.invalid";
    let directory = tempfile::tempdir().expect("a directory");
    let module = a_module_in(directory.path());

    // Nothing attached yet: the move is refused, and not taken for done.
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        module.replace_gateways(&[]);
    }));
    assert!(refused.is_err(), "a move with no set attached did nothing");

    // Attached: that set moves.
    let attached = Arc::new(AllowedGateways::new(
        "https://reach.invalid",
        &[LISTED.to_owned()],
    ));
    assert!(module.attach_gateways(Arc::clone(&attached)));
    assert!(attached.allows(LISTED), "the control: it is listed");
    module.replace_gateways(&[]);
    assert!(!attached.allows(LISTED), "the attached set moved");
}
