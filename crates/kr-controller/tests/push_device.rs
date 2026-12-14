//! The host, the gateway's recording stand-in for Firebase, and what they saw, for a phone's
//! notifications on a simulator or an emulator.
//!
//! This is not a test of the product by itself: it is the machine side of a device run, and a
//! script starts it (`scripts/e2e-push-device.sh`), so it is ignored in an ordinary run. It starts
//! the real daemon on the loopback interface, a standing worker with a session, and a recording
//! stand-in for the provider that a development gateway (a local Worker, started by the script)
//! sends its messages to. The daemon takes a credential from that gateway and delivers through it,
//! and refuses every origin that is not loopback, so a part of the product that named the managed
//! service's own origin would fail the run and could not reach it.
//!
//! What the run shows is the product's own path from a phone to its host and back: the phone is
//! paired, turns notifications on, answers the challenge the gateway sends it, and is a destination
//! the host delivers to; a question the worker asks is delivered through the gateway to the phone.
//! In the stand-in case no part of the provider is real, and no sender credential exists: what a
//! real delivery would add is named in `docs/delivery/README.md`.
//!
//! A second case, `a_phone_registers_through_the_real_provider`, is for a gateway whose sender
//! account is a real one. It starts no stand-in and no worker, and reads only `KR_HARNESS_DIR`,
//! `KR_HARNESS_PEER`, `KR_HARNESS_SECONDS` and `KR_PUSH_GATEWAY`. It pairs the phone, waits for the
//! host to hold it as a destination, writes what the host holds, waits for the script to say that
//! the phone has tried a registration with a token the provider does not know, and writes what the
//! host holds again. A person runs it, and no step of this repository does.
//!
//! The script and this suite talk through files in `KR_HARNESS_DIR`, on the internal disk:
//!
//! | File | Written by | Holds |
//! | --- | --- | --- |
//! | `ready.json` | this suite | the provider stand-in's origin; in the real-provider case, the gateway's |
//! | `go` | the script | nothing; the phone is installed and the invitation may be issued |
//! | `invitation.txt` | this suite | the direct invitation, with the host reachable at `KR_HARNESS_PEER` |
//! | `inject-<n>.json` | this suite | one message to put on the phone: its kind and the provider's body |
//! | `injected-<n>` | the script | nothing; the phone has had the message and had time to act on it |
//! | `shown-<n>` | the script | nothing; a delivery is on the phone's screen |
//! | `registered.json` | this suite | the real-provider case's report so far, when the destination appears or the wait for it ends |
//! | `negative-done` | the script | nothing; the phone has tried the token the provider does not know, and stopped |
//! | `finish` | the script | nothing; the phone is done |
//! | `report.json` | this suite | what the host and the stand-in saw; in the real-provider case, what the host saw |
//!
//! `KR_HARNESS_PEER` is the name the phone reaches this machine by: `127.0.0.1` for a simulator,
//! and `10.0.2.2` for an emulator. `KR_PUSH_GATEWAY` is the gateway's origin, `KR_PUSH_FCM_PORT` the
//! port the stand-in listens on, and `KR_PUSH_TOKEN` the registration token the phone presents.
//! `KR_HARNESS_SECONDS` bounds the whole run. It is for the machines a simulator or an emulator runs
//! on, which are Unix.
//!
//! `KR_PUSH_ANDROID_STATES=1`, which only the Android script sets, adds two phases after the one in
//! which the host answers first: a question asked while the emulator is in deep Doze, a question
//! that runs out of time between the person's choice and the person's answer, and a question whose
//! notification the person taps only after it has run out of time. The script
//! does what each asks of the phone through the steps `doze-on`, `doze-read`, `doze-off`,
//! `doze-tap`, `expire`, `expire-observe` and `expire-tap`.

#![cfg(unix)]

mod net_support;
mod push_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_client::services::ServiceHttp;
use kr_controller::config::Outbound;
use kr_controller::push::transport::{DeliveryTransports, ManagedTransports};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::invitation::InviteGrantKind;
use kr_protocol::pairing::{NetworkHint, QrPayload};
use kr_protocol::rights::ActionRight;
use kr_protocol::service::GatewayOrigin;
use net_support::pairing::{self as calls, Signer};
use net_support::worker::Worker;
use net_support::{Host, proposal};
use push_support::Fcm;
use serde_json::{Value, json};

/// How long the phone is given to ask for its invitation after the script says it is installed.
const INVITATION_WAIT: Duration = Duration::from_secs(60);

/// How long the phone and the gateway are given to make the phone a destination.
const REGISTRATION_WAIT: Duration = Duration::from_secs(150);

/// How long the script is given to put a message on the phone and see what it did.
const INJECTION_WAIT: Duration = Duration::from_secs(120);

/// How long the script is given to tap a notification, open the question it leads to and answer it
/// on the phone's screen, which reads the screen again whenever it has not drawn what it waits for.
const SCREEN_STEP_WAIT: Duration = Duration::from_secs(240);

/// How long a delivery is given to reach the stand-in.
const DELIVERY_WAIT: Duration = Duration::from_secs(90);

/// How long a delivery that has to be renewed first is given to reach the stand-in.
const RENEWAL_WAIT: Duration = Duration::from_secs(150);

/// How long the question of the expiry phase lives. The person's choice is made inside it, and the
/// phase then waits for what is left of it.
const EXPIRING_QUESTION: Duration = Duration::from_secs(120);

/// How long the question of the second expiry case lives: it is not touched before it ends.
const UNTOUCHED_QUESTION: Duration = Duration::from_secs(60);

/// How long after a question's deadline the phone is given before its screen is read: more than the
/// page's own re-read of the list, so that the page has drawn the question as ended.
const EXPIRY_MARGIN: Duration = Duration::from_secs(5);

/// A marker in the text of a question, which must never appear in what leaves the host.
const MARKER: &str = "kr-marker-4f1c9a";

/// The directory the script and this suite share, and what bounds the run.
struct Run {
    directory: PathBuf,
    end: Instant,
}

/// The value of an environment variable the script sets, and a stop that names it when it is not.
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

impl Run {
    /// The run the script describes: its directory, and how long the whole run may last.
    fn from_environment() -> Self {
        Self {
            directory: PathBuf::from(env("KR_HARNESS_DIR")),
            end: Instant::now()
                + Duration::from_secs(
                    std::env::var("KR_HARNESS_SECONDS")
                        .ok()
                        .and_then(|seconds| seconds.parse().ok())
                        .unwrap_or(1500),
                ),
        }
    }

    fn left(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// Waits until `name` exists in the directory, or `within` passes (or the run ends).
    async fn appears(&self, name: &str, within: Duration) -> bool {
        let end = Instant::now() + within.min(self.left());
        while !self.file(name).exists() {
            if Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        true
    }

    /// Writes `text` into the directory where only this user can read it. The whole text is written
    /// to `<name>.tmp` and moved to `name`, so a script that waits for the name and then reads it
    /// finds all of the text.
    fn write(&self, name: &str, text: &str) {
        self.write_holding(name, text, || {});
    }

    /// [`Run::write`], which calls `between` once the whole text is in `<name>.tmp` and `name`
    /// does not exist yet.
    fn write_holding(&self, name: &str, text: &str, between: impl FnOnce()) {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        let temporary = self.file(&format!("{name}.tmp"));
        let mut open = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .expect("a file in the harness directory");
        open.write_all(text.as_bytes())
            .expect("the file is written");
        open.sync_all().expect("the file is on disk");
        drop(open);
        between();
        std::fs::rename(&temporary, self.file(name)).expect("the file is moved to its name");
    }

    /// Asks the script for a step on the phone, without waiting for it.
    fn ask_step(&self, name: &str) {
        self.write(&format!("step-{name}.json"), "{}");
    }

    /// Waits until the script says a step is done, and returns what it wrote about it.
    async fn step_done(&self, name: &str, within: Duration) -> Option<String> {
        if !self.appears(&format!("done-{name}"), within).await {
            return None;
        }
        std::fs::read_to_string(self.file(&format!("done-{name}")))
            .ok()
            .map(|text| text.trim().to_owned())
    }

    /// Hands one message to the script, to be put on the phone, and waits until it says the phone
    /// has had it. False when it never does.
    async fn inject(&self, n: usize, kind: &str, note: &str, message: &Value) -> bool {
        self.write(
            &format!("inject-{n}.json"),
            &json!({ "n": n, "kind": kind, "note": note, "message": message }).to_string(),
        );
        self.appears(&format!("injected-{n}"), INJECTION_WAIT).await
    }
}

/// The transport the daemon delivers through in a run: the managed one, to loopback origins only.
///
/// A part of the product that still named the managed service's own origin would be refused here
/// and fail the run; nothing in a run reaches the internet.
#[derive(Debug)]
struct LoopbackOnly(ManagedTransports);

impl DeliveryTransports for LoopbackOnly {
    fn to(&self, origin: &GatewayOrigin) -> Result<Arc<dyn ServiceHttp>, String> {
        if !origin.as_str().starts_with("http://127.0.0.1:") {
            return Err(format!(
                "a device run reaches no origin but its own: {origin}"
            ));
        }
        self.0.to(origin)
    }

    fn outbound(&self) -> Outbound {
        self.0.outbound()
    }
}

/// The invitation's text with the host reachable at `peer`.
fn invitation_for(invited: &kr_protocol::invitation::PairInviteResult, peer: &str) -> String {
    let mut payload = calls::direct_payload(invited);
    let port = payload
        .network_config
        .direct_addresses
        .first()
        .and_then(|hint| hint.as_str().rsplit_once(':'))
        .map(|(_, port)| port.to_owned())
        .expect("the host names an address to dial");
    payload.network_config.direct_addresses =
        vec![NetworkHint::new(format!("{peer}:{port}")).expect("an address that is a hint")];
    QrPayload::Direct(Box::new(payload))
        .to_text()
        .expect("a payload that is text")
        .to_string()
}

/// The data of a message the provider stand-in recorded, as the phone's receiver is given it.
fn data_of(message: &Value) -> serde_json::Map<String, Value> {
    message["message"]["data"]
        .as_object()
        .cloned()
        .unwrap_or_default()
}

/// A copy of a challenge message with one data field replaced, or removed when `value` is null.
fn with_data(message: &Value, key: &str, value: Value) -> Value {
    let mut changed = message.clone();
    let data = changed["message"]["data"]
        .as_object_mut()
        .expect("a challenge has data");
    if value.is_null() {
        data.remove(key);
    } else {
        data.insert(key.to_owned(), value);
    }
    changed
}

fn uuid_text(byte: u8) -> String {
    kr_protocol::scalars::Uuid::from_bytes([byte; 16]).to_string()
}

/// Waits until `holds` says it does, or `within` passes.
async fn until(within: Duration, mut holds: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + within;
    while !holds() {
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

/// Whether a message the stand-in recorded is a delivery to `token`, and not a challenge.
fn is_delivery(sent: &push_support::Sent, token: &str) -> bool {
    sent.token == token && sent.body["message"]["data"]["notification_id"].is_string()
}

/// Waits for the delivery to `token` that the stand-in records after its first `before` messages,
/// and returns its body.
async fn delivery_after(fcm: &Fcm, token: &str, before: usize, within: Duration) -> Option<Value> {
    let arrived = until(within, || {
        fcm.sent()
            .iter()
            .skip(before)
            .any(|sent| is_delivery(sent, token))
    })
    .await;
    if !arrived {
        return None;
    }
    fcm.sent()
        .into_iter()
        .skip(before)
        .find(|sent| is_delivery(sent, token))
        .map(|sent| sent.body)
}

/// Whether a message the stand-in recorded is a challenge to `token`.
fn is_challenge(sent: &push_support::Sent, token: &str) -> bool {
    sent.token == token && sent.body["message"]["data"]["kr_challenge"].is_string()
}

/// The destination the daemon holds under `id`.
fn destination_of(
    host: &Host,
    id: &kr_delivery::destination::DestinationId,
) -> Option<kr_delivery::destination::DestinationRecord> {
    host.controller()
        .delivery()
        .with(|producer| Ok(producer.journal().destination(id).expect("a read")))
        .expect("the daemon's journal")
}

/// How many destinations the daemon's journal holds.
fn destination_count(host: &Host) -> usize {
    host.controller()
        .delivery()
        .with(|producer| Ok(producer.journal().destinations().expect("a read").len()))
        .expect("the daemon's journal")
}

/// The authorisation a push destination delivers under, when the destination is a push one.
fn sender_record_of(record: &kr_delivery::destination::DestinationRecord) -> Option<String> {
    match &record.destination {
        kr_delivery::destination::Destination::Push(push) => {
            Some(push.sender_record_id.to_string())
        }
        _ => None,
    }
}

/// The identifier a sealed preview names its recipient by: a hash of the preview key, which
/// reveals nothing of it.
fn preview_key_id_of(push: &kr_delivery::destination::PushDestination) -> String {
    kr_crypto::keys::key_id(
        kr_protocol::pairing::KeyPurpose::NotificationPreview,
        push.preview_keys.current.as_bytes(),
    )
    .as_bytes()
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect()
}

/// Writes the report's fields for the phone's destination, all from the one record that ended the
/// wait for it and the time the wait first saw it. With no such record the report holds no
/// destination: a record that appears after the wait ended is not in it.
fn destination_fields(
    report: &mut serde_json::Map<String, Value>,
    seen: Option<(&kr_delivery::destination::DestinationRecord, u64)>,
) {
    report.insert("destination_present".to_owned(), json!(seen.is_some()));
    report.insert(
        "destination_first_seen_ms".to_owned(),
        json!(seen.map(|(_, first_seen_ms)| first_seen_ms)),
    );
    if let Some((record, _)) = seen {
        report.insert(
            "destination_configured_at_ms".to_owned(),
            json!(record.configured_at_ms.get()),
        );
        report.insert("destination_enabled".to_owned(), json!(record.enabled));
        report.insert(
            "sender_record_id".to_owned(),
            json!(sender_record_of(record)),
        );
        if let kr_delivery::destination::Destination::Push(push) = &record.destination {
            report.insert("preview_key_id".to_owned(), json!(preview_key_id_of(push)));
        }
    }
}

/// Writes whether the phone's negative step ran, and when it did, the fields that the second read
/// after it adds to the report. `after` is the count of destinations and the authorisation of the
/// phone's destination, or none when the step did not end.
fn negative_step_fields(
    report: &mut serde_json::Map<String, Value>,
    after: Option<(usize, Option<String>)>,
) {
    report.insert("negative_done".to_owned(), json!(after.is_some()));
    if let Some((destinations, sender_record_id)) = after {
        report.insert(
            "destinations_after_negative".to_owned(),
            json!(destinations),
        );
        report.insert(
            "sender_record_id_after_negative".to_owned(),
            json!(sender_record_id),
        );
    }
}

/// Issues the phone's direct invitation, writes it where the script reads it, waits until the phone
/// has redeemed it, and approves the device that did as the host's owner. Returns that device.
async fn pair_a_phone(
    run: &Run,
    host: &Host,
    owner: &DeviceKeys,
    peer: &str,
) -> kr_protocol::ids::DeviceId {
    // The invitation lives for minutes, so it is issued only now, with the phone installed.
    let mut client = host.client().await;
    let signer = Signer::OwnerDevice(owner);
    let invited = calls::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposal(&[
            ActionRight::SessionView,
            ActionRight::QuestionRespond,
            ActionRight::AgentApprovalRespond,
        ]),
        &signer,
    )
    .await
    .expect("a direct invitation");
    run.write("invitation.txt", &invitation_for(&invited, peer));

    // The phone redeems it, and the host's owner approves the device that did.
    let approval = async {
        loop {
            let status = calls::owner_status(&mut client, invited.invitation_id)
                .await
                .expect("the invitation's status");
            if status.owner.0.and_then(|view| view.approval.0).is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(run.left(), approval)
        .await
        .expect("the phone redeemed the invitation");
    let confirmed = calls::confirm_candidate(
        host.environment_id,
        &mut client,
        invited.invitation_id,
        &signer,
    )
    .await
    .expect("the owner approves the phone");
    confirmed.device_id
}

/// Every delivery the daemon's journal holds.
fn deliveries_of(host: &Host) -> Vec<kr_delivery::journal::DeliveryRecord> {
    host.controller()
        .delivery()
        .with(|producer| Ok(producer.journal().deliveries().expect("a read")))
        .expect("the daemon's journal")
}

/// What the daemon has done with the questions the worker asked: how many the attention store
/// holds as pending input, how many of its announcements wait to be taken, and whether the
/// delivery journal holds an event no producer has finished with.
fn settling(host: &Host) -> (usize, Option<usize>, bool) {
    let (raised, awaiting) = host
        .controller()
        .attention()
        .take_for_delivery(|store, _| {
            let raised = store
                .engine()
                .map(|engine| {
                    engine
                        .items()
                        .filter(|item| {
                            item.rule == kr_protocol::attention::AttentionRule::PendingInput
                        })
                        .count()
                })
                .unwrap_or(0);
            (raised, store.awaiting_delivery().ok())
        })
        .unwrap_or((0, None));
    let journal_has_pending = host
        .controller()
        .delivery()
        .with(|producer| {
            Ok(producer
                .journal()
                .pending_events(0, 1)
                .map_or(true, |pending| !pending.is_empty()))
        })
        .unwrap_or(true);
    (raised, awaiting, journal_has_pending)
}

/// Waits until every question in `asked` has been raised in the attention store (the ones the
/// worker's ledger holds as answered no longer pend there) and the daemon has taken every one of
/// them into its journal and produced from them. What it saw last is written to the run's output
/// when it gives up.
async fn settled(
    host: &Host,
    worker: &Worker,
    asked: &[kr_protocol::question::Question],
    within: Duration,
) -> bool {
    let answered = || {
        asked
            .iter()
            .filter(|question| {
                worker.held(question).state != kr_protocol::question::QuestionState::Pending
            })
            .count()
    };
    let reached = until(within, || {
        let (raised, awaiting, journal_has_pending) = settling(host);
        raised + answered() >= asked.len() && awaiting == Some(0) && !journal_has_pending
    })
    .await;
    if !reached {
        let (raised, awaiting, journal_has_pending) = settling(host);
        eprintln!(
            "settled gave up: {} asked, {} no longer pending, {raised} pending in the store, \
             {awaiting:?} announcements awaiting delivery, journal has pending events: \
             {journal_has_pending}",
            asked.len(),
            answered(),
        );
    }
    reached
}

/// Every file under `directory` that holds `needle`.
fn files_holding(directory: &Path, needle: &[u8]) -> usize {
    fn walk(directory: &Path, needle: &[u8], found: &mut usize) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, needle, found);
            } else if std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
            {
                *found += 1;
            }
        }
    }
    let mut found = 0;
    walk(directory, needle, &mut found);
    found
}

/// Whether the daemon's secret store holds this bearer, spelled as a wire or a file spells it.
fn secret_store_holds(host: &Host, secret: &[u8]) -> bool {
    use base64::Engine as _;
    let secrets = host.tree().environment().secrets_dir();
    let spelled = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(secret)
        .into_bytes();
    files_holding(&secrets, &spelled) + files_holding(&secrets, secret) > 0
}

/// Runs the host and the provider stand-in for one phone, from its invitation to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "started by scripts/e2e-push-device.sh beside a simulator or an emulator"]
async fn a_phone_registers_with_a_gateway_and_is_delivered_to_through_it() {
    let run = Run::from_environment();
    let peer = std::env::var("KR_HARNESS_PEER").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let gateway = env("KR_PUSH_GATEWAY");
    let token = env("KR_PUSH_TOKEN");
    let fcm_port: u16 = env("KR_PUSH_FCM_PORT").parse().expect("a port");
    let mut report = serde_json::Map::new();

    let fcm = Fcm::start(fcm_port).await;
    run.write("ready.json", &json!({ "fcm": fcm.origin() }).to_string());

    // The daemon takes a credential only from the gateway this run stood its service at, and
    // delivers only to loopback.
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut stopped = host.shut_down().await;
    stopped.account_service_stays_at(&gateway);
    let worker = Worker::start(stopped.tree(), 1).await;
    // The daemon joins the network with its own key store, as a shipped one does, so that the host
    // key the phone records when it pairs is the one the daemon signs the gateway's requests with.
    let host = stopped
        .start_with_timer(Arc::new(kr_controller::quiet::RealTimer))
        .await;
    assert!(
        host.controller()
            .attach_delivery_transport(Arc::new(LoopbackOnly(ManagedTransports::new(
                Outbound::Direct
            )))),
        "the daemon takes the run's transport"
    );

    assert!(
        run.appears("go", INVITATION_WAIT).await,
        "the script never said the phone was ready"
    );

    let device_id = pair_a_phone(&run, &host, &owner, &peer).await;
    report.insert("device_id".to_owned(), json!(device_id.to_string()));

    // ---- Registration (16.06, 16.08, 16.11) -------------------------------------------------
    // The phone turned notifications on and proposed its token; the gateway sent the challenge to
    // the stand-in. The phone is first given five messages that are not the challenge of the
    // registration it waits for, which it must not answer, and then the challenge.
    assert!(
        until(REGISTRATION_WAIT.min(run.left()), || fcm.sent().iter().any(
            |sent| sent.token == token && sent.body["message"]["data"]["kr_challenge"].is_string()
        ))
        .await,
        "the gateway never sent the phone its challenge"
    );
    let challenge = fcm
        .sent()
        .into_iter()
        .find(|sent| {
            sent.token == token && sent.body["message"]["data"]["kr_challenge"].is_string()
        })
        .expect("the challenge")
        .body;
    report.insert(
        "challenge_fields".to_owned(),
        json!(data_of(&challenge).keys().collect::<Vec<_>>()),
    );
    let bad = [
        (
            "another registration",
            with_data(&challenge, "kr_registration_id", json!(uuid_text(0x77))),
        ),
        (
            "another token",
            with_data(
                &challenge,
                "kr_token_digest",
                json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ),
        ),
        (
            "another gateway",
            with_data(&challenge, "kr_gateway_origin", json!("http://127.0.0.1:9")),
        ),
        (
            "an expired challenge",
            with_data(&challenge, "kr_expires_at_ms", json!("1000")),
        ),
        (
            "a challenge with no registration",
            with_data(&challenge, "kr_registration_id", Value::Null),
        ),
    ];
    let mut n = 0;
    for (note, message) in &bad {
        n += 1;
        assert!(
            run.inject(n, "challenge", note, message).await,
            "the script did not report {note}"
        );
    }
    // Nothing the phone was given so far is an answer to the gateway: the host has no destination.
    assert!(
        fcm.sent().iter().all(|sent| sent.token == token),
        "only this run's phone was written to"
    );
    let early = host
        .controller()
        .delivery()
        .with(|producer| Ok(producer.journal().destinations().expect("the destinations")))
        .expect("the daemon's journal");
    report.insert(
        "destinations_before_the_challenge".to_owned(),
        json!(early.len()),
    );
    n += 1;
    assert!(
        run.inject(n, "challenge", "the challenge", &challenge)
            .await,
        "the script did not report the challenge"
    );
    n += 1;
    assert!(
        run.inject(n, "challenge", "the challenge again", &challenge)
            .await,
        "the script did not report the replayed challenge"
    );

    // The phone answered, was authorised for this host, and handed the host its credential.
    let id =
        kr_delivery::destination::DestinationId::new(device_id.to_string()).expect("an identifier");
    let registered = until(REGISTRATION_WAIT.min(run.left()), || {
        host.controller()
            .delivery()
            .with(|producer| Ok(producer.journal().destination(&id).expect("a read")))
            .expect("the daemon's journal")
            .is_some()
    })
    .await;
    report.insert("destination_present".to_owned(), json!(registered));
    let mut held_destination = None;
    if registered {
        let record = host
            .controller()
            .delivery()
            .with(|producer| Ok(producer.journal().destination(&id).expect("a read")))
            .expect("the daemon's journal")
            .expect("the destination");
        if let kr_delivery::destination::Destination::Push(push) = &record.destination {
            report.insert(
                "sender_record_id".to_owned(),
                json!(push.sender_record_id.to_string()),
            );
            report.insert(
                "preview_key_revision".to_owned(),
                json!(push.preview_keys.revision),
            );
            report.insert("preview_key_id".to_owned(), json!(preview_key_id_of(push)));
            report.insert("previews_enabled".to_owned(), json!(push.previews_enabled));
        }
        report.insert("destination_enabled".to_owned(), json!(record.enabled));
        held_destination = Some(record);
    }
    // Every question the worker asked, so that what the daemon has to settle is counted from the
    // worker's own ledger and not from what this run remembers answering.
    let mut asked_questions: Vec<kr_protocol::question::Question> = Vec::new();

    // ---- A delivery (16.12, 16.13) ----------------------------------------------------------
    // A question the worker asks becomes a notification for the phone. Its text carries a marker
    // that must reach neither the provider's message nor the phone's screen.
    let before = fcm.sent().len();
    let asked = Instant::now();
    let question = worker.ask_with_context(&format!("run-{MARKER}"), &format!("context {MARKER}"));
    asked_questions.push(question.clone());
    report.insert(
        "question_id".to_owned(),
        json!(question.question_id.to_string()),
    );
    let delivered = until(DELIVERY_WAIT.min(run.left()), || {
        fcm.sent().iter().skip(before).any(|sent| {
            sent.token == token && sent.body["message"]["data"]["notification_id"].is_string()
        })
    })
    .await;
    report.insert("delivery_reached_the_provider".to_owned(), json!(delivered));
    if delivered {
        let sent = fcm
            .sent()
            .into_iter()
            .skip(before)
            .find(|sent| {
                sent.token == token && sent.body["message"]["data"]["notification_id"].is_string()
            })
            .expect("the delivery");
        let events = host
            .controller()
            .delivery()
            .with(|producer| Ok(producer.journal().events().expect("the events")))
            .expect("the daemon's journal");
        report.insert("provider_message_bytes".to_owned(), json!(sent.bytes));
        report.insert(
            "provider_message_carries_the_marker".to_owned(),
            json!(sent.body.to_string().contains(MARKER)),
        );
        // The shape the gateway gave the message for the platform it is for (16.02, 16.12).
        let message = &sent.body["message"];
        report.insert(
            "provider_message_shape".to_owned(),
            json!({
                "android_data_only": message["android"].is_object()
                    && message["notification"].is_null()
                    && message["android"]["notification"].is_null()
                    && message["data"]["alert"].is_string(),
                "android_priority": message["android"]["priority"],
                "apns_alert": message["apns"]["payload"]["aps"]["alert"].is_string()
                    || message["apns"]["payload"]["aps"]["alert"].is_object(),
                "apns_mutable_content": message["apns"]["payload"]["aps"]["mutable-content"],
                "apns_expiration": message["apns"]["headers"]["apns-expiration"].is_string(),
                "apns_collapse_id": message["apns"]["headers"]["apns-collapse-id"].is_string(),
            }),
        );
        report.insert(
            "provider_message_authorised".to_owned(),
            json!(sent.authorised),
        );
        report.insert(
            "event_recorded_before_the_provider_received_it".to_owned(),
            json!(
                events
                    .iter()
                    .map(|event| event.recorded_at_ms.get())
                    .max()
                    .is_some_and(|recorded| recorded <= sent.received_at_ms)
            ),
        );
        report.insert(
            "seconds_from_the_question_to_the_provider".to_owned(),
            json!(asked.elapsed().as_secs_f64()),
        );
        n += 1;
        report.insert(
            "delivery_put_on_the_phone".to_owned(),
            json!(run.inject(n, "delivery", "a question", &sent.body).await),
        );
        report.insert(
            "delivery_shown".to_owned(),
            json!(run.appears(&format!("shown-{n}"), INJECTION_WAIT).await),
        );
    }

    // The phases that follow need a destination, and say nothing without one.
    let Some(destination) = held_destination else {
        report.insert("later_phases_ran".to_owned(), json!(false));
        run.write("report.json", &Value::Object(report).to_string());
        run.appears("finish", run.left()).await;
        net_support::worker::stop_with_workers(host, [worker]).await;
        return;
    };
    report.insert("later_phases_ran".to_owned(), json!(true));
    let kr_delivery::destination::Destination::Push(push) = &destination.destination else {
        panic!("a phone's destination is a push destination");
    };
    let sender_id = push.sender_record_id;
    let credentials = Arc::clone(host.controller().delivery_runtime().credentials());
    let first_bearer = credentials
        .held(sender_id)
        .map(|held| held.secret.expose().to_vec())
        .expect("the daemon holds the credential the phone registered");

    // ---- The action leg (09.21) -------------------------------------------------------------
    // The question the delivery above was about is answered from the notification: the phone's
    // notification is tapped, the application opens on the Attention screen, the person answers
    // there, and the worker's ledger records the answer as the paired device's.
    run.ask_step("tap");
    let tap_report = run.step_done("tap", SCREEN_STEP_WAIT).await;
    report.insert("tap_step".to_owned(), json!(tap_report));
    let answered_by_the_phone = until(DELIVERY_WAIT.min(run.left()), || {
        worker.held(&question).state == kr_protocol::question::QuestionState::Answered
    })
    .await;
    let record = worker.held(&question).answer.0;
    report.insert(
        "question_answered_from_the_notification".to_owned(),
        json!(answered_by_the_phone),
    );
    report.insert(
        "answer_is_yes".to_owned(),
        json!(record.as_ref().is_some_and(|record| {
            record.answer == kr_protocol::question::QuestionAnswer::Decision { decided: true }
        })),
    );
    report.insert(
        "answer_is_the_paired_devices".to_owned(),
        json!(
            record
                .as_ref()
                .is_some_and(|record| record.device_id.0 == Some(device_id))
        ),
    );

    // A second question is answered at the host while its notification is still on the phone and
    // the person has chosen an answer to it and not yet sent it. The phone no longer offers it to
    // send, and the worker keeps the host's answer.
    let before = fcm.sent().len();
    let second = worker.ask_with_context("late-1", "the host answers this one first");
    asked_questions.push(second.clone());
    let second_delivered = until(DELIVERY_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .skip(before)
            .any(|sent| is_delivery(sent, &token))
    })
    .await;
    report.insert("second_delivered".to_owned(), json!(second_delivered));
    if second_delivered {
        let message = fcm
            .sent()
            .into_iter()
            .skip(before)
            .find(|sent| is_delivery(sent, &token))
            .expect("the second delivery")
            .body;
        n += 1;
        report.insert(
            "second_shown".to_owned(),
            json!(
                run.inject(n, "delivery", "a second question", &message)
                    .await
                    && run.appears(&format!("shown-{n}"), INJECTION_WAIT).await
            ),
        );
        // The form is open on the phone, with the answer chosen and not sent.
        run.ask_step("late");
        let opened = run.step_done("late", SCREEN_STEP_WAIT).await;
        report.insert("late_step".to_owned(), json!(opened));
        let resolved_at_the_host = worker.service.questions().answer(
            &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
            None,
            &kr_protocol::question::QuestionAnswerParams {
                session_id: worker.session_id,
                question_id: second.question_id,
                expected_revision: second.revision,
                answer: kr_protocol::question::QuestionAnswer::Decision { decided: false },
            },
            kr_worker::questions::Now {
                utc_ms: kr_ipc::now_ms(),
                boot_ms: kr_ipc::clock::boot_elapsed_ms(),
            },
        );
        report.insert(
            "second_resolved_at_the_host".to_owned(),
            json!(resolved_at_the_host.is_ok()),
        );
        run.ask_step("late-observe");
        let observed = run.step_done("late-observe", SCREEN_STEP_WAIT).await;
        report.insert("late_observe_step".to_owned(), json!(observed));
        let held = worker.held(&second);
        report.insert(
            "host_answer_kept".to_owned(),
            json!(
                held.state == kr_protocol::question::QuestionState::Answered
                    && held.answer.0.as_ref().is_some_and(|record| {
                        record.device_id.0.is_none()
                            && record.answer
                                == kr_protocol::question::QuestionAnswer::Decision {
                                    decided: false,
                                }
                    })
            ),
        );
    }

    // ---- The phone in Doze, and an action past its expiry (KR-ACC-013) -----------------------
    // The Android script alone asks for these. The first question is asked while the phone is in deep
    // Doze: the gateway's request is read as the stand-in recorded it, the delivery is put on the
    // phone, and the notification it posted is answered once the phone is out of Doze. The second
    // question is chosen on the phone, runs out of time before it is sent, and the phone is read
    // after the deadline. The third is not touched until it has run out of time, and is then tapped.
    if std::env::var("KR_PUSH_ANDROID_STATES").is_ok_and(|value| value == "1") {
        let quiet = settled(
            &host,
            &worker,
            &asked_questions,
            DELIVERY_WAIT.min(run.left()),
        )
        .await;
        report.insert("states_started_quiet".to_owned(), json!(quiet));

        run.ask_step("doze-on");
        let entered = run.step_done("doze-on", SCREEN_STEP_WAIT).await;
        report.insert("doze_on_step".to_owned(), json!(entered));
        let before = fcm.sent().len();
        let dozing = worker.ask_with_context(
            &format!("doze-{MARKER}"),
            &format!("asked while the phone is in deep Doze {MARKER}"),
        );
        asked_questions.push(dozing.clone());
        let body = delivery_after(&fcm, &token, before, DELIVERY_WAIT.min(run.left())).await;
        report.insert("doze_delivered".to_owned(), json!(body.is_some()));
        if let Some(body) = body {
            let android = &body["message"]["android"];
            report.insert(
                "doze_request".to_owned(),
                json!({
                    "priority": android["priority"],
                    "ttl": android["ttl"],
                    "collapse_key": android["collapse_key"].is_string(),
                    "carries_the_marker": body.to_string().contains(MARKER),
                    "data_only": body["message"]["notification"].is_null()
                        && android["notification"].is_null()
                        && body["message"]["data"]["alert"].is_string(),
                }),
            );
            n += 1;
            report.insert("doze_message_number".to_owned(), json!(n));
            report.insert(
                "doze_put_on_the_phone".to_owned(),
                json!(
                    run.inject(n, "delivery", "a question asked in Doze", &body)
                        .await
                ),
            );
            report.insert(
                "doze_shown".to_owned(),
                json!(run.appears(&format!("shown-{n}"), INJECTION_WAIT).await),
            );
            run.ask_step("doze-read");
            let read = run.step_done("doze-read", SCREEN_STEP_WAIT).await;
            report.insert("doze_read_step".to_owned(), json!(read));
            run.ask_step("doze-off");
            let left = run.step_done("doze-off", SCREEN_STEP_WAIT).await;
            report.insert("doze_off_step".to_owned(), json!(left));
            run.ask_step("doze-tap");
            let tapped = run.step_done("doze-tap", SCREEN_STEP_WAIT).await;
            report.insert("doze_tap_step".to_owned(), json!(tapped));
            let answered = until(DELIVERY_WAIT.min(run.left()), || {
                worker.held(&dozing).state == kr_protocol::question::QuestionState::Answered
            })
            .await;
            let record = worker.held(&dozing).answer.0;
            report.insert("doze_answered".to_owned(), json!(answered));
            report.insert(
                "doze_answer_is_yes_and_the_paired_devices".to_owned(),
                json!(record.as_ref().is_some_and(|record| {
                    record.answer
                        == kr_protocol::question::QuestionAnswer::Decision { decided: true }
                        && record.device_id.0 == Some(device_id)
                })),
            );
        } else {
            // The phone is left as it was found.
            run.ask_step("doze-off");
            run.step_done("doze-off", SCREEN_STEP_WAIT).await;
        }

        let quiet = settled(
            &host,
            &worker,
            &asked_questions,
            DELIVERY_WAIT.min(run.left()),
        )
        .await;
        report.insert("expiry_started_quiet".to_owned(), json!(quiet));
        let before = fcm.sent().len();
        let expiring = worker.ask_expiring(
            "expiring-1",
            "this one runs out before it is answered",
            EXPIRING_QUESTION,
        );
        asked_questions.push(expiring.clone());
        report.insert(
            "expiring_lives_ms".to_owned(),
            json!(expiring.expires_at_ms.get() - expiring.created_at_ms.get()),
        );
        let body = delivery_after(&fcm, &token, before, DELIVERY_WAIT.min(run.left())).await;
        report.insert("expiring_delivered".to_owned(), json!(body.is_some()));
        if let Some(body) = body {
            n += 1;
            report.insert(
                "expiring_put_on_the_phone".to_owned(),
                json!(
                    run.inject(n, "delivery", "a question that runs out of time", &body)
                        .await
                ),
            );
            report.insert(
                "expiring_shown".to_owned(),
                json!(run.appears(&format!("shown-{n}"), INJECTION_WAIT).await),
            );
            run.ask_step("expire");
            let chosen = run.step_done("expire", SCREEN_STEP_WAIT).await;
            report.insert("expire_step".to_owned(), json!(chosen));
            let left_ms = i64::try_from(expiring.expires_at_ms.get()).unwrap_or(i64::MAX)
                - i64::try_from(kr_ipc::now_ms().get()).unwrap_or(0);
            report.insert("expire_chosen_with_ms_left".to_owned(), json!(left_ms));
            report.insert(
                "expiring_still_waiting_when_chosen".to_owned(),
                json!(
                    worker.held(&expiring).state == kr_protocol::question::QuestionState::Pending
                ),
            );
            // The deadline, and a margin larger than the page's re-read of its list.
            let wait = Duration::from_millis(u64::try_from(left_ms.max(0)).unwrap_or(0));
            tokio::time::sleep(wait + EXPIRY_MARGIN).await;
            let ended = worker.held(&expiring);
            report.insert(
                "expiring_expired_without_an_answer".to_owned(),
                json!(
                    ended.state == kr_protocol::question::QuestionState::Expired
                        && ended.answer.0.is_none()
                ),
            );
            run.ask_step("expire-observe");
            let observed = run.step_done("expire-observe", SCREEN_STEP_WAIT).await;
            report.insert("expire_observe_step".to_owned(), json!(observed));
        }

        // A notification the person has not touched, tapped after its question has run out: a tap
        // removes a notification, so the one the person tapped above cannot be tapped again.
        let quiet = settled(
            &host,
            &worker,
            &asked_questions,
            DELIVERY_WAIT.min(run.left()),
        )
        .await;
        report.insert("untouched_started_quiet".to_owned(), json!(quiet));
        let before = fcm.sent().len();
        let untouched = worker.ask_expiring(
            "expiring-2",
            "this one is not touched before it runs out",
            UNTOUCHED_QUESTION,
        );
        asked_questions.push(untouched.clone());
        let body = delivery_after(&fcm, &token, before, DELIVERY_WAIT.min(run.left())).await;
        report.insert("untouched_delivered".to_owned(), json!(body.is_some()));
        if let Some(body) = body {
            n += 1;
            report.insert(
                "untouched_put_on_the_phone".to_owned(),
                json!(
                    run.inject(
                        n,
                        "delivery",
                        "a second question that runs out of time",
                        &body
                    )
                    .await
                ),
            );
            report.insert(
                "untouched_shown".to_owned(),
                json!(run.appears(&format!("shown-{n}"), INJECTION_WAIT).await),
            );
            let left_ms = i64::try_from(untouched.expires_at_ms.get()).unwrap_or(i64::MAX)
                - i64::try_from(kr_ipc::now_ms().get()).unwrap_or(0);
            report.insert("untouched_shown_with_ms_left".to_owned(), json!(left_ms));
            let wait = Duration::from_millis(u64::try_from(left_ms.max(0)).unwrap_or(0));
            tokio::time::sleep(wait + EXPIRY_MARGIN).await;
            report.insert(
                "untouched_expired_without_an_answer".to_owned(),
                json!(
                    worker.held(&untouched).state == kr_protocol::question::QuestionState::Expired
                        && worker.held(&untouched).answer.0.is_none()
                ),
            );
            run.ask_step("expire-tap");
            let tapped = run.step_done("expire-tap", SCREEN_STEP_WAIT).await;
            report.insert("expire_tap_step".to_owned(), json!(tapped));
            report.insert(
                "untouched_still_expired_without_an_answer".to_owned(),
                json!(
                    worker.held(&untouched).state == kr_protocol::question::QuestionState::Expired
                        && worker.held(&untouched).answer.0.is_none()
                ),
            );
        }
    }

    // ---- Renewal with the phone away (16.09) ------------------------------------------------
    // The phone's installation has the gateway issue its authorisation again and tells the host
    // nothing, and its application is ended. The host's bearer is now one the gateway will not
    // take. The next delivery is refused for it, and the daemon renews through the gateway, with
    // nobody on the phone, and delivers.
    let revision_before = credentials.held(sender_id).map(|held| held.revision.get());
    run.ask_step("reissue");
    let phone_state = run.step_done("reissue", INJECTION_WAIT).await;
    report.insert("reissue_step".to_owned(), json!(phone_state));
    let before = fcm.sent().len();
    asked_questions
        .push(worker.ask_with_context("renew-1", "the host holds a bearer the gateway replaced"));
    let renewed = until(RENEWAL_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .skip(before)
            .any(|sent| is_delivery(sent, &token))
    })
    .await;
    let revision_after = credentials.held(sender_id).map(|held| held.revision.get());
    report.insert("renewal_delivered".to_owned(), json!(renewed));
    report.insert(
        "revision_before_the_reissue".to_owned(),
        json!(revision_before),
    );
    report.insert(
        "revision_after_the_renewal".to_owned(),
        json!(revision_after),
    );
    let after = destination_of(&host, &id);
    report.insert(
        "renewal_left_the_destination_as_it_was".to_owned(),
        json!(after.as_ref().is_some_and(|after| after.binding_digest()
            == destination.binding_digest()
            && after.enabled)),
    );
    report.insert(
        "renewal_kept_the_authorisation".to_owned(),
        json!(match after.as_ref().map(|after| &after.destination) {
            Some(kr_delivery::destination::Destination::Push(after)) =>
                after.sender_record_id == sender_id,
            _ => false,
        }),
    );

    // ---- A token the provider does not know (16.16) -----------------------------------------
    // The provider answers a send as it does for a token that was never registered or has been
    // deleted. The host takes the destination out of service and sends nothing more to it; a new
    // registration, with a new token, answered through the same challenge, resumes delivery.
    fcm.forget(&token);
    let before = fcm.sent().len();
    asked_questions.push(worker.ask_with_context("gone-1", "the provider does not know the token"));
    let unregistered = until(DELIVERY_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .skip(before)
            .any(|sent| sent.token == token && sent.answered == push_support::Answer::Unregistered)
    })
    .await;
    report.insert(
        "provider_answered_unregistered".to_owned(),
        json!(unregistered),
    );
    let disabled = until(DELIVERY_WAIT.min(run.left()), || {
        destination_of(&host, &id).is_some_and(|record| !record.enabled)
    })
    .await;
    report.insert("destination_out_of_service".to_owned(), json!(disabled));
    let sent_so_far = fcm.sent().len();
    asked_questions
        .push(worker.ask_with_context("gone-2", "nothing may reach a destination out of service"));
    let settled_out = settled(
        &host,
        &worker,
        &asked_questions,
        DELIVERY_WAIT.min(run.left()),
    )
    .await;
    report.insert(
        "nothing_sent_while_out_of_service".to_owned(),
        json!(settled_out && fcm.sent().len() == sent_so_far),
    );

    // The phone registers again with a token the provider knows.
    let replacement = format!("{token}-replaced");
    run.ask_step("newtoken");
    let challenged = until(REGISTRATION_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .any(|sent| is_challenge(sent, &replacement))
    })
    .await;
    report.insert("replacement_challenged".to_owned(), json!(challenged));
    if challenged {
        let message = fcm
            .sent()
            .into_iter()
            .find(|sent| is_challenge(sent, &replacement))
            .expect("the challenge")
            .body;
        n += 1;
        report.insert(
            "replacement_challenge_put_on_the_phone".to_owned(),
            json!(
                run.inject(n, "challenge", "the replacement's challenge", &message)
                    .await
            ),
        );
    }
    report.insert(
        "newtoken_step".to_owned(),
        json!(run.step_done("newtoken", REGISTRATION_WAIT).await),
    );
    let resumed = until(REGISTRATION_WAIT.min(run.left()), || {
        destination_of(&host, &id).is_some_and(|record| record.enabled)
    })
    .await;
    report.insert("destination_back_in_service".to_owned(), json!(resumed));
    let before = fcm.sent().len();
    asked_questions.push(worker.ask_with_context("back-1", "the replacement token is known"));
    let back = until(DELIVERY_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .skip(before)
            .any(|sent| is_delivery(sent, &replacement))
    })
    .await;
    report.insert("delivery_resumed_on_the_new_token".to_owned(), json!(back));

    // ---- The Previews choice (16.11) ---------------------------------------------------------
    // The person turns previews off on the phone: the phone takes the host's key out of what its
    // receiver holds and tells the host, and the next notification carries no preview. Turned on
    // again, the next carries a sealed one. Each is put on the phone, whose receiver says what it
    // made of it.
    for (step, on) in [("previews-off", false), ("previews-on", true)] {
        let key = step.replace('-', "_");
        run.ask_step(step);
        report.insert(
            format!("{key}_step"),
            json!(run.step_done(step, REGISTRATION_WAIT).await),
        );
        let told = until(REGISTRATION_WAIT.min(run.left()), || {
            destination_of(&host, &id).is_some_and(|record| {
                matches!(
                    &record.destination,
                    kr_delivery::destination::Destination::Push(push) if push.previews_enabled == on
                )
            })
        })
        .await;
        report.insert(format!("{key}_host_told"), json!(told));
        let before = fcm.sent().len();
        asked_questions.push(worker.ask_with_context(
            &format!("{step}-1"),
            "the person chose what a notification shows",
        ));
        let delivered = until(DELIVERY_WAIT.min(run.left()), || {
            fcm.sent()
                .iter()
                .skip(before)
                .any(|sent| is_delivery(sent, &replacement))
        })
        .await;
        report.insert(format!("{key}_delivered"), json!(delivered));
        if delivered {
            let sent = fcm
                .sent()
                .into_iter()
                .skip(before)
                .find(|sent| is_delivery(sent, &replacement))
                .expect("the delivery");
            report.insert(
                format!("{key}_carries_a_preview"),
                json!(
                    data_of(&sent.body)
                        .get("preview")
                        .is_some_and(|preview| !preview.is_null())
                ),
            );
            n += 1;
            report.insert(format!("{key}_message"), json!(n));
            report.insert(
                format!("{key}_put_on_the_phone"),
                json!(run.inject(n, "delivery", "a question", &sent.body).await),
            );
        }
    }

    // ---- A burst (16.17) --------------------------------------------------------------------
    // Twenty-two questions at once. The host keeps every request; what reaches the provider is what
    // the host's own limits and the gateway's let through, and the host's journal accounts for
    // each of the twenty-two.
    let burst = 22;
    let events_before = host
        .controller()
        .delivery()
        .with(|producer| Ok(producer.journal().events().expect("the events").len()))
        .expect("the daemon's journal");
    let deliveries_before = deliveries_of(&host).len();
    let sent_before = fcm
        .sent()
        .iter()
        .filter(|sent| is_delivery(sent, &replacement))
        .count();
    for number in 1..=burst {
        asked_questions.push(worker.ask_with_context(&format!("burst-{number}"), "one of a burst"));
    }
    let burst_settled = settled(
        &host,
        &worker,
        &asked_questions,
        REGISTRATION_WAIT.min(run.left()),
    )
    .await;
    // Every record of the burst is at rest before it is counted: none is waiting for a first try,
    // on the wire, or waiting for another.
    let at_rest = until(DELIVERY_WAIT.min(run.left()), || {
        deliveries_of(&host)
            .iter()
            .skip(deliveries_before)
            .all(|record| {
                !matches!(
                    record.state,
                    kr_delivery::journal::DeliveryState::Admitted
                        | kr_delivery::journal::DeliveryState::InFlight
                        | kr_delivery::journal::DeliveryState::Retrying
                )
            })
    })
    .await;
    let records = deliveries_of(&host);
    let fresh: Vec<_> = records.iter().skip(deliveries_before).collect();
    let events_after = host
        .controller()
        .delivery()
        .with(|producer| Ok(producer.journal().events().expect("the events").len()))
        .expect("the daemon's journal");
    let count_of = |state: kr_delivery::journal::DeliveryState| {
        fresh.iter().filter(|record| record.state == state).count()
    };
    let accepted = count_of(kr_delivery::journal::DeliveryState::Accepted);
    let collapsed = count_of(kr_delivery::journal::DeliveryState::Collapsed);
    // What the host sent for the allowance, and the one attention update it sends for the rest: the
    // update is an accepted delivery that carries the suppression it stands for.
    let updates = fresh
        .iter()
        .filter(|record| {
            record.state == kr_delivery::journal::DeliveryState::Accepted
                && record.suppression.is_some()
        })
        .count();
    let sends = accepted - updates;
    // Whatever the host handed the gateway and the gateway took reaches the stand-in; let the last
    // of it arrive before counting.
    let reached = until(DELIVERY_WAIT.min(run.left()), || {
        fcm.sent()
            .iter()
            .filter(|sent| is_delivery(sent, &replacement))
            .count()
            - sent_before
            >= accepted
    })
    .await;
    let at_provider = fcm
        .sent()
        .iter()
        .filter(|sent| is_delivery(sent, &replacement))
        .count()
        - sent_before;
    let mut states = std::collections::BTreeMap::<String, usize>::new();
    for record in &fresh {
        *states.entry(format!("{:?}", record.state)).or_default() += 1;
    }
    report.insert("burst_states".to_owned(), json!(states));
    // The allowance a destination has until a plan gives it another: what the host accepts of a
    // burst is that many, and the rest collapses into one update.
    report.insert(
        "burst_policy_burst".to_owned(),
        json!(kr_protocol::push::FREE_PUSH_BURST),
    );
    report.insert("burst_at_rest".to_owned(), json!(at_rest));
    // The allowance refills while the burst is admitted, so what the host accepts is the allowance
    // plus what the span between its first and last admission refilled. The host's own clock says
    // how long that was.
    let admitted: Vec<u64> = fresh
        .iter()
        .map(|record| record.admitted_at_ms.get())
        .collect();
    report.insert(
        "burst_span_ms".to_owned(),
        json!(
            admitted.iter().max().copied().unwrap_or(0)
                - admitted.iter().min().copied().unwrap_or(0)
        ),
    );
    report.insert(
        "burst_refill_ms".to_owned(),
        json!(kr_delivery::budget::BURST_REFILL_MS),
    );
    report.insert(
        "burst_details".to_owned(),
        json!(
            fresh
                .iter()
                .filter_map(|record| record.detail.clone())
                .collect::<std::collections::BTreeSet<_>>()
        ),
    );
    report.insert("burst_asked".to_owned(), json!(burst));
    report.insert("burst_settled".to_owned(), json!(burst_settled));
    report.insert(
        "burst_events_retained".to_owned(),
        json!(events_after - events_before),
    );
    report.insert("burst_deliveries_written".to_owned(), json!(fresh.len()));
    report.insert("burst_accepted".to_owned(), json!(accepted));
    report.insert("burst_sends".to_owned(), json!(sends));
    report.insert("burst_updates".to_owned(), json!(updates));
    report.insert("burst_collapsed".to_owned(), json!(collapsed));
    report.insert(
        "burst_other".to_owned(),
        json!(fresh.len() - accepted - collapsed),
    );
    report.insert("burst_at_the_provider".to_owned(), json!(at_provider));
    report.insert("burst_provider_caught_up".to_owned(), json!(reached));

    // ---- Unpairing (16.10) ------------------------------------------------------------------
    // The owner unpairs the phone. The destination ends, the daemon forgets the credential and its
    // secret store gives the bearer up, and the gateway is asked to revoke the authorisation, which
    // it takes: nothing is owed afterwards.
    let held_now = credentials
        .held(sender_id)
        .map(|held| held.secret.expose().to_vec());
    let stored_before = held_now
        .as_deref()
        .is_some_and(|bearer| secret_store_holds(&host, bearer));
    let mut client = host.client().await;
    let revoked: Result<kr_protocol::sharing::RevocationResult, _> = net_support::pairing::mutate(
        host.environment_id,
        &mut client,
        kr_protocol::method::Method::DeviceRevoke,
        &kr_protocol::sharing::DeviceRevokeParams { device_id },
    )
    .await;
    drop(client);
    report.insert("unpaired".to_owned(), json!(revoked.is_ok()));
    report.insert(
        "bearer_was_in_the_secret_store".to_owned(),
        json!(stored_before),
    );
    report.insert(
        "destination_ended".to_owned(),
        json!(
            destination_of(&host, &id)
                .is_none_or(|record| !record.enabled && record.rule.is_none())
        ),
    );
    report.insert(
        "credential_forgotten".to_owned(),
        json!(credentials.held(sender_id).is_none()),
    );
    report.insert(
        "secret_store_gave_the_bearer_up".to_owned(),
        json!(
            held_now
                .as_deref()
                .is_some_and(|bearer| !secret_store_holds(&host, bearer))
                && !secret_store_holds(&host, &first_bearer)
        ),
    );
    let revocation_settled = until(REGISTRATION_WAIT.min(run.left()), || {
        host.controller()
            .delivery()
            .with(|producer| {
                Ok(producer
                    .journal()
                    .revocations_due(u64::MAX, 64)
                    .expect("a read")
                    .is_empty())
            })
            .expect("the daemon's journal")
    })
    .await;
    report.insert(
        "revocation_no_longer_owed".to_owned(),
        json!(revocation_settled),
    );
    let sent_end = fcm.sent().len();
    asked_questions.push(worker.ask_with_context("after-unpair", "nobody is left to tell"));
    let settled_end = settled(
        &host,
        &worker,
        &asked_questions,
        DELIVERY_WAIT.min(run.left()),
    )
    .await;
    report.insert(
        "nothing_sent_after_unpairing".to_owned(),
        json!(settled_end && fcm.sent().len() == sent_end),
    );

    // ---- The end ----------------------------------------------------------------------------
    report.insert(
        "provider_paths".to_owned(),
        json!(
            fcm.paths()
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        ),
    );
    report.insert("provider_tokens_minted".to_owned(), json!(fcm.minted()));
    run.write("report.json", &Value::Object(report).to_string());
    run.appears("finish", run.left()).await;
    net_support::worker::stop_with_workers(host, [worker]).await;
}

/// KR-REQ-16.06: runs the host for one phone that registers through a gateway whose sender account
/// is a real one, from the invitation to the host holding the phone as a destination, and then
/// reads the host again after the phone has tried a registration with a token the provider does
/// not know.
///
/// The run is one delivery of the registration challenge through the provider's push service to a
/// debug build on an Android emulator with Google Play services and no account. This case reports
/// only what the host held: the count of destinations at one sample after the owner's
/// confirmation; the one destination record that ended the wait for it, with the time the wait
/// first saw it and the record's configuration timestamp, its authorisation and its state;
/// and, when the script says the phone's negative step ended, the count of destinations and the
/// record's authorisation again. The rest is shown by the run's other records, which whoever runs
/// the case reads beside this report: the phone's records show that the receiver answered the
/// challenge, and the gateway's that it sent the challenge to the phone's own token, bound the
/// token and then issued the sender authorisation. The host's samples alone do not show that the
/// host held no destination before that authorisation: the sample after the confirmation does not
/// pause the phone, and the first-seen time is when the wait saw the record, not when it was
/// written. The configuration timestamp is not the write time either: the host samples it (the
/// later of its clock and its own UTC floor) before it awaits the gateway's confirmation, puts it
/// in the record, and writes the destination after the confirmation.
///
/// It does not show a physical phone, its radio, its battery policy or a maker's limits on
/// background work; a delivery to an application that is stopped or whose screen is off; an Apple
/// device or Apple's push service; a release or store-signed build; the managed service's own
/// gateway; or the refusals of a challenge that is not the pending one, which the other case
/// shows. The host reaches no origin that is not on loopback and sends nothing to the provider:
/// the gateway does, and this case does not count its sends.
///
/// The case asserts only its set-up: the transport, the script's `go` and the phone's pairing. It
/// ends successfully without a registration and without the negative step, so a report with
/// `destination_present` false or `negative_done` false is incomplete evidence, which whoever
/// judges the run must fail. A person runs this case, and no step of this repository does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "run by a person beside an emulator and a gateway that sends to the real provider"]
async fn a_phone_registers_through_the_real_provider() {
    let run = Run::from_environment();
    let peer = std::env::var("KR_HARNESS_PEER").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let gateway = env("KR_PUSH_GATEWAY");
    let mut report = serde_json::Map::new();

    // The daemon takes a credential only from the gateway this run stood its service at, and
    // delivers only to loopback. There is no stand-in for the provider and no worker: the gateway
    // reaches the provider itself.
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut stopped = host.shut_down().await;
    stopped.account_service_stays_at(&gateway);
    let host = stopped
        .start_with_timer(Arc::new(kr_controller::quiet::RealTimer))
        .await;
    assert!(
        host.controller()
            .attach_delivery_transport(Arc::new(LoopbackOnly(ManagedTransports::new(
                Outbound::Direct
            )))),
        "the daemon takes the run's transport"
    );
    run.write("ready.json", &json!({ "gateway": gateway }).to_string());
    assert!(
        run.appears("go", INVITATION_WAIT).await,
        "the script never said the phone was ready"
    );

    let device_id = pair_a_phone(&run, &host, &owner, &peer).await;
    report.insert("device_id".to_owned(), json!(device_id.to_string()));
    // One sample right after the owner's confirmation; the phone is not paused, so it says how many
    // destinations the host held then and nothing of what the phone does next.
    report.insert(
        "destinations_at_pairing".to_owned(),
        json!(destination_count(&host)),
    );

    // Waits for the host to hold the phone as a destination, which it does once the phone hands it
    // the authorisation the gateway issued. What led to that is in the phone's and the gateway's
    // records, not here.
    let id =
        kr_delivery::destination::DestinationId::new(device_id.to_string()).expect("an identifier");
    // The record that ends the wait is kept, and the report is written from it alone. When the wait
    // times out the last read found none, and the report holds no destination.
    let mut seen = None;
    until(REGISTRATION_WAIT.min(run.left()), || {
        seen = destination_of(&host, &id).map(|record| (record, kr_ipc::now_ms().get()));
        seen.is_some()
    })
    .await;
    let registered = seen.is_some();
    destination_fields(
        &mut report,
        seen.as_ref()
            .map(|(record, first_seen_ms)| (record, *first_seen_ms)),
    );
    run.write(
        "registered.json",
        &Value::Object(report.clone()).to_string(),
    );

    // The script has the phone try a registration with a token the provider does not know, and
    // says when it has ended. A run that registered nothing has no second step.
    let after_negative = if registered && run.appears("negative-done", run.left()).await {
        Some((
            destination_count(&host),
            destination_of(&host, &id).and_then(|record| sender_record_of(&record)),
        ))
    } else {
        None
    };
    negative_step_fields(&mut report, after_negative);
    run.write("report.json", &Value::Object(report).to_string());
    run.appears("finish", run.left()).await;
    host.stop().await;
}

/// The real-provider case writes its destination fields from the one record that ended its wait, so
/// a report that says there was no destination holds none of a destination's fields, and says in
/// plain fields whether the phone's negative step ran.
#[test]
fn the_real_provider_report_is_written_from_one_destination_record() {
    use kr_delivery::destination::{
        Destination, DestinationId, DestinationRecord, PreviewKeys, PushDestination,
    };
    use kr_protocol::ids::{InstallationId, PushSenderRecordId};
    use kr_protocol::scalars::{NotificationPreviewKey, TimestampMs, Uuid};

    let record = DestinationRecord {
        id: DestinationId::new("a-phone").expect("an identifier"),
        destination: Destination::Push(Box::new(PushDestination {
            installation_id: InstallationId::new(Uuid::from_bytes([7; 16])),
            sender_record_id: PushSenderRecordId::new(Uuid::from_bytes([9; 16])),
            preview_keys: PreviewKeys::only(NotificationPreviewKey::from_bytes([3; 32]), 1),
            previews_enabled: true,
            mailbox_key: None,
        })),
        rule: None,
        enabled: true,
        configured_at_ms: TimestampMs::new(900),
    };
    let record_fields = [
        "destination_configured_at_ms",
        "destination_enabled",
        "sender_record_id",
        "preview_key_id",
    ];

    let mut held = serde_json::Map::new();
    destination_fields(&mut held, Some((&record, 1_000)));
    assert_eq!(held.get("destination_present"), Some(&json!(true)));
    assert_eq!(held.get("destination_first_seen_ms"), Some(&json!(1_000)));
    assert_eq!(held.get("destination_configured_at_ms"), Some(&json!(900)));
    assert_eq!(held.get("destination_enabled"), Some(&json!(true)));
    assert_eq!(
        held.get("sender_record_id"),
        Some(&json!(sender_record_of(&record)))
    );
    let Destination::Push(push) = &record.destination else {
        panic!("the record is a push destination");
    };
    assert_eq!(
        held.get("preview_key_id"),
        Some(&json!(preview_key_id_of(push)))
    );

    // A wait that ended with no record, whether or not one appeared after it, reports no destination.
    let mut none = serde_json::Map::new();
    destination_fields(&mut none, None);
    assert_eq!(none.get("destination_present"), Some(&json!(false)));
    assert_eq!(none.get("destination_first_seen_ms"), Some(&Value::Null));
    assert!(
        record_fields.iter().all(|name| !none.contains_key(*name)),
        "a report of no destination holds no field of a destination: {none:?}"
    );

    let mut after = serde_json::Map::new();
    negative_step_fields(&mut after, Some((1, Some("a-sender".to_owned()))));
    assert_eq!(after.get("negative_done"), Some(&json!(true)));
    assert_eq!(after.get("destinations_after_negative"), Some(&json!(1)));
    assert_eq!(
        after.get("sender_record_id_after_negative"),
        Some(&json!("a-sender"))
    );

    let mut never = serde_json::Map::new();
    negative_step_fields(&mut never, None);
    assert_eq!(never.get("negative_done"), Some(&json!(false)));
    assert!(
        !never.contains_key("destinations_after_negative")
            && !never.contains_key("sender_record_id_after_negative"),
        "a negative step that did not run reports nothing of what followed it: {never:?}"
    );
}

/// A script waits for a control file's name and then reads it once, so the name must not exist until
/// the whole text is in the file.
#[test]
fn a_control_file_has_its_whole_text_when_its_name_first_exists() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::TempDir::new().expect("a directory");
    let run = Run {
        directory: directory.path().to_path_buf(),
        end: Instant::now() + Duration::from_secs(60),
    };
    let text = json!({ "n": 1, "kind": "challenge", "note": "x".repeat(70_000) }).to_string();
    let mut held = false;
    run.write_holding("inject-1.json", &text, || {
        held = true;
        assert!(
            !run.file("inject-1.json").exists(),
            "the name exists before the text is whole"
        );
        assert_eq!(
            std::fs::read_to_string(run.file("inject-1.json.tmp")).expect("the temporary file"),
            text,
            "the temporary file does not hold the whole text"
        );
    });
    assert!(held, "the write did not stop between the text and the name");
    assert_eq!(
        std::fs::read_to_string(run.file("inject-1.json")).expect("the file"),
        text,
        "the file does not hold the whole text"
    );
    assert!(
        !run.file("inject-1.json.tmp").exists(),
        "the temporary file stays"
    );
    let mode = std::fs::metadata(run.file("inject-1.json"))
        .expect("its metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "another user can read the file");
}
