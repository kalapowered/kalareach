//! What the pairing screen and the owner's confirmations send the page, and where this computer
//! keeps its tries with a code.
//!
//! The daemon here is kr-controller's in-process host, the same network service and controller the
//! binary runs, with its room in this process; its test support is included by path. The device is
//! this crate's own [`Device`] and [`Owner`], built from parts a test gives: a secret store in
//! memory rather than this computer's keychain, the host's room, and endpoints on loopback.

#[path = "../../../../crates/kr-controller/tests/support/backup_seed.rs"]
mod backup_seed;
#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use companion_platform::scan::Scan;
use companion_tauri::acquisition::Rates;
use companion_tauri::device::{Device, Holding, Parts};
use companion_tauri::error::CommandError;
use companion_tauri::owner::{Owner, RequestView};
use companion_tauri::pairing::Source;
use kr_client::pairing::BoxFuture;
use kr_client::pairing::candidate::{AttemptState, CandidateRoom};
use kr_client::pairing::checkpoint::{Acquisition, ReadCause, Unsettled, read_checkpoint};
use kr_client::pairing::clock::DeviceClock;
use kr_client::pairing::failure::FailureKind;
use kr_client::pairing::owner::{Ceremony, CeremonyKind, CeremonyOutcome, ReviewOutcome};
use kr_client::pairing::paired::{PairedHost, PairedHosts, PendingAttempt, Resumable, StopOutcome};
use kr_client::pairing::room::{RoomError, RoomSocket};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore, store_device_keys};
use kr_protocol::backup_checkpoint::HostCheckpoint;
use kr_protocol::confirmation::ConfirmationSubject;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, EnvironmentId, GrantId, InvitationId};
use kr_protocol::invitation::PairingApproval;
use kr_protocol::invitation::{
    InviteEntry, InviteGrantKind, InviteMode, InviteModeKind, PairInviteParams, PairInviteResult,
    default_rendezvous_origin,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{
    CodeQrPayload, DeviceName, KeyPurpose, Locator, ProposedGrant, QrPayload, RendezvousOrigin,
    ShortCode,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Digest256, Nullable, Uuid, to_base64url};
use net_support::pairing::{self as calls, Signer};
use net_support::{Host, proposal};
use support::scripted::{Event, Form, Pending, ScriptedHost, Seen, Step, a_checkpoint};
use support::{
    Capture, Companion, StubIntake, WATCHDOG, device, loopback, on_relay, owner_device, reached,
};

fn awaiting(state: &AttemptState) -> bool {
    matches!(state, AttemptState::AwaitingApproval { .. })
}

fn paired(state: &AttemptState) -> bool {
    matches!(state, AttemptState::Paired { .. })
}

fn viewer() -> ProposedGrant {
    proposal(&[ActionRight::SessionView])
}

/// Issues a code invitation at the host's default origin.
async fn invite_code(
    environment: EnvironmentId,
    client: &mut kr_ipc::client::LocalClient,
    signer: &Signer<'_>,
) -> PairInviteResult {
    let grant = viewer();
    calls::confirm_subject(
        environment,
        client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Code,
            rendezvous_origin: Nullable::null(),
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
                rendezvous_origin: Nullable::null(),
            },
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant,
        },
    )
    .await
    .expect("a code invitation")
}

/// A ceremony that answers as a test says, and counts what it was asked.
struct StubCeremony {
    answer: Mutex<CeremonyOutcome>,
    asked: AtomicUsize,
}

impl StubCeremony {
    fn answering(answer: CeremonyOutcome) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            asked: AtomicUsize::new(0),
        })
    }

    /// Answers `answer` from now on.
    fn will_answer(&self, answer: CeremonyOutcome) {
        *self.answer.lock().expect("the answer") = answer;
    }
}

impl Ceremony for StubCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::TouchId
    }

    fn verify<'a>(&'a self, _reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let answer = *self.answer.lock().expect("the answer");
        Box::pin(async move { answer })
    }
}

/// A ceremony a person takes their time over, and then confirms.
struct SlowCeremony {
    takes: Duration,
}

impl Ceremony for SlowCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::TouchId
    }

    fn verify<'a>(&'a self, _reason: &'a str, within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        Box::pin(async move {
            tokio::time::sleep(self.takes.min(within)).await;
            CeremonyOutcome::Confirmed
        })
    }
}

/// A ceremony whose person has not answered yet: each time it is asked it says so, and then waits
/// until the test lets one answer through.
struct GatedCeremony {
    asked: AtomicUsize,
    started: tokio::sync::Notify,
    gate: tokio::sync::Semaphore,
}

impl GatedCeremony {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            asked: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            gate: tokio::sync::Semaphore::new(0),
        })
    }
}

impl Ceremony for GatedCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::FaceId
    }

    fn verify<'a>(&'a self, _reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        Box::pin(async move {
            if let Ok(permit) = self.gate.acquire().await {
                permit.forget();
            }
            CeremonyOutcome::Confirmed
        })
    }
}

/// What a host asks its owner to confirm: an invitation for a viewer, offered on its network.
fn an_invitation() -> ConfirmationSubject {
    ConfirmationSubject::IssueInvitation {
        mode: InviteModeKind::Direct,
        rendezvous_origin: Nullable::null(),
        grant_kind: InviteGrantKind::SessionInvitation,
        proposed_grant: viewer(),
    }
}

/// Every way a secret could appear in the page's text.
fn spellings(bytes: &[u8]) -> Vec<String> {
    use std::fmt::Write as _;
    let hex = bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    });
    let array = serde_json::to_string(bytes).expect("an array");
    vec![to_base64url(bytes), hex, array]
}

/// The captured texts that carry any of `secrets`.
fn carrying(texts: &[String], secrets: &[String]) -> Vec<String> {
    texts
        .iter()
        .filter(|text| secrets.iter().any(|secret| text.contains(secret)))
        .cloned()
        .collect()
}

/// The digests the owner approves the device bound to `invitation` by, spelled every way a secret
/// could appear.
async fn approved(
    client: &mut kr_ipc::client::LocalClient,
    invitation: kr_protocol::ids::InvitationId,
) -> Vec<String> {
    let status = calls::owner_status(client, invitation)
        .await
        .expect("the owner reads its invitation");
    let approval = status
        .owner
        .0
        .and_then(|view| view.approval.0)
        .expect("a bound candidate the owner can approve");
    let digests = match approval {
        PairingApproval::Code {
            transcript,
            host_bundle_hash,
            client_bundle_hash,
        } => vec![transcript, host_bundle_hash, client_bundle_hash],
        PairingApproval::Direct {
            transcript_digest,
            client_key_digest,
        } => vec![transcript_digest, client_key_digest],
    };
    digests
        .iter()
        .flat_map(|digest| spellings(digest.as_bytes()))
        .collect()
}

/// The four private seeds of the device whose secrets are in `store`, as the store keeps them, and
/// its two public identities, spelled every way a secret could appear.
fn key_bytes(store: &dyn SecretStore) -> Vec<String> {
    let keys = kr_crypto::store::load_device_keys(store, "device")
        .expect("readable")
        .expect("the device made its keys");
    let mut bytes: Vec<Vec<u8>> = KeyPurpose::ALL
        .iter()
        .map(|purpose| {
            let name = kr_crypto::store::SecretName::device_key("device", *purpose)
                .expect("a secret's name");
            store
                .get(&name)
                .expect("readable")
                .expect("the seed is kept")
                .expose()
                .to_vec()
        })
        .collect();
    bytes.push(keys.transport.public().as_bytes().to_vec());
    bytes.push(keys.authorisation.public().as_bytes().to_vec());
    bytes.iter().flat_map(|bytes| spellings(bytes)).collect()
}

/// KR-REQ-10.06, KR-REQ-10.36: everything the page is sent, through the commands it calls and the
/// two events the application publishes, while this computer pairs by a typed code, by a direct
/// invitation read from the pasteboard and by one the phone's scanner read, and while it confirms
/// one request as an owner and declines another, carries none of these: the invitations' text or secret, the code's secret characters,
/// a challenge's identifier, nonce or digest, the owner's proof, the transcript and bundle digests
/// the owner approves, or any key of this computer, the owner or the host. The same scan finds a
/// secret planted in one event, so it is shown to work on what the events carry. A confirming
/// ceremony completes exactly the challenge the host listed; a declining one completes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_page_is_sent_no_secret_while_this_computer_pairs_and_confirms() {
    use serde_json::json;

    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let room = || -> Arc<dyn CandidateRoom> { Arc::new(host.room.clone()) };
    let mut secrets = Vec::new();

    // By a code, as the page types it.
    let code_data = tempfile::tempdir().expect("a directory");
    let code_secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let by_code = Companion::start(
        code_data.path(),
        support::parts(Arc::clone(&code_secrets), room()),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        Arc::new(StubIntake::default()),
    );
    let invited = invite_code(environment, &mut client, &owner).await;
    let InviteEntry::Code { code, qr_text, .. } = &invited.entry else {
        panic!("a code invitation");
    };
    let code = code.as_str().to_owned();
    assert_eq!(
        by_code.call("pairing_start_code", json!({ "code": code })),
        Ok(serde_json::Value::Null)
    );
    by_code
        .reached(|state| state["state"] == "awaiting_approval")
        .await;
    secrets.extend(approved(&mut client, invited.invitation_id).await);
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    by_code.reached(|state| state["state"] == "paired").await;
    by_code
        .call("pairing_stop", json!({}))
        .expect("back at the start");

    // By a direct invitation read from the pasteboard, on a second computer: one computer pairs
    // with one host once.
    let direct = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct {
        qr_text: direct_text,
    } = &direct.entry
    else {
        panic!("a direct invitation");
    };
    let direct_data = tempfile::tempdir().expect("a directory");
    let direct_secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let pasteboard = StubIntake::holding(direct_text.as_str(), false);
    let by_paste = Companion::start(
        direct_data.path(),
        support::parts(Arc::clone(&direct_secrets), room()),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        pasteboard.clone(),
    );
    let pasted = by_paste
        .call("pairing_paste", json!({}))
        .expect("the invitation is read");
    assert_eq!(pasted["invitation"]["mode"], "direct");
    assert_eq!(pasted["cleared"], true);
    assert_eq!(pasteboard.held(), None, "the pasteboard was cleared");
    by_paste
        .call("pairing_start_read", json!({}))
        .expect("started");
    by_paste
        .reached(|state| state["state"] == "awaiting_approval")
        .await;
    secrets.extend(approved(&mut client, direct.invitation_id).await);
    calls::confirm_candidate(environment, &mut client, direct.invitation_id, &owner)
        .await
        .expect("the owner approves");
    by_paste.reached(|state| state["state"] == "paired").await;

    // By a direct invitation the phone's scanner read, on a third computer: the text goes from the
    // scanner to native code and no further.
    let scanned = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct {
        qr_text: scanned_text,
    } = &scanned.entry
    else {
        panic!("a direct invitation");
    };
    let scan_data = tempfile::tempdir().expect("a directory");
    let scan_secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let scanner = StubIntake::holding("what the pasteboard holds", false);
    scanner.will_read(scanned_text.as_str());
    let by_scan = Companion::start(
        scan_data.path(),
        support::parts(Arc::clone(&scan_secrets), room()),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        scanner.clone(),
    );
    let seen = by_scan
        .call("pairing_scan", json!({}))
        .expect("the invitation is read");
    assert_eq!(seen["invitation"]["mode"], "direct");
    assert_eq!(seen["cleared"], false);
    assert_eq!(
        scanner.held().as_deref(),
        Some("what the pasteboard holds"),
        "a scan leaves the pasteboard alone"
    );
    by_scan
        .call("pairing_start_read", json!({}))
        .expect("started");
    by_scan
        .reached(|state| state["state"] == "awaiting_approval")
        .await;
    secrets.extend(approved(&mut client, scanned.invitation_id).await);
    calls::confirm_candidate(environment, &mut client, scanned.invitation_id, &owner)
        .await
        .expect("the owner approves");
    by_scan.reached(|state| state["state"] == "paired").await;
    // The same text read from a picture reaches native code from the picker, and the page is told
    // only what it is.
    scanner.will_read(scanned_text.as_str());
    let from_picture = by_scan
        .call("pairing_scan_photo", json!({}))
        .expect("the picture is read");
    assert_eq!(from_picture["invitation"]["mode"], "direct");
    by_scan
        .call("pairing_stop", json!({}))
        .expect("the held invitation is let go of");

    // As the owner: one request confirmed, and then one declined.
    let owner_data = tempfile::tempdir().expect("a directory");
    let owner_secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    kr_crypto::store::store_device_keys(&*owner_secrets, "device", &owner_keys)
        .expect("the owner's keys are kept");
    let ceremony = StubCeremony::answering(CeremonyOutcome::Confirmed);
    let as_owner = Companion::start(
        owner_data.path(),
        support::parts(Arc::clone(&owner_secrets), room()),
        ceremony.clone(),
        Arc::new(StubIntake::default()),
    );
    support::record_owned(&as_owner.device(), &host, "the test host");
    let challenge = calls::request(environment, &mut client, an_invitation())
        .await
        .expect("the local owner asks")
        .request;
    let request = as_owner
        .listed(|request| request["checkable"] == true)
        .await;
    assert_eq!(
        as_owner.call(
            "owner_confirmation_review",
            json!({ "request": { "reference": request["reference"] } })
        ),
        Ok(json!("confirmed"))
    );
    assert_eq!(ceremony.asked.load(Ordering::SeqCst), 1);
    let acceptance = host
        .network()
        .pairing()
        .rows()
        .acceptance(challenge.confirmation_id)
        .expect("readable")
        .expect("the host recorded exactly the challenge it listed as answered");
    assert_eq!(acceptance.channel, "owner_device_presence");

    ceremony.will_answer(CeremonyOutcome::NotConfirmed);
    let declined = calls::request(
        environment,
        &mut client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Direct,
            rendezvous_origin: Nullable::null(),
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: proposal(&[ActionRight::SessionView, ActionRight::FilesRead]),
        },
    )
    .await
    .expect("the local owner asks")
    .request;
    let request = as_owner
        .listed(|request| {
            request["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("read files"))
        })
        .await;
    assert_eq!(
        as_owner.call(
            "owner_confirmation_review",
            json!({ "request": { "reference": request["reference"] } })
        ),
        Ok(json!("not_confirmed"))
    );
    assert_eq!(ceremony.asked.load(Ordering::SeqCst), 2);
    assert!(
        host.network()
            .pairing()
            .rows()
            .acceptance(declined.confirmation_id)
            .expect("readable")
            .is_none(),
        "nothing was completed"
    );

    // Everything the page was sent, scanned for every secret it must not carry.
    let payload = calls::direct_payload(&direct);
    let scanned_payload = calls::direct_payload(&scanned);
    let QrPayload::Code(code_payload) =
        QrPayload::from_text(qr_text.as_str()).expect("the code's payload")
    else {
        panic!("a code payload");
    };
    let code_secret: String = code_payload
        .code
        .to_secret_text()
        .chars()
        .filter(|character| *character != '-')
        .skip(4)
        .collect();
    secrets.extend([
        qr_text.as_str().to_owned(),
        direct_text.as_str().to_owned(),
        scanned_text.as_str().to_owned(),
        code.clone(),
        code_secret,
        challenge.confirmation_id.to_string(),
        declined.confirmation_id.to_string(),
    ]);
    let host_keys = host.network().pairing().identity().keys;
    for bytes in [
        payload.secret.expose().to_vec(),
        scanned_payload.secret.expose().to_vec(),
        challenge.nonce.as_bytes().to_vec(),
        challenge.action_digest.as_bytes().to_vec(),
        declined.nonce.as_bytes().to_vec(),
        declined.action_digest.as_bytes().to_vec(),
        acceptance.proof.signature.as_bytes().to_vec(),
        host_keys.transport.as_bytes().to_vec(),
        host_keys.authorisation.as_bytes().to_vec(),
    ] {
        secrets.extend(spellings(&bytes));
    }
    for store in [
        &owner_secrets,
        &code_secrets,
        &direct_secrets,
        &scan_secrets,
    ] {
        secrets.extend(key_bytes(&**store));
    }
    let companions = [&by_code, &by_paste, &by_scan, &as_owner];
    for companion in companions {
        assert!(
            companion
                .heard
                .texts()
                .iter()
                .any(|text| text.contains("\"state\"") || text.contains("\"ceremony\"")),
            "the events were heard"
        );
    }
    assert!(
        as_owner
            .heard
            .texts()
            .iter()
            .any(|text| text.contains("\"ceremony\"")),
        "the confirmations event was heard"
    );
    let sent: Vec<String> = companions
        .iter()
        .flat_map(|companion| companion.sent())
        .collect();
    // The flow's size is what a listener heard and what was answered, as it was counted before the
    // events were also handed over by the backend: an event that is in `sent` twice counts once.
    let counted: usize = companions
        .iter()
        .map(|companion| companion.heard.texts().len() + companion.answered.texts().len())
        .sum();
    assert!(counted > 20, "the capture saw the flow: {counted}");
    assert_eq!(carrying(&sent, &secrets), Vec::<String>::new());

    // A secret planted in an event is found by the same scan. The text is kept as it is planted,
    // since an event told once and waited for through a listener can be held back by another emit.
    let planted = secrets[secrets.len() / 2].clone();
    by_code.heard.keep(&json!({ "planted": planted }));
    let found = carrying(&by_code.heard.texts(), &secrets);
    assert_eq!(found.len(), 1, "the scan finds the one planted secret");
    assert!(found[0].contains(&planted));
}

/// KR-REQ-10.27, KR-REQ-10.06: this computer watches a host it owns while it pairs with another
/// host whose configuration shares the first one's relay and selects another resolver. The attempt
/// waits for its owner through several of the watcher's cycles and never loses its connection, and
/// the owned host is reached meanwhile: it is in contact and what it asks is listed during the
/// attempt, and it stays so once the attempt has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_watcher_reaches_an_owned_host_while_an_attempt_on_a_shared_relay_runs() {
    const RELAY: &str = "https://relay.pairing.test";
    let owner_keys = DeviceKeys::generate().expect("keys");
    let owned =
        Host::start_with_endpoint(&owner_keys, on_relay(RELAY, "http://127.0.0.1:9/pkarr")).await;
    let other_owner = DeviceKeys::generate().expect("keys");
    let joining =
        Host::start_with_endpoint(&other_owner, on_relay(RELAY, "http://127.0.0.1:10/pkarr")).await;
    let capture = Arc::new(Capture::default());
    let data = tempfile::tempdir().expect("a directory");
    let device = support::owner_device_with(&owned, &owner_keys, data.path(), &capture);
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        Rates::PRODUCT,
        || {},
    );
    watcher.start();
    support::owned_host_shown(&device, true).await;

    let mut client = joining.client().await;
    let joining_owner = Signer::OwnerDevice(&other_owner);
    let direct = calls::invite_direct(
        joining.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &joining_owner,
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct { qr_text } = &direct.entry else {
        panic!("a direct invitation");
    };
    let invitation = device.read(qr_text.as_str()).expect("an invitation");
    let _ = device.hold_for(device.begin_intake(), invitation);
    device.start_held().expect("started");
    let state = reached(&device, awaiting).await;
    assert!(awaiting(&state), "{state:?}");

    // The owned host asks its owner while the attempt waits, and the watcher lists the request.
    let mut owned_client = owned.client().await;
    calls::request(
        owned.environment_id,
        &mut owned_client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Direct,
            rendezvous_origin: Nullable::null(),
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: viewer(),
        },
    )
    .await
    .expect("the owned host asks its owner");
    support::listed(&watcher, |request| request.checkable).await;

    // The owner takes long enough for the watcher to cycle several times, and for the attempt to
    // ask again once the host's window has made room for its question.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let lost: Vec<String> = capture
        .texts()
        .into_iter()
        .filter(|text| {
            text.contains(r#""state":"reconnecting""#) || text.contains(r#""state":"ended""#)
        })
        .collect();
    assert_eq!(
        lost,
        Vec::<String>::new(),
        "the attempt kept its connection"
    );
    assert_eq!(
        support::owned_host_in_contact(&device),
        Some(true),
        "the owned host is reached while the attempt waits for its owner"
    );

    calls::confirm_candidate(
        joining.environment_id,
        &mut client,
        direct.invitation_id,
        &joining_owner,
    )
    .await
    .expect("the owner approves");
    let state = reached(&device, paired).await;
    assert!(paired(&state), "{state:?}");

    // The attempt has ended, and the owned host is still reached.
    support::listed(&watcher, |request| request.checkable).await;
    support::owned_host_shown(&device, true).await;
}

/// KR-REQ-10.06, KR-REQ-10.27: this computer owns two hosts whose configurations share a relay and
/// select different resolvers. The watcher visits both in turn and lists what each asks. While the
/// person takes their time over the first host's request, spanning several of the watcher's cycles,
/// the watcher reaches the second host and lists a request that it asks meanwhile, under the
/// reference it will have afterwards: the review confirms and the first host records the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_watcher_reaches_both_owned_hosts_while_a_review_is_open() {
    const RELAY: &str = "https://relay.pairing.test";
    let owner_keys = DeviceKeys::generate().expect("keys");
    let first =
        Host::start_with_endpoint(&owner_keys, on_relay(RELAY, "http://127.0.0.1:9/pkarr")).await;
    let second =
        Host::start_with_endpoint(&owner_keys, on_relay(RELAY, "http://127.0.0.1:10/pkarr")).await;
    let data = tempfile::tempdir().expect("a directory");
    let device = owner_device(&first, &owner_keys, data.path());
    support::record_owned(&device, &second, "the second host");
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        Arc::new(SlowCeremony {
            takes: Rates::PRODUCT.visit_every * 4,
        }),
        Rates::PRODUCT,
        || {},
    );
    watcher.start();

    let mut first_client = first.client().await;
    let asked = calls::request(first.environment_id, &mut first_client, an_invitation())
        .await
        .expect("the first host asks");
    let mut second_client = second.client().await;
    calls::request(second.environment_id, &mut second_client, an_invitation())
        .await
        .expect("the second host asks");
    let request = support::listed(&watcher, |request| request.host_name == "the test host").await;
    let waiting = support::listed(&watcher, |request| request.host_name == "the second host").await;

    let reviewing = tokio::spawn({
        let (watcher, reference) = (Arc::clone(&watcher), request.reference.clone());
        async move { watcher.review(&reference).await }
    });
    // The second host asks again while the review is open, and the watcher lists it.
    calls::request(
        second.environment_id,
        &mut second_client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Direct,
            rendezvous_origin: Nullable::null(),
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: proposal(&[ActionRight::SessionView, ActionRight::FilesRead]),
        },
    )
    .await
    .expect("the second host asks again");
    let meanwhile = support::listed(&watcher, |request| {
        request.host_name == "the second host" && request.reference != waiting.reference
    })
    .await;
    assert!(
        !reviewing.is_finished(),
        "the second host was reached while the review was open"
    );
    let outcome = tokio::time::timeout(WATCHDOG, reviewing)
        .await
        .expect("the review ends")
        .expect("the review ran")
        .expect("reviewed");
    assert_eq!(outcome, ReviewOutcome::Confirmed);
    assert!(
        first
            .network()
            .pairing()
            .rows()
            .acceptance(asked.request.confirmation_id)
            .expect("readable")
            .is_some(),
        "the first host recorded the answer"
    );
    // Both of the second host's requests are listed after the review, each under the reference it
    // had while the review was open, so whatever the page knew of them still holds.
    let again = support::listed(&watcher, |request| request.reference == waiting.reference).await;
    assert_eq!(again.host_name, "the second host");
    support::listed(&watcher, |request| request.reference == meanwhile.reference).await;
}

/// KR-REQ-10.52: one request is confirmed at a time. While the person is being asked about one, a
/// review of another is refused and asks them nothing, so what they answer is never taken for an
/// answer to the other request; once the first is done, the second can be reviewed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_review_is_refused_while_the_person_is_asked_about_the_first() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let data = tempfile::tempdir().expect("a directory");
    let device = owner_device(&host, &owner_keys, data.path());
    let ceremony = GatedCeremony::new();
    let watcher = Owner::with_rates(Arc::clone(&device), ceremony.clone(), Rates::PRODUCT, || {});
    watcher.start();

    let mut client = host.client().await;
    calls::request(host.environment_id, &mut client, an_invitation())
        .await
        .expect("the first request");
    let later = calls::request(
        host.environment_id,
        &mut client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Direct,
            rendezvous_origin: Nullable::null(),
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: proposal(&[ActionRight::SessionView, ActionRight::FilesRead]),
        },
    )
    .await
    .expect("the second request")
    .request;
    let reads_files = |request: &companion_tauri::owner::RequestView| {
        request
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("read files"))
    };
    let first = support::listed(&watcher, |request| !reads_files(request)).await;
    let second = support::listed(&watcher, reads_files).await;

    let first_review = tokio::spawn({
        let watcher = Arc::clone(&watcher);
        async move { watcher.review(&first.reference).await }
    });
    tokio::time::timeout(WATCHDOG, ceremony.started.notified())
        .await
        .expect("the person is asked about the first request");

    // The second review ends at once, without asking the person: if it did ask, the ceremony would
    // say so before the review could end.
    tokio::select! {
        refused = watcher.review(&second.reference) => {
            assert!(refused.is_err(), "a second review while one asks the person is refused");
        }
        () = ceremony.started.notified() => panic!("the person was asked about a second request"),
    }
    assert_eq!(ceremony.asked.load(Ordering::SeqCst), 1);

    ceremony.gate.add_permits(1);
    let outcome = tokio::time::timeout(WATCHDOG, first_review)
        .await
        .expect("the first review ends")
        .expect("the first review ran")
        .expect("reviewed");
    assert_eq!(outcome, ReviewOutcome::Confirmed);
    assert!(
        host.network()
            .pairing()
            .rows()
            .acceptance(later.confirmation_id)
            .expect("readable")
            .is_none(),
        "the answer to the first request confirmed nothing else"
    );

    ceremony.gate.add_permits(1);
    let outcome = tokio::time::timeout(WATCHDOG, watcher.review(&second.reference))
        .await
        .expect("the second review ends")
        .expect("reviewed");
    assert_eq!(outcome, ReviewOutcome::Confirmed);
    assert_eq!(ceremony.asked.load(Ordering::SeqCst), 2);
}

/// KR-REQ-10.06: one of this computer's hosts takes each connection, completes the authorised
/// handshake and then answers nothing, holding the connection open. It holds up nothing else:
/// each visit to it ends within its bound, the other host's request is listed soon after that host
/// asks, a review of it confirms while the watcher waits on the silent host, and the silent host is
/// shown out of contact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_host_holds_up_no_other_hosts_confirmations() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let data = tempfile::tempdir().expect("a directory");
    let device = owner_device(&host, &owner_keys, data.path());
    let silent = support::SilentHost::start(&owner_keys, "a silent host").await;
    device
        .pairing()
        .hosts
        .record(silent.record.clone())
        .expect("the silent host is recorded");
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        Rates::PRODUCT,
        || {},
    );
    watcher.start();
    // The watcher is waiting on the silent host's answer.
    silent.accepted(1).await;

    let mut client = host.client().await;
    let asked = calls::request(host.environment_id, &mut client, an_invitation())
        .await
        .expect("the host asks");
    let started = std::time::Instant::now();
    let request = support::listed(&watcher, |request| request.host_name == "the test host").await;
    let bound = companion_tauri::owner::VISIT_WITHIN * 2 + Rates::PRODUCT.visit_every * 2;
    assert!(
        started.elapsed() < bound,
        "listed in {:?}, past {bound:?}",
        started.elapsed()
    );
    let outcome = tokio::time::timeout(
        companion_tauri::owner::VISIT_WITHIN * 2,
        watcher.review(&request.reference),
    )
    .await
    .expect("the review does not wait on the silent host")
    .expect("reviewed");
    assert_eq!(outcome, ReviewOutcome::Confirmed);
    assert!(
        host.network()
            .pairing()
            .rows()
            .acceptance(asked.request.confirmation_id)
            .expect("readable")
            .is_some(),
        "the host recorded the answer"
    );
    assert_eq!(
        support::in_contact_with(&device, "a silent host"),
        Some(false)
    );
    silent.stop().await;
}

/// KR-REQ-13.01: one of this computer's hosts takes each connection, completes the authorised
/// handshake and then answers nothing, holding the connection open. It holds up no other host's
/// inbox: the visit to it ends within its bound, the other host's inbox is read, and the silent
/// host is listed out of contact. A device with no application state does not know its choice of
/// host until the settle step has run, and the visit goes to no host while the choice is not known,
/// so the case runs the step first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_host_holds_up_no_other_hosts_inbox() {
    use companion_tauri::inbox::testing::HostInboxState;
    use companion_tauri::inbox::{InboxDesk, VISIT_WITHIN};

    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let data = tempfile::tempdir().expect("a directory");
    let device = owner_device(&host, &owner_keys, data.path());
    device.settle(Holding::Nothing);
    let silent = support::SilentHost::start(&owner_keys, "a silent host").await;
    device
        .pairing()
        .hosts
        .record(silent.record.clone())
        .expect("the silent host is recorded");
    let desk = Arc::new(InboxDesk::default());

    let visits = tokio::time::timeout(VISIT_WITHIN * 2, desk.visit(&device))
        .await
        .expect("the visit does not wait on the silent host past its bound")
        .expect("the lists are read")
        .hosts;
    silent.accepted(1).await;
    let state_of = |name: &str| {
        visits
            .iter()
            .find(|each| each.name == name)
            .map(|each| desk.seen(each).state)
    };
    assert_eq!(visits.len(), 2);
    assert_eq!(state_of("the test host"), Some(HostInboxState::Read));
    assert_eq!(
        state_of("a silent host"),
        Some(HostInboxState::OutOfContact)
    );
    silent.stop().await;
}

/// A room that counts the sockets it is asked to open, and ends each before any host speaks.
#[derive(Default)]
struct CountingRoom {
    opened: Mutex<Vec<(RendezvousOrigin, String)>>,
}

impl CandidateRoom for CountingRoom {
    fn open<'a>(
        &'a self,
        origin: &'a RendezvousOrigin,
        locator: &'a Locator,
    ) -> BoxFuture<'a, Result<RoomSocket, RoomError>> {
        self.opened
            .lock()
            .expect("the record")
            .push((origin.clone(), locator.as_str().to_owned()));
        Box::pin(async move {
            Err(RoomError::Unreachable {
                origin: origin.as_str().to_owned(),
                reason: "a test room that serves nothing".to_owned(),
            })
        })
    }
}

impl CountingRoom {
    fn opened(&self) -> usize {
        self.opened.lock().expect("the record").len()
    }
}

/// KR-REQ-10.38: a code's invitation that names another pairing service than the one this computer
/// uses is not used until the person accepts that service in the platform's own alert, which names
/// both. Declined, nothing is held and no room is opened, not even when the page then asks to
/// start; accepted, the attempt goes to the named service for this attempt only, the setting stays
/// as it was, and the attempt's ending names the service it went to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_for_another_service_contacts_nothing_until_the_person_accepts_it() {
    use serde_json::json;

    let text = QrPayload::Code(CodeQrPayload {
        rendezvous_origin: RendezvousOrigin::new("https://pair.example.org").expect("an origin"),
        code: ShortCode::new("aB3x-Yz7-9Qw").expect("a code"),
    })
    .to_text()
    .expect("the invitation's text");
    let room = Arc::new(CountingRoom::default());
    let data = tempfile::tempdir().expect("a directory");
    let pasteboard = StubIntake::holding(&text, false);
    let companion = Companion::start(
        data.path(),
        support::parts(Arc::new(MemoryStore::new()), room.clone()),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        pasteboard.clone(),
    );

    let pasted = companion
        .call("pairing_paste", json!({}))
        .expect("the invitation is read");
    assert_eq!(pasted["declined"], true);
    assert_eq!(pasted["invitation"], serde_json::Value::Null);
    assert_eq!(
        *pasteboard.asked.lock().expect("the record"),
        vec![(
            "https://pair.example.org".to_owned(),
            "https://reach.kala.to".to_owned()
        )],
        "the alert named both services"
    );
    assert!(
        companion.call("pairing_start_read", json!({})).is_err(),
        "nothing is waiting to be used"
    );
    assert_eq!(room.opened(), 0, "no room was opened");

    pasteboard.copy(&text, true);
    let pasted = companion
        .call("pairing_paste", json!({}))
        .expect("the invitation is read");
    assert_eq!(pasted["invitation"]["origin_host"], "pair.example.org");
    companion
        .call("pairing_start_read", json!({}))
        .expect("started");
    let view = companion.reached(|state| state["state"] == "ended").await;
    assert_eq!(view["state"]["service"], "pair.example.org");
    assert_eq!(
        view["origin"]["host"], "reach.kala.to",
        "the service this computer uses is unchanged"
    );
    let opened: Vec<String> = room
        .opened
        .lock()
        .expect("the record")
        .iter()
        .map(|(origin, _)| origin.as_str().to_owned())
        .collect();
    assert_eq!(opened, vec!["https://pair.example.org".to_owned()]);
}

/// A code naming another service, as the camera or a picture would hand it to native code.
fn another_services_code() -> String {
    QrPayload::Code(CodeQrPayload {
        rendezvous_origin: RendezvousOrigin::new("https://pair.example.org").expect("an origin"),
        code: ShortCode::new("aB3x-Yz7-9Qw").expect("a code"),
    })
    .to_text()
    .expect("the invitation's text")
    .to_string()
}

/// The name a device's parts give is the one the pairing screen shows its person and the one a host
/// is offered, whatever this machine's host name is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_name_the_parts_give_is_the_one_shown_and_offered() {
    let data = tempfile::tempdir().expect("a directory");
    let mut parts = support::parts(
        Arc::new(MemoryStore::new()),
        Arc::new(CountingRoom::default()),
    );
    parts.name = DeviceName::new("Ravi’s Pixel").expect("a name");
    let device = Device::with(data.path(), parts, || {}).expect("the device opens");

    assert_eq!(device.view().device_name, "Ravi’s Pixel");
    assert_eq!(device.identity().name.as_str(), "Ravi’s Pixel");
}

/// A device on a room that opens nothing, for what a test does with what it takes in.
fn quiet_device(data: &std::path::Path) -> (Arc<Device>, Arc<CountingRoom>) {
    let room = Arc::new(CountingRoom::default());
    let device = device(
        data,
        Arc::new(MemoryStore::new()),
        room.clone(),
        &Arc::new(Capture::default()),
    );
    (device, room)
}

/// KR-REQ-10.17, KR-REQ-10.38: a code the phone's camera or the picker reads is taken in the way a
/// pasted invitation is. A QR that names another service waits for the person's answer in the
/// platform's own alert, which names both services, and a declined one holds nothing and contacts
/// nothing; the text of a read code never reaches the page; what is not an invitation, a picture
/// with no code and a camera that is not allowed are three different words; and a scanner or a
/// picker the person closes is no failure, and leaves nothing held, since a new intake lets go of
/// the invitation held before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_the_camera_or_the_picker_reads_is_taken_in_as_a_pasted_one_is() {
    use companion_tauri::pairing::take_in;

    let data = tempfile::tempdir().expect("a directory");
    let (device, room) = quiet_device(data.path());
    let intake = StubIntake::holding("what the pasteboard holds", false);
    let text = another_services_code();

    // Declined at the alert: nothing is held and no room is opened.
    intake.will_read(&text);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert!(view.declined && view.invitation.is_none() && !view.cancelled);
    assert_eq!(
        *intake.asked.lock().expect("the record"),
        vec![(
            "https://pair.example.org".to_owned(),
            "https://reach.kala.to".to_owned()
        )],
        "the alert named both services"
    );
    assert!(device.view().invitation.is_none());
    assert!(
        device.start_held().is_err(),
        "nothing is waiting to be used"
    );
    assert_eq!(room.opened(), 0, "no room was opened");

    // Accepted, from a picture this time: held, and the pasteboard untouched.
    intake.copy("what the pasteboard holds", true);
    intake.will_read(&text);
    let view = take_in(&*intake, &device, Source::Photo).await;
    assert_eq!(
        view.invitation
            .as_ref()
            .and_then(|each| each.origin_host.as_deref()),
        Some("pair.example.org")
    );
    assert!(!view.cleared, "a picture is no pasteboard");
    assert_eq!(intake.held().as_deref(), Some("what the pasteboard holds"));
    assert_eq!(
        *intake.read_from.lock().expect("the record"),
        vec![Source::Camera, Source::Photo]
    );

    // Closing the scanner is no failure, and the invitation held before it is let go of: a person
    // has one in hand, so a scan that ends with nothing leaves nothing to start with.
    assert!(
        device.view().invitation.is_some(),
        "one is held before the scan"
    );
    intake.will_answer(Scan::Cancelled);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert!(view.cancelled && view.failure.is_none());
    assert!(
        device.view().invitation.is_none(),
        "a new intake let go of the one held"
    );
    assert!(
        device.start_held().is_err(),
        "nothing is waiting to be used"
    );

    // What is not a KalaReach invitation is refused whatever read it, and holds nothing.
    intake.will_read(r#"{"mode":"direct"}"#);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert_eq!(view.failure, Some(FailureKind::NotAnInvitation));
    assert!(view.invitation.is_none() && device.view().invitation.is_none());

    // Three words for three things.
    intake.will_answer(Scan::NoCode);
    let view = take_in(&*intake, &device, Source::Photo).await;
    assert_eq!(view.failure, Some(FailureKind::NoCodeFound));
    intake.will_answer(Scan::CameraDenied);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert_eq!(view.failure, Some(FailureKind::CameraDenied));
    // A camera that could not be started and a picture that could not be opened are a fourth: not a
    // refusal the person can undo in Settings, and not a picture that shows no code.
    intake.will_answer(Scan::Failed);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert_eq!(view.failure, Some(FailureKind::ReaderFailed));
    intake.will_fail();
    let view = take_in(&*intake, &device, Source::Photo).await;
    assert_eq!(view.failure, Some(FailureKind::ReaderFailed));
}

/// KR-REQ-10.17: an intake holds what it read only while it is the one under way. An answer to the
/// alert that arrives after a stop, after a newer intake or after an attempt began holds nothing,
/// whatever the answer: the person is told nothing happened, and what a newer intake held stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_intake_that_was_overtaken_holds_nothing() {
    use companion_tauri::pairing::take_in;

    let data = tempfile::tempdir().expect("a directory");
    let (device, _room) = quiet_device(data.path());
    let intake = StubIntake::holding("", true);
    let text = another_services_code();

    // The alert waits until the test answers it; the answer comes once the alert was asked.
    let asked = |intake: &Arc<StubIntake>| {
        let intake = Arc::clone(intake);
        async move {
            tokio::time::timeout(WATCHDOG, async {
                while intake.asked.lock().expect("the record").is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the alert is raised");
        }
    };

    // After a stop.
    let answer = intake.hold_the_alert();
    intake.will_read(&text);
    let (view, ()) = tokio::join!(take_in(&*intake, &device, Source::Camera), async {
        asked(&intake).await;
        device.stop().await.expect("the stop ends");
        // The stop voided the intake, which may have ended already, with no one left to hear the
        // answer; one that still waits is answered, and must hold nothing either way.
        let _ = answer.send(true);
    });
    assert!(view.cancelled && view.invitation.is_none());
    assert!(device.view().invitation.is_none(), "nothing was restored");

    // After a newer intake, which holds its own invitation.
    intake.asked.lock().expect("the record").clear();
    let answer = intake.hold_the_alert();
    intake.will_read(&text);
    let newer = QrPayload::Code(CodeQrPayload {
        rendezvous_origin: default_rendezvous_origin(),
        code: ShortCode::new("Zx9k-Ab3-Cd4").expect("a code"),
    })
    .to_text()
    .expect("the invitation's text")
    .to_string();
    let (view, newer_view) = tokio::join!(take_in(&*intake, &device, Source::Camera), async {
        asked(&intake).await;
        intake.copy(&newer, true);
        let newer_view = take_in(&*intake, &device, Source::Pasteboard).await;
        answer.send(true).expect("the intake waits");
        newer_view
    });
    assert!(view.cancelled && view.invitation.is_none());
    assert_eq!(
        newer_view
            .invitation
            .as_ref()
            .and_then(|each| each.origin_host.as_deref()),
        Some("reach.kala.to")
    );
    assert_eq!(
        device.view().invitation.and_then(|each| each.origin_host),
        Some("reach.kala.to".to_owned()),
        "the newer intake's invitation is the one held"
    );
    device.stop().await.expect("the stop ends");

    // After an attempt began.
    intake.asked.lock().expect("the record").clear();
    let answer = intake.hold_the_alert();
    intake.will_read(&text);
    let (view, ()) = tokio::join!(take_in(&*intake, &device, Source::Camera), async {
        asked(&intake).await;
        device.start_code("Zx9k-Ab3-Cd4").expect("started");
        answer.send(true).expect("the intake waits");
    });
    assert!(view.cancelled && view.invitation.is_none());
    assert!(device.view().invitation.is_none(), "nothing was restored");
    device.stop().await.expect("the stop ends");

    // A reader that answers after it was overtaken says nothing, whatever it answered: no word of
    // failure on the page, and no alert for a code that names another service.
    let asked_of_reader = |intake: &Arc<StubIntake>, before: usize| {
        let intake = Arc::clone(intake);
        async move {
            tokio::time::timeout(WATCHDOG, async {
                while intake.read_from.lock().expect("the record").len() == before {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the reader is asked");
        }
    };
    for late in [
        Ok(Scan::NoCode),
        Ok(Scan::CameraDenied),
        Err(companion_platform::PlatformError(
            "the scanner could not start".to_owned(),
        )),
        Ok(Scan::Text(zeroize::Zeroizing::new(text.clone()))),
    ] {
        intake.asked.lock().expect("the record").clear();
        let before = intake.read_from.lock().expect("the record").len();
        let reading = intake.hold_the_read();
        let (view, ()) = tokio::join!(take_in(&*intake, &device, Source::Camera), async {
            asked_of_reader(&intake, before).await;
            device.stop().await.expect("the stop ends");
            // As above: an intake that the stop voided may have ended already.
            let _ = reading.send(late);
        });
        assert!(
            view.cancelled && view.failure.is_none() && view.invitation.is_none() && !view.declined,
            "an overtaken reading says nothing"
        );
        assert!(
            intake.asked.lock().expect("the record").is_empty(),
            "no alert was raised for it"
        );
    }
}

/// KR-REQ-10.17: when the application stops being in front, what was read and is not used yet is let
/// go of: an invitation held for the person, and an intake that has read its text and waits for the
/// answer to the alert, which then holds nothing. An intake still waiting for its reader is not
/// ended by that, since a question the system asks, such as the camera's, also stops the
/// application being in front.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_read_is_let_go_of_when_the_application_stops_being_in_front() {
    use companion_tauri::pairing::take_in;

    let data = tempfile::tempdir().expect("a directory");
    let (device, _room) = quiet_device(data.path());
    let intake = StubIntake::holding("", true);
    let text = another_services_code();

    // An invitation held for the person goes.
    intake.will_read(&text);
    let view = take_in(&*intake, &device, Source::Camera).await;
    assert!(view.invitation.is_some(), "the invitation is held");
    device.suspend();
    assert!(device.view().invitation.is_none(), "it was let go of");
    assert!(
        device.start_held().is_err(),
        "nothing is waiting to be used"
    );

    // An intake that waits at the alert holds nothing, and what it read is let go of when the
    // application leaves the front, not when the alert is finally answered: the person's answer is
    // never sent here, and the intake still ends.
    let answer = intake.hold_the_alert();
    intake.will_read(&text);
    let (view, ()) = tokio::join!(
        tokio::time::timeout(WATCHDOG, take_in(&*intake, &device, Source::Camera)),
        async {
            tokio::time::timeout(WATCHDOG, async {
                while intake.asked.lock().expect("the record").is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the alert is raised");
            device.suspend();
        }
    );
    let view = view.expect("the intake ended without an answer to the alert");
    assert!(view.cancelled && view.invitation.is_none());
    assert!(device.view().invitation.is_none(), "nothing was restored");
    // A late answer to the alert changes nothing.
    let _ = answer.send(true);
    assert!(
        device.view().invitation.is_none(),
        "a late answer restored nothing"
    );

    // An intake still waiting for its reader goes on, and holds what the reader read.
    let before = intake.read_from.lock().expect("the record").len();
    let reading = intake.hold_the_read();
    let (view, ()) = tokio::join!(take_in(&*intake, &device, Source::Camera), async {
        tokio::time::timeout(WATCHDOG, async {
            while intake.read_from.lock().expect("the record").len() == before {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the reader is asked");
        device.suspend();
        reading
            .send(Ok(Scan::Text(zeroize::Zeroizing::new(text.clone()))))
            .expect("the intake waits");
    });
    assert!(
        view.invitation.is_some(),
        "the question the system asked did not end the scan"
    );
    device.stop().await.expect("the stop ends");
}

/// The page is told which sources this device reads a code from: a phone the camera and the picker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_is_told_where_this_device_reads_a_code_from() {
    use companion_platform::scan::Sources;
    use serde_json::json;

    let data = tempfile::tempdir().expect("a directory");
    let intake = StubIntake::holding("", false);
    intake.offering(Sources {
        camera: true,
        photo: true,
    });
    let companion = Companion::start(
        data.path(),
        support::parts(
            Arc::new(MemoryStore::new()),
            Arc::new(CountingRoom::default()),
        ),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        intake,
    );
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let view = companion
                .call("pairing_view", json!({}))
                .expect("the pairing screen's state");
            if view["sources"] == json!({ "camera": true, "photo": true }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the page is told what this device offers");
}

/// A ceremony whose kind a test changes after the application has started, as a phone's does when
/// the person sets up a face or a screen lock in Settings, or when the platform answers late.
struct ChangingCeremony {
    kind: Mutex<CeremonyKind>,
}

impl Ceremony for ChangingCeremony {
    fn kind(&self) -> CeremonyKind {
        *self.kind.lock().expect("the kind")
    }

    fn verify<'a>(&'a self, _reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        Box::pin(async { CeremonyOutcome::NotConfirmed })
    }
}

/// KR-REQ-10.52: a phone with no ceremony still lists what its host asks it to confirm, so it can say
/// that it cannot check and where to confirm instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_with_no_ceremony_still_lists_what_its_host_asks() {
    use serde_json::json;

    let host_owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&host_owner).await;
    let environment = host.environment_id;
    let mut client = host.client().await;

    let owner_data = tempfile::tempdir().expect("a directory");
    let owner_secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    kr_crypto::store::store_device_keys(&*owner_secrets, "device", &host_owner)
        .expect("the owner's keys are kept");
    let ceremony = Arc::new(ChangingCeremony {
        kind: Mutex::new(CeremonyKind::None),
    });
    let as_owner = Companion::start(
        owner_data.path(),
        support::parts(Arc::clone(&owner_secrets), Arc::new(host.room.clone())),
        ceremony,
        Arc::new(StubIntake::default()),
    );
    support::record_owned(&as_owner.device(), &host, "the test host");
    let challenge = calls::request(environment, &mut client, an_invitation())
        .await
        .expect("the local owner asks")
        .request;
    let request = as_owner
        .listed(|request| request["checkable"] == true)
        .await;
    assert_eq!(request["checkable"], true);
    // The phone can check nothing, so a review asks no one and signs nothing: the host's request
    // stays unanswered.
    assert_eq!(
        as_owner.call(
            "owner_confirmation_review",
            json!({ "request": { "reference": request["reference"] } })
        ),
        Ok(json!("no_ceremony"))
    );
    assert!(
        host.network()
            .pairing()
            .rows()
            .acceptance(challenge.confirmation_id)
            .expect("readable")
            .is_none(),
        "a phone that can check nothing answered the host's request"
    );
}

/// A ceremony the phone starts to offer after the application started reaches the page
/// without a request coming or going, so the button is named for it as soon as it is known.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_is_told_when_the_ceremony_this_phone_offers_changes() {
    let data = tempfile::tempdir().expect("a directory");
    let ceremony = Arc::new(ChangingCeremony {
        kind: Mutex::new(CeremonyKind::None),
    });
    let companion = Companion::start(
        data.path(),
        support::parts(
            Arc::new(MemoryStore::new()),
            Arc::new(CountingRoom::default()),
        ),
        ceremony.clone(),
        StubIntake::holding("", false),
    );
    *ceremony.kind.lock().expect("the kind") = CeremonyKind::FaceId;
    tokio::time::timeout(
        WATCHDOG,
        companion
            .told
            .text_where(|text| text.contains("\"ceremony\":\"face_id\"")),
    )
    .await
    .expect("the page is told which ceremony the phone offers");
}

/// The suite hears the ceremony the phone starts to offer when another emit holds the event
/// listeners at the moment the owner tells the page. The owner tells a change once, and nothing
/// after it makes another emit, so an event that waited for one would wait for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_suite_hears_the_ceremony_told_while_another_emit_holds_the_listeners() {
    let data = tempfile::tempdir().expect("a directory");
    let ceremony = Arc::new(ChangingCeremony {
        kind: Mutex::new(CeremonyKind::None),
    });
    let companion = Companion::start(
        data.path(),
        support::parts(
            Arc::new(MemoryStore::new()),
            Arc::new(CountingRoom::default()),
        ),
        ceremony.clone(),
        StubIntake::holding("", false),
    );
    let held = support::ListenersHeld::take(companion.app.handle());
    *ceremony.kind.lock().expect("the kind") = CeremonyKind::FaceId;
    tokio::time::timeout(
        WATCHDOG,
        companion
            .told
            .text_where(|text| text.contains("\"ceremony\":\"face_id\"")),
    )
    .await
    .expect("the owner's change reached the suite while the listeners were held");
    drop(held);
}

/// KR-REQ-10.32: this computer counts its tries with a code in its own data directory, under its
/// own secret store. Five charged attempts leave the sixth refused without a room being opened,
/// and a second instance over the same directory and store refuses it too. The same code through
/// another service is another budget, and opens a room. A code read from its invitation's text
/// shares the budget of the same code typed, and after a restart into another boot a code tried
/// once is spent rather than given a fresh window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_computer_counts_its_tries_in_its_own_budget() {
    const CODE: &str = "aB3x-Yz7-9Qw";
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room = Arc::new(CountingRoom::default());
    let first = device(
        data.path(),
        Arc::clone(&secrets),
        room.clone(),
        &Arc::new(Capture::default()),
    );
    for attempt in 1..=5 {
        first.start_code(CODE).expect("started");
        let ended = reached(&first, |_| false).await;
        let AttemptState::Ended { failure, .. } = ended else {
            panic!("the attempt ends");
        };
        assert_eq!(failure.kind, FailureKind::ServiceUnreachable, "{attempt}");
        assert_eq!(failure.tries_left, Some(5 - attempt), "{attempt}");
        first.stop().await.expect("the stop ends");
    }
    assert_eq!(room.opened(), 5);

    let refuses = |device: &Arc<Device>| {
        let device = Arc::clone(device);
        async move {
            device.start_code(CODE).expect("started");
            let AttemptState::Ended { failure, .. } = reached(&device, |_| false).await else {
                panic!("the attempt ends");
            };
            device.stop().await.expect("the stop ends");
            failure.kind
        }
    };
    assert_eq!(refuses(&first).await, FailureKind::DeviceTriesUsed);
    assert_eq!(room.opened(), 5, "the sixth opened no room");

    let second = device(
        data.path(),
        Arc::clone(&secrets),
        room.clone(),
        &Arc::new(Capture::default()),
    );
    assert_eq!(refuses(&second).await, FailureKind::DeviceTriesUsed);
    assert_eq!(
        room.opened(),
        5,
        "nor on a second instance over the same records"
    );

    second
        .set_origin("https://pair.example.org")
        .expect("another service");
    second.start_code(CODE).expect("started");
    let AttemptState::Ended { failure, .. } = reached(&second, |_| false).await else {
        panic!("the attempt ends");
    };
    assert_eq!(failure.kind, FailureKind::ServiceUnreachable);
    assert_eq!(
        room.opened(),
        6,
        "the same code at another service is another budget"
    );
    let origins: BTreeSet<String> = room
        .opened
        .lock()
        .expect("the record")
        .iter()
        .map(|(origin, _)| origin.as_str().to_owned())
        .collect();
    assert_eq!(origins.len(), 2);
    second.stop().await.expect("the stop ends");

    // Another code, typed once and then read from its invitation's text: one budget.
    const ANOTHER: &str = "Zx9k-Ab3-Cd4";
    let third = device(
        data.path(),
        Arc::clone(&secrets),
        room.clone(),
        &Arc::new(Capture::default()),
    );
    third
        .set_origin("https://reach.kala.to")
        .expect("the default service again");
    third.start_code(ANOTHER).expect("started");
    let AttemptState::Ended { failure, .. } = reached(&third, |_| false).await else {
        panic!("the attempt ends");
    };
    assert_eq!(failure.tries_left, Some(4));
    third.stop().await.expect("the stop ends");
    let text = QrPayload::Code(CodeQrPayload {
        rendezvous_origin: RendezvousOrigin::new("https://reach.kala.to").expect("an origin"),
        code: ShortCode::new(ANOTHER).expect("a code"),
    })
    .to_text()
    .expect("the invitation's text");
    let invitation = third.read(&text).expect("an invitation");
    let summary = third
        .hold_for(third.begin_intake(), invitation)
        .expect("the intake is the one under way");
    assert_eq!(summary.origin_host.as_deref(), Some("reach.kala.to"));
    third.start_held().expect("started");
    let AttemptState::Ended { failure, .. } = reached(&third, |_| false).await else {
        panic!("the attempt ends");
    };
    assert_eq!(
        failure.tries_left,
        Some(3),
        "the text's attempt was charged to the typed code's budget"
    );
    third.stop().await.expect("the stop ends");
    assert_eq!(room.opened(), 8);

    // After a restart into another boot, the code tried in the last one is spent.
    let another_boot = kr_protocol::identity::BootIdentity {
        value: kr_protocol::scalars::Bytes::new(vec![0xab; 16]),
        ..kr_ipc::identity::boot_identity().expect("this boot")
    };
    let rebooted = support::device_in_boot(
        data.path(),
        Arc::clone(&secrets),
        room.clone(),
        &Arc::new(Capture::default()),
        DeviceClock::of(&another_boot),
    );
    assert_eq!(refuses(&rebooted).await, FailureKind::DeviceTriesUsed);
    rebooted.start_code(ANOTHER).expect("started");
    let AttemptState::Ended { failure, .. } = reached(&rebooted, |_| false).await else {
        panic!("the attempt ends");
    };
    assert_eq!(
        failure.kind,
        FailureKind::DeviceTriesUsed,
        "a tombstone, not a fresh window"
    );
    assert_eq!(room.opened(), 8, "and no room was opened for either");
}

/// The longest a held change notice keeps a thread, so that a case which fails still ends.
const HOLD_LIMIT: Duration = Duration::from_secs(30);

/// The code the first attempt of a held device is started with. Its room refuses it.
const HELD_CODE: &str = "aB3x-Yz7-9Qw";

/// A room that refuses every open until it is told to serve, as a service that cannot be reached
/// does, and then hands every open to `inner`.
struct RefusingRoom {
    inner: Arc<dyn CandidateRoom>,
    refusing: AtomicBool,
}

impl RefusingRoom {
    fn serve(&self) {
        self.refusing.store(false, Ordering::SeqCst);
    }
}

impl CandidateRoom for RefusingRoom {
    fn open<'a>(
        &'a self,
        origin: &'a RendezvousOrigin,
        locator: &'a Locator,
    ) -> BoxFuture<'a, Result<RoomSocket, RoomError>> {
        if !self.refusing.load(Ordering::SeqCst) {
            return self.inner.open(origin, locator);
        }
        Box::pin(async move {
            Err(RoomError::Unreachable {
                origin: origin.as_str().to_owned(),
                reason: "a test room that serves nothing".to_owned(),
            })
        })
    }
}

#[derive(Default)]
struct Hold {
    armed: bool,
    waiting: usize,
    let_go: bool,
}

/// The change notice of a device whose first attempt is held. While it is armed, a caller waits in
/// it until the test lets it go. The task that runs an attempt makes the notice in its own poll
/// once the attempt has ended, as a call into the platform that cannot be interrupted does, so an
/// abort of that task meanwhile cannot end it: the task is still running. The waiting holds no
/// lock: it is on a condition.
struct HeldNotice {
    hold: Mutex<Hold>,
    released: Condvar,
}

impl HeldNotice {
    fn armed() -> Arc<Self> {
        Arc::new(Self {
            hold: Mutex::new(Hold {
                armed: true,
                ..Hold::default()
            }),
            released: Condvar::new(),
        })
    }

    /// The device's change notice.
    fn notice(&self) {
        let mut hold = self.hold.lock().expect("the hold");
        if !hold.armed {
            return;
        }
        hold.waiting += 1;
        let (hold, _) = self
            .released
            .wait_timeout_while(hold, HOLD_LIMIT, |hold| !hold.let_go)
            .expect("the hold");
        drop(hold);
    }

    /// How many callers wait in the notice.
    fn waiting(&self) -> usize {
        self.hold.lock().expect("the hold").waiting
    }

    /// From now on a notice returns at once; those that wait go on waiting.
    fn disarm(&self) {
        self.hold.lock().expect("the hold").armed = false;
    }

    fn let_go(&self) {
        self.hold.lock().expect("the hold").let_go = true;
        self.released.notify_all();
    }
}

/// Lets a held notice go when it is dropped, so that a case which fails frees the thread it held.
struct LetGo(Arc<HeldNotice>);

impl Drop for LetGo {
    fn drop(&mut self) {
        self.0.let_go();
    }
}

/// A device on `room` whose change notice is `notice`. Its page watcher is not started, so only
/// what a case runs calls the notice.
fn noticed_device(
    data: &std::path::Path,
    room: Arc<dyn CandidateRoom>,
    notice: &Arc<HeldNotice>,
) -> Arc<Device> {
    Device::with(
        data,
        Parts {
            secrets: Arc::new(MemoryStore::new()),
            name: DeviceName::new("a test computer").expect("a name"),
            room,
            bind: Some(loopback()),
            clock: Arc::new(DeviceClock::current().expect("a clock")),
            link: None,
            managed: None,
            leases: None,
        },
        {
            let notice = Arc::clone(notice);
            move || notice.notice()
        },
    )
    .expect("the device opens")
}

/// A device whose first attempt has ended, and whose task is still running because it waits in
/// the change notice that it makes last; with that notice and the guard that lets it go. Every
/// room that the device opens later goes to `inner`. The device's page watcher is not started, so
/// the task of the attempt is the only caller of the notice.
async fn held_attempt(
    data: &std::path::Path,
    inner: Arc<dyn CandidateRoom>,
) -> (Arc<Device>, Arc<HeldNotice>, LetGo) {
    let notice = HeldNotice::armed();
    let guard = LetGo(Arc::clone(&notice));
    let room = Arc::new(RefusingRoom {
        inner,
        refusing: AtomicBool::new(true),
    });
    let device = noticed_device(data, room.clone(), &notice);
    device.start_code(HELD_CODE).expect("started");
    tokio::time::timeout(WATCHDOG, async {
        while notice.waiting() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the attempt ends and its task reaches the change notice");
    notice.disarm();
    room.serve();
    (device, notice, guard)
}

/// Waits until the device's attempt is waiting for its owner, within the watchdog. An attempt
/// that ended is not taken for the answer: the first attempt of a held device has ended, and its
/// state stands until the next attempt sets its own.
async fn becomes_awaiting(device: &Device) -> AttemptState {
    let mut last = None;
    let waited = tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = device.view().state;
            if awaiting(&state) {
                return state;
            }
            last = Some(state);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    waited.unwrap_or_else(|_| panic!("the attempt waits for its owner; it was left in {last:?}"))
}

/// What a stop answers.
type Answer = std::result::Result<(), CommandError>;

/// A stop that a case has set going on the test runtime.
type Stop = tokio::task::JoinHandle<Answer>;

/// The words of a refusal that says the attempt a stop is ending has not ended yet.
const NOT_ENDED: &str = "has not ended yet";

/// A code for a start that a case expects to be refused or to find no host for.
const ANOTHER_CODE: &str = "Zx9k-Ab3-Cd4";

/// How long a case waits for a stop that has nothing left to wait for. A stop that has not
/// answered by then has not done its work.
const STOP_CASE: Duration = Duration::from_secs(30);

/// A pause that gives a stop that does wrong time to act. A case never asserts on how long
/// something took: after the pause it asserts what the stop has not done yet, while the thing it
/// waits for is still held.
const SETTLE: Duration = Duration::from_secs(2);

/// How long a case waits for its turn at the product's workers. The cases ahead of it each end at
/// bounds of their own, so this is a limit for a hang, never a measure of a case.
const HOLDING_WAIT: Duration = Duration::from_secs(10 * WATCHDOG.as_secs());

/// Taken first by every case that holds one of the product's workers, so that two such cases do
/// not take the workers of the product's one runtime from each other.
static HOLDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn holding() -> tokio::sync::MutexGuard<'static, ()> {
    tokio::time::timeout(HOLDING_WAIT, HOLDING.lock())
        .await
        .expect("the cases that hold the product's workers end in turn")
}

/// Checks that the product's runtime has a worker left for the device when a case holds one.
fn workers() {
    let workers = tauri::async_runtime::handle()
        .inner()
        .metrics()
        .num_workers();
    assert!(
        workers >= 2,
        "the product's runtime has {workers} worker; a case that holds one needs a second"
    );
}

/// A stop of `device`, set going on the test runtime. Its first poll has run when this returns, so
/// the stop has done whatever its first step does; a case then asserts, in its own body, whether it
/// has answered. A future that is dropped before its first poll does nothing, so a case that aborts
/// a stop aborts one that has run.
fn waiting(device: &Arc<Device>) -> Stop {
    let device = Arc::clone(device);
    let mut stop: Pin<Box<dyn Future<Output = Answer> + Send>> =
        Box::pin(async move { device.stop().await });
    match stop.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(answer) => tokio::spawn(async move { answer }),
        Poll::Pending => tokio::spawn(stop),
    }
}

/// Drives a stop to its answer, within the watchdog.
async fn ended(stop: &mut Stop) -> Answer {
    tokio::time::timeout(WATCHDOG, stop)
        .await
        .expect("the stop answers once what it waits for is let go")
        .expect("the stop's task ran to its end")
}

/// The answer of a stop that has nothing left to wait for, within the case's bound.
async fn stopped(device: &Arc<Device>) -> Answer {
    tokio::time::timeout(STOP_CASE, device.stop())
        .await
        .expect("the stop answers within the case's bound")
}

/// The answer of a stop, or `None` when it had not answered within the case's bound. The case
/// asserts which.
async fn answered(device: &Arc<Device>) -> Option<Answer> {
    tokio::time::timeout(STOP_CASE, device.stop()).await.ok()
}

/// Waits until a start no longer finds an owner ending an attempt: the refusal of a held
/// invitation's start no longer says that the attempt has not ended yet. No invitation is held, so
/// the start admits nothing.
async fn released(device: &Arc<Device>) {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let refusal = device
                .start_held()
                .expect_err("no invitation is held, so nothing starts");
            if !refusal.message.contains(NOT_ENDED) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the mark of the stop is released");
}

/// Waits until a start with `code` is admitted: after a stop has answered, a start is not refused
/// for long. It never stops the device again.
async fn settled(device: &Arc<Device>, code: &str) {
    tokio::time::timeout(WATCHDOG, async {
        while device.start_code(code).is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a start is admitted once the attempt has ended");
}

/// The words with which a start with `code`, the start of a held invitation and a change of the
/// service are refused, in that order, and "admitted" for one that is not refused.
fn start_words(device: &Arc<Device>, code: &str) -> [String; 3] {
    let words = |result: std::result::Result<(), CommandError>| {
        result
            .err()
            .map_or_else(|| "admitted".to_owned(), |refusal| refusal.message)
    };
    [
        words(device.start_code(code)),
        words(device.start_held()),
        words(device.set_origin("https://pair.example.org").map(|_| ())),
    ]
}

/// A device whose attempt waits for its owner with its file stored, against a host in this
/// process.
struct Real {
    device: Arc<Device>,
    /// The device's keys, so that a launch after it is the same device.
    secrets: Arc<MemoryStore>,
    code: String,
    invited: PairInviteResult,
    environment: EnvironmentId,
    client: kr_ipc::client::LocalClient,
    keys: DeviceKeys,
    _host: Host,
}

async fn real_attempt(data: &std::path::Path) -> Real {
    let keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&keys).await;
    let mut client = host.client().await;
    let invited = invite_code(
        host.environment_id,
        &mut client,
        &Signer::OwnerDevice(&keys),
    )
    .await;
    let InviteEntry::Code { code, .. } = &invited.entry else {
        panic!("a code invitation");
    };
    let code = code.as_str().to_owned();
    let secrets = Arc::new(MemoryStore::new());
    let device = device(
        data,
        secrets.clone(),
        Arc::new(host.room.clone()),
        &Arc::new(Capture::default()),
    );
    device.start_code(&code).expect("started");
    // The state is first shown with no expiry; the attempt records the expiry a moment later.
    let state = reached(&device, |state| {
        matches!(
            state,
            AttemptState::AwaitingApproval {
                expires_at_ms: Some(_),
                ..
            }
        )
    })
    .await;
    assert!(
        matches!(
            state,
            AttemptState::AwaitingApproval {
                expires_at_ms: Some(_),
                ..
            }
        ),
        "{state:?}"
    );
    assert!(
        matches!(
            device.pairing().hosts.waiting_attempt(),
            Ok(Some(each)) if each.invitation_id == invited.invitation_id
        ),
        "the attempt waits for its owner with its file stored"
    );
    Real {
        device,
        secrets,
        code,
        invited,
        environment: host.environment_id,
        client,
        keys,
        _host: host,
    }
}

/// A device whose attempt waits for its owner with its file stored, and whose task, once the owner
/// has confirmed the candidate, stands in a write of that file before it takes the records' writer
/// lock. The task holds one worker of the product's runtime in a call that an abort cannot end.
async fn stored_attempt(data: &std::path::Path) -> (Real, kr_client::pairing::paired::Held) {
    let mut real = real_attempt(data).await;
    let held = real.device.pairing().hosts.hold_before_attempt_write();
    calls::confirm_candidate(
        real.environment,
        &mut real.client,
        real.invited.invitation_id,
        &Signer::OwnerDevice(&real.keys),
    )
    .await
    .expect("the owner confirms the candidate");
    assert!(
        tokio::task::block_in_place(|| held.wait_reached(WATCHDOG)),
        "the attempt's task reaches its write of the stored file"
    );
    (real, held)
}

/// What a thread of the test runtime's pool does with the records' writer lock held: no worker of
/// the product's runtime is held.
type Locker = tokio::task::JoinHandle<Option<std::io::Result<()>>>;

/// Holds the records' writer lock from a thread of the test runtime's pool until the hold is
/// released.
async fn records_locked(device: &Arc<Device>) -> (kr_client::pairing::paired::Held, Locker) {
    let pairing = Arc::clone(device.pairing());
    let held = pairing.hosts.hold_act_if();
    let locker = tokio::task::spawn_blocking(move || pairing.hosts.act_if(|_| true, || Ok(())));
    assert!(
        tokio::task::block_in_place(|| held.wait_reached(WATCHDOG)),
        "the lock holder reaches its hold"
    );
    (held, locker)
}

/// The next launch of this computer: a second device on the same data folder with the first one's
/// keys, whose dials a control counts. It starts as a launch starts a device.
fn relaunched(data: &std::path::Path, real: &Real) -> (Arc<Device>, Arc<support::LinkControl>) {
    let control = support::LinkControl::new();
    let mut parts = support::parts(real.secrets.clone(), Arc::new(CountingRoom::default()));
    support::govern(&mut parts, &control);
    let device = support::device_on(data, parts, &Arc::new(Capture::default()));
    (device, control)
}

/// Waits until the device has dialled a host, within the watchdog.
async fn dials(control: &support::LinkControl) {
    tokio::time::timeout(WATCHDOG, async {
        while control.dialled() + control.asked() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the device dials its host");
}

/// Asserts what a launch that ends a marked stop leaves besides the file, which each case asserts
/// in its own body: the screen at its start and no dial to any host.
fn assert_ended_without_connecting(second: &Device, control: &support::LinkControl) {
    let state = second.view().state;
    assert!(
        matches!(state, AttemptState::Idle),
        "the launch took nothing up: {state:?}"
    );
    assert_eq!(
        control.dialled() + control.asked(),
        0,
        "the launch connected to nothing"
    );
}

/// A stop's mark holds after the application restarts while the aborted task still waits: the
/// next launch ends the stop by clearing the marked file, shows nothing, connects to nothing, and
/// the task's late answer, once it goes on, records no pairing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_after_the_stops_mark_ends_the_stop_and_connects_to_nothing() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut stop = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(
        !stop.is_finished(),
        "the stop waits for the task it aborted"
    );
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the stop marked the attempt before it waited for the task"
    );

    let (second, control) = relaunched(data.path(), &real);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the launch removed the marked file"
    );
    assert_ended_without_connecting(&second, &control);

    held.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        device.pairing().hosts.list().expect("readable").is_empty(),
        "the late answer of the stopped attempt recorded no pairing"
    );
}

/// The control of the case above: with no stop, a launch takes the unmarked attempt up and dials
/// its host, which is what the counter shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_with_no_stop_takes_the_unmarked_attempt_up_and_dials_its_host() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;

    let (second, control) = relaunched(data.path(), &real);
    let state = reached(&second, |state| !matches!(state, AttemptState::Idle)).await;
    assert!(
        !matches!(state, AttemptState::Idle | AttemptState::Ended { .. }),
        "the launch took the attempt up: {state:?}"
    );
    dials(&control).await;
    stopped(&second)
        .await
        .expect("the stop ends the resumed attempt");
    stopped(&real.device)
        .await
        .expect("the stop ends the first attempt");
}

/// The record of the host that `pending` answers, as a pairing that the host committed before the
/// attempt was stopped leaves it: it names the attempt's host and endpoint, so a launch that takes
/// the attempt up connects to it as a paired host.
fn recorded_before(pending: &PendingAttempt) -> PairedHost {
    PairedHost {
        host_device_id: pending.host_device_id,
        host_key_revision: pending.host_key_revision,
        host_keys: pending.host_keys,
        host_endpoint_id: pending.host_endpoint_id,
        network_config: pending.network_config.clone(),
        device_id: DeviceId::new(Uuid::from_bytes([7; 16])),
        grant_id: GrantId::new(Uuid::from_bytes([8; 16])),
        proposed_grant: pending.proposed_grant.clone(),
        name: None,
        paired_at_ms: 1,
        device_key_revision: DeviceKeyRevision::new(1),
    }
}

/// A launch that ends a marked stop keeps a pairing recorded before the mark: the record is the
/// pairing's, the stop ended only the attempt, and the launch does not ask the paired host for a
/// connection, as it would to take the attempt up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_after_the_stops_mark_keeps_a_pairing_recorded_before_it() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let hosts = &real.device.pairing().hosts;
    let Ok(Some(pending)) = hosts.waiting_attempt() else {
        panic!("the attempt waits for its owner");
    };
    hosts
        .record(recorded_before(&pending))
        .expect("the host is recorded");
    assert!(
        matches!(hosts.mark_stopped(), StopOutcome::Marked(_)),
        "the attempt is marked"
    );

    let (second, control) = relaunched(data.path(), &real);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(hosts.waiting_attempt(), Ok(None)),
        "the launch removed the marked file"
    );
    assert_eq!(control.dialled(), 0, "the launch dialled no host");
    assert_eq!(
        control.asked(),
        0,
        "the launch asked the paired host for no connection"
    );
    assert!(
        matches!(second.view().state, AttemptState::Idle),
        "the launch took nothing up"
    );
    let recorded = hosts.list().expect("readable");
    assert_eq!(recorded.len(), 1, "the record stays");
    assert_eq!(recorded[0].host_device_id, pending.host_device_id);
    stopped(&real.device)
        .await
        .expect("the stop ends the first attempt");
}

/// The control of the case above: the same record with an unmarked file, and the launch takes the
/// attempt up through the branch that asks the paired host for a connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_with_no_stop_asks_the_host_recorded_before_the_attempt_was_kept() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let hosts = &real.device.pairing().hosts;
    let Ok(Some(pending)) = hosts.waiting_attempt() else {
        panic!("the attempt waits for its owner");
    };
    hosts
        .record(recorded_before(&pending))
        .expect("the host is recorded");

    let (second, control) = relaunched(data.path(), &real);
    tokio::time::timeout(WATCHDOG, async {
        while control.asked() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the launch asks the paired host for a connection");
    assert!(control.asked() >= 1, "the launch asked the paired host");
    stopped(&second)
        .await
        .expect("the stop ends the resumed attempt");
    stopped(&real.device)
        .await
        .expect("the stop ends the first attempt");
}

/// A stop whose clear the store refused leaves the file marked, so the next launch ends it and
/// does not take the attempt up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_after_a_refused_clear_ends_the_marked_stop() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;

    let fault = device.pairing().hosts.fail_attempt_removal();
    let refusal = stopped(device)
        .await
        .expect_err("a stop that could not clear the file says so");
    assert!(
        refusal.message.contains("a test made this removal fail"),
        "{}",
        refusal.message
    );
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the file that stayed is marked"
    );

    let (second, control) = relaunched(data.path(), &real);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the launch removed the marked file"
    );
    assert_ended_without_connecting(&second, &control);
    drop(fault);
}

/// The same after a clear that panicked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_after_a_clear_that_panicked_ends_the_marked_stop() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;

    let fault = device.pairing().hosts.panic_attempt_removal();
    stopped(device)
        .await
        .expect_err("a stop whose clear panicked says so");
    drop(fault);
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the file that stayed is marked"
    );

    let (second, control) = relaunched(data.path(), &real);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the launch removed the marked file"
    );
    assert_ended_without_connecting(&second, &control);
}

/// A late answer of a stopped attempt records nothing: its first write meets the mark, the owner
/// clears the file, and the screen is back at its start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_answer_of_a_stopped_attempt_records_no_pairing() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut stop = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the stop marked the attempt"
    );

    held.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        device.pairing().hosts.list().expect("readable").is_empty(),
        "the late answer recorded no pairing"
    );
    assert!(matches!(device.pairing().hosts.waiting_attempt(), Ok(None)));
    assert!(matches!(device.view().state, AttemptState::Idle));
}

/// A marked file that stands in the folder before the device is made, as one that a process end
/// between the mark and the clear leaves, is ended at the launch, and a start is admitted after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_finds_a_marked_file_and_ends_it_without_connecting() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    assert!(
        matches!(
            real.device.pairing().hosts.mark_stopped(),
            StopOutcome::Marked(_)
        ),
        "the attempt is marked"
    );
    assert!(matches!(
        real.device.pairing().hosts.resumable_attempt(),
        Resumable::Stopped
    ));

    let (second, control) = relaunched(data.path(), &real);
    released(&second).await;
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(real.device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the launch removed the marked file"
    );
    assert_ended_without_connecting(&second, &control);
    stopped(&real.device)
        .await
        .expect("the stop ends the first attempt");
}

/// The owner's final clear is the clear of the attempt that its second call named: a newer attempt
/// that another instance stored in its place, between that call's mark and the clear, keeps its
/// file. The case holds the second call after its mark, as the stop reads the file again once the
/// attempt's task has ended; a newer attempt stored before that call is the one the call names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owners_clear_leaves_a_newer_attempts_file() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut stop = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the stop marked the attempt"
    );
    let Ok(Some(stopped_attempt)) = device.pairing().hosts.waiting_attempt() else {
        panic!("the marked attempt reads");
    };
    let mut newer = stopped_attempt.clone();
    newer.invitation_id = InvitationId::new(Uuid::from_bytes([9; 16]));

    // The attempt's task ends when the hold is let go, and the stop's second call reads the file
    // then: the newer attempt takes the file once that call has made its mark.
    let second = device.pairing().hosts.hold_after_stop_mark();
    held.release();
    assert!(
        tokio::task::block_in_place(|| second.wait_reached(WATCHDOG)),
        "the second call made its mark and let the records' lock go"
    );
    PairedHosts::open(device.pairing().hosts.directory())
        .expect("another instance")
        .keep_attempt(&newer)
        .expect("a newer attempt of the same host takes the file");
    second.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        matches!(
            device.pairing().hosts.waiting_attempt(),
            Ok(Some(each)) if each.invitation_id == newer.invitation_id
        ),
        "the owner's clear left the newer attempt's file"
    );
}

/// The boundary of the mark: a stop whose owner has not yet made its mark protects nothing, so a
/// launch in that time takes the attempt up and dials its host. When the owner goes on it marks and
/// clears the file, and the stop answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_before_the_owner_has_marked_takes_the_attempt_up() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;
    let before = device.pairing().hosts.hold_before_stop_mark();

    let mut stop = waiting(device);
    assert!(
        tokio::task::block_in_place(|| before.wait_reached(WATCHDOG)),
        "the owner reached its mark"
    );
    let (second, control) = relaunched(data.path(), &real);
    let state = reached(&second, |state| !matches!(state, AttemptState::Idle)).await;
    assert!(
        !matches!(state, AttemptState::Idle | AttemptState::Ended { .. }),
        "a stop that has not marked leaves the attempt to the next launch: {state:?}"
    );
    dials(&control).await;

    before.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
    stopped(&second)
        .await
        .expect("the stop ends the attempt the launch took up");
}

/// A mark that the store refuses, before it writes or at the flush after it, does not hold the
/// stop back: the owner goes on and clears the file. Where the removal can be flushed the stop
/// answers `Ok`; where no flush works the removal is not proved, and the stop answers a failure
/// all the same, with the file cleared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_mark_is_refused_still_ends_the_attempt_and_clears_the_file() {
    for refused_flush in [false, true] {
        let data = tempfile::tempdir().expect("a directory");
        let real = real_attempt(data.path()).await;
        let device = &real.device;
        let hosts = &device.pairing().hosts;
        let _refused_mark = (!refused_flush).then(|| hosts.fail_attempt_mark());
        let _refused_flush =
            refused_flush.then(|| kr_flush::testing::refuse_flushes_of(hosts.directory()));

        let answer = stopped(device).await;
        if refused_flush {
            assert!(
                answer.is_err(),
                "a removal that no flush proves is not an `Ok` stop: {answer:?}"
            );
        } else {
            assert_eq!(answer, Ok(()), "a refused mark");
        }
        assert!(
            matches!(hosts.waiting_attempt(), Ok(None)),
            "the owner cleared the file, a refused flush: {refused_flush}"
        );
        assert!(matches!(device.view().state, AttemptState::Idle));
    }
}

/// A stop that no mark protects is not proved only where its clear removed the file and the proof
/// of that failed: the forget that orders the attempt's end does not go on over it, and the file is
/// gone. Where the removal did not run, the stop is refused with the error that it was, the file
/// stands, and the forget goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_stops_at_a_removal_that_ran_and_is_not_proved_and_not_at_one_that_did_not_run() {
    for removal_ran in [false, true] {
        let data = tempfile::tempdir().expect("a directory");
        let real = real_attempt(data.path()).await;
        let device = &real.device;
        let hosts = &device.pairing().hosts;
        let _refused_mark = (!removal_ran).then(|| hosts.fail_attempt_mark());
        let _refused_removal = (!removal_ran).then(|| hosts.fail_attempt_removal());
        let _refused_flush =
            removal_ran.then(|| kr_flush::testing::refuse_flushes_of(hosts.directory()));

        let order = tokio::time::timeout(STOP_CASE, device.order_forget())
            .await
            .expect("the order answers within the case's bound");
        if removal_ran {
            assert!(
                order.is_err(),
                "a removal that ran and is not proved holds the forget back"
            );
            assert!(
                matches!(hosts.waiting_attempt(), Ok(None)),
                "the file is gone"
            );
        } else {
            assert!(
                order.is_ok(),
                "a removal that did not run is the error it was, and the forget goes on"
            );
            assert!(
                matches!(hosts.waiting_attempt(), Ok(Some(_))),
                "the file stands, as the removal left it"
            );
        }
    }
}

/// A stop is protected by the answer of its second call: where the second call proves the mark made
/// (though the first was refused), and where it cannot prove it for the attempt that the first call
/// proved marked. A removal that ran and whose proof failed is then the error it was, and the
/// forget that orders the attempt's end goes on and the file is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_is_protected_by_its_second_mark_and_by_the_first_for_the_same_attempt() {
    workers();
    for first_mark_refused in [true, false] {
        let data = tempfile::tempdir().expect("a directory");
        let real = real_attempt(data.path()).await;
        let hosts = &real.device.pairing().hosts;
        if first_mark_refused {
            hosts.fail_next_attempt_mark();
        }
        let first = hosts.hold_after_stop_mark();
        let forgetting = tokio::spawn({
            let device = Arc::clone(&real.device);
            async move { device.order_forget().await.is_ok() }
        });
        assert!(
            tokio::task::block_in_place(|| first.wait_reached(WATCHDOG)),
            "the first call made its mark, or was refused it, and let the records' lock go"
        );
        let _refused_flush = if first_mark_refused {
            // The second call makes its mark; only the clear's proof is refused after it.
            let second = hosts.hold_after_stop_mark();
            first.release();
            assert!(
                tokio::task::block_in_place(|| second.wait_reached(WATCHDOG)),
                "the second call made its mark and let the records' lock go"
            );
            let refused = hosts.fail_folder_flush();
            second.release();
            refused
        } else {
            // The first call proved the mark: the second cannot prove it again.
            let refused = hosts.fail_folder_flush();
            first.release();
            refused
        };

        let went_on = tokio::time::timeout(STOP_CASE, forgetting)
            .await
            .expect("the order answers within the case's bound")
            .expect("the order ran");
        assert!(
            went_on,
            "first mark refused: {first_mark_refused}: a stop that the second call or the first mark protects does not hold the forget back"
        );
        assert!(
            matches!(hosts.waiting_attempt(), Ok(None)),
            "first mark refused: {first_mark_refused}: the file is gone"
        );
    }
}

/// A start of the device again, while an attempt runs over a file that is marked, ends nothing:
/// the attempt is a command's that came between the device's publication and its start, and the
/// creation of its file replaces the mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_start_does_not_end_an_attempt_that_runs_over_a_marked_file() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;
    assert!(
        matches!(
            device.pairing().hosts.mark_stopped(),
            StopOutcome::Marked(_)
        ),
        "the attempt is marked"
    );

    device.start();
    tokio::time::sleep(SETTLE).await;
    let state = device.view().state;
    assert!(awaiting(&state), "the running attempt goes on: {state:?}");
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(Some(_))),
        "its file stands"
    );
    stopped(device).await.expect("the stop ends the attempt");
}

/// The same when the attempt that the command started has already ended: its task is finished, but
/// it is still the command's, and a launch that read a marked file before the command started it
/// ends nothing. The file that the attempt left stands, and the screen stays at the attempt's end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_start_does_not_end_a_marked_file_over_a_finished_attempt() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let Ok(Some(pending)) = real.device.pairing().hosts.waiting_attempt() else {
        panic!("the attempt waits for its owner");
    };
    stopped(&real.device).await.expect("the first attempt ends");

    let (second, _control) = relaunched(data.path(), &real);
    second
        .start_code(ANOTHER_CODE)
        .expect("a command starts an attempt");
    let AttemptState::Ended { .. } = reached(&second, |_| false).await else {
        panic!("the attempt ends");
    };
    tokio::time::sleep(SETTLE).await;
    let hosts = &second.pairing().hosts;
    hosts
        .keep_attempt(&pending)
        .expect("the file of an earlier run is kept");
    assert!(
        matches!(hosts.mark_stopped(), StopOutcome::Marked(_)),
        "and marked as stopped"
    );
    assert!(matches!(hosts.resumable_attempt(), Resumable::Stopped));

    second.start();
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(hosts.resumable_attempt(), Resumable::Stopped),
        "the launch ended nothing: its file stands"
    );
    let state = second.view().state;
    assert!(
        matches!(state, AttemptState::Ended { .. }),
        "the screen stays at the end of the attempt: {state:?}"
    );
}

/// A start of the device again, while the owner of a stop waits for the aborted task over the
/// marked file, ends nothing: a second owner would clear the file and release the hold on starts
/// before the task had ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_start_does_not_end_a_stop_that_waits_for_its_task() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut stop = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the stop marked the attempt"
    );

    device.start();
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Stopped
        ),
        "the second start left the marked file to the owner that waits"
    );
    let refusal = device
        .start_held()
        .expect_err("no invitation is held, so nothing starts");
    assert!(
        refusal.message.contains(NOT_ENDED),
        "the hold on starts stands while the task has not ended: {}",
        refusal.message
    );

    held.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
}

/// A stop waits for the task that it aborted, and an attempt started in that time is the new
/// attempt's own: when the stop ends, that attempt's stored file and its state are whole. Which
/// way the start meets the stop is not the case's to say. A start that is admitted must keep what
/// it stored; a start that is refused is made again once the stop has ended and must keep it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attempt_started_while_a_stop_waits_keeps_its_file_and_state() {
    let _holding = holding().await;
    workers();
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(host.environment_id, &mut client, &owner).await;
    let InviteEntry::Code { code, .. } = &invited.entry else {
        panic!("a code invitation");
    };
    let code = code.as_str().to_owned();
    let data = tempfile::tempdir().expect("a directory");
    let (device, notice, _let_go) = held_attempt(data.path(), Arc::new(host.room.clone())).await;

    let mut stop = waiting(&device);
    let in_the_window = device.start_code(&code);
    if in_the_window.is_ok() {
        // The new attempt stores its file while the stop still waits.
        let state = becomes_awaiting(&device).await;
        assert!(awaiting(&state), "{state:?}");
    }
    notice.let_go();
    assert_eq!(ended(&mut stop).await, Ok(()));
    if in_the_window.is_err() {
        assert!(
            device.start_code(&code).is_ok(),
            "a start after the stop is admitted"
        );
        let state = becomes_awaiting(&device).await;
        assert!(awaiting(&state), "{state:?}");
    }

    let stored = device.pairing().hosts.waiting_attempt();
    let file_whole =
        matches!(&stored, Ok(Some(each)) if each.invitation_id == invited.invitation_id);
    let state = device.view().state;
    assert!(
        file_whole && awaiting(&state),
        "after the stop ended, the new attempt's file is whole: {file_whole}; its state: {state:?}"
    );
    stopped(&device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A stop does not answer while the attempt's task is still in a write that an abort cannot end,
/// and leaves to its owner everything that follows: the stored file stands, the screen keeps the
/// attempt, and a start or a change of the service is refused in the stop's own words. When the
/// write ends, the owner clears the file, resets the state and releases the mark, and the stop
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_waits_for_the_attempts_end_and_leaves_the_attempt_to_its_owner() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut stop = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(
        !stop.is_finished(),
        "the stop waits for the task it aborted"
    );
    assert!(
        matches!(
            device.pairing().hosts.waiting_attempt(),
            Ok(Some(each)) if each.invitation_id == real.invited.invitation_id
        ),
        "the file stands while the task is in its write"
    );
    assert!(
        !matches!(device.view().state, AttemptState::Idle),
        "the screen keeps the attempt while it has not ended"
    );
    for words in start_words(device, &real.code) {
        assert!(words.contains(NOT_ENDED), "{words}");
        assert!(!words.contains("already running"), "{words}");
    }

    held.release();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the owner cleared the stored attempt"
    );
    assert!(
        matches!(device.view().state, AttemptState::Idle),
        "the owner reset the state"
    );
    settled(device, &real.code).await;
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A stop whose caller gives up its wait changes nothing: the owner still waits for the aborted
/// task, a start stays refused, and when the task ends the owner clears the file, resets the
/// state and releases the mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_dropped_in_the_middle_of_its_wait_still_ends_the_attempt_and_cleans_up() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let stop = waiting(device);
    stop.abort();
    let _ = stop.await;
    tokio::time::sleep(SETTLE).await;
    assert!(
        matches!(
            device.pairing().hosts.waiting_attempt(),
            Ok(Some(each)) if each.invitation_id == real.invited.invitation_id
        ),
        "the file stands after the caller gave up its wait"
    );
    assert!(
        !matches!(device.view().state, AttemptState::Idle),
        "the screen keeps the attempt while it has not ended"
    );
    for words in start_words(device, &real.code) {
        assert!(words.contains(NOT_ENDED), "{words}");
    }

    held.release();
    released(device).await;
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the owner cleared the stored attempt"
    );
    assert!(
        matches!(device.view().state, AttemptState::Idle),
        "the owner reset the state"
    );
    settled(device, &real.code).await;
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A second stop joins the owner of the first: it does not answer before the attempt has ended,
/// and both answer with the owner's outcome.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_stop_joins_the_owner_and_answers_with_it() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (real, held) = stored_attempt(data.path()).await;
    let device = &real.device;

    let mut first = waiting(device);
    let mut second = waiting(device);
    tokio::time::sleep(SETTLE).await;
    assert!(!first.is_finished(), "the first stop waits");
    assert!(
        !second.is_finished(),
        "the second stop waits for the owner too"
    );
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(Some(_))),
        "the file stands while neither has answered"
    );

    held.release();
    assert_eq!(ended(&mut first).await, Ok(()));
    assert_eq!(ended(&mut second).await, Ok(()));
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the owner cleared the stored attempt"
    );
    assert!(
        matches!(device.view().state, AttemptState::Idle),
        "the owner reset the state"
    );
    settled(device, &real.code).await;
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A start pressed while a stop waits for the aborted attempt is refused in the stop's own words,
/// as the start of a held invitation and the change of the service are, and nothing of it runs.
/// Once the stop has ended, a start is admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_pressed_while_a_stop_waits_is_refused_with_the_stops_words() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (device, notice, _let_go) =
        held_attempt(data.path(), Arc::new(CountingRoom::default())).await;
    let mut stop = waiting(&device);

    let refusal = device
        .start_code(ANOTHER_CODE)
        .expect_err("a start during a stop is refused");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    let refusal = device
        .start_held()
        .expect_err("a held invitation is not started during a stop");
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    let refusal = device
        .set_origin("https://pair.example.org")
        .expect_err("the service does not change during a stop");
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);

    notice.let_go();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        device.set_origin("https://pair.example.org").is_ok(),
        "the service changes once the stop has ended"
    );
    assert!(
        device.start_code(ANOTHER_CODE).is_ok(),
        "a start after the stop is admitted"
    );
    stopped(&device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// The owner's clear waits for the records' writer lock, which another holder takes once the owner
/// has made its mark: the stop does not answer, and a start stays refused until the clear has
/// returned. Here the device has no attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clear_that_waits_on_the_records_lock_keeps_starts_refused() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (device, _room) = quiet_device(data.path());
    let marked = device.pairing().hosts.hold_after_stop_mark();

    let mut stop = waiting(&device);
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(WATCHDOG)),
        "the owner made its mark and let the records' lock go"
    );
    let (held, locker) = records_locked(&device).await;
    marked.release();
    tokio::time::sleep(SETTLE).await;
    assert!(!stop.is_finished(), "the stop waits for the owner's clear");
    let refusal = device
        .start_code(ANOTHER_CODE)
        .expect_err("a start is refused while the clear waits");
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);

    held.release();
    locker.await.expect("the lock holder ended");
    assert_eq!(ended(&mut stop).await, Ok(()));
    settled(&device, ANOTHER_CODE).await;
    stopped(&device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// The same after an attempt that has ended: its task is gone, its file stands marked, and the
/// clear that removes it waits for the writer lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clear_that_waits_on_the_records_lock_keeps_starts_refused_after_an_attempt_ended() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;
    let marked = device.pairing().hosts.hold_after_stop_mark();

    let mut stop = waiting(device);
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(WATCHDOG)),
        "the owner made its mark and let the records' lock go"
    );
    let (held, locker) = records_locked(device).await;
    marked.release();
    tokio::time::sleep(SETTLE).await;
    assert!(!stop.is_finished(), "the stop waits for the owner's clear");
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(Some(_))),
        "the file stands until the clear has returned"
    );
    let refusal = device
        .start_code(&real.code)
        .expect_err("a start is refused while the clear waits");
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);

    held.release();
    locker.await.expect("the lock holder ended");
    assert_eq!(ended(&mut stop).await, Ok(()));
    settled(device, &real.code).await;
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// KR-REQ-10.17: an invitation that a new intake holds while a stop waits is that intake's own,
/// and the stop does not drop it. The stop drops what was held before it began, and a start of the
/// held invitation is refused without taking it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invitation_held_while_a_stop_waits_is_kept() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let (device, notice, _let_go) =
        held_attempt(data.path(), Arc::new(CountingRoom::default())).await;
    let before = device
        .read(&another_services_code())
        .expect("an invitation");
    let _ = device.hold_for(device.begin_intake(), before);
    assert!(device.view().invitation.is_some(), "an invitation is held");

    let mut stop = waiting(&device);
    assert!(
        device.view().invitation.is_none(),
        "the stop dropped what was held before it began"
    );
    let during = device
        .read(&another_services_code())
        .expect("an invitation");
    device
        .hold_for(device.begin_intake(), during)
        .expect("the intake is the one under way");
    let refusal = device
        .start_held()
        .expect_err("a held invitation is not started during a stop");
    assert!(refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    assert!(
        device.view().invitation.is_some(),
        "the refused start left the invitation held"
    );
    notice.let_go();
    assert_eq!(ended(&mut stop).await, Ok(()));
    assert!(
        device.view().invitation.is_some(),
        "the invitation held while the stop waited is still held"
    );
    stopped(&device).await.expect("the stop that follows ends");
}

/// A start while a plain attempt runs and no stop is ending anything keeps the words of a running
/// attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_while_a_plain_attempt_runs_keeps_its_own_words() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;

    let refusal = device
        .start_code(&real.code)
        .expect_err("a start while an attempt runs is refused");
    assert!(
        refusal.message.contains("already running"),
        "{}",
        refusal.message
    );
    assert!(!refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    let refusal = device
        .start_held()
        .expect_err("a held invitation is not started while an attempt runs");
    assert!(
        refusal.message.contains("already running"),
        "{}",
        refusal.message
    );
    assert!(!refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    let refusal = device
        .set_origin("https://pair.example.org")
        .expect_err("the service does not change while an attempt runs");
    assert!(
        refusal.message.contains("an attempt is running"),
        "{}",
        refusal.message
    );
    assert!(!refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    stopped(device).await.expect("the stop ends the attempt");
}

/// A stop of a waiting attempt, with nothing else going on, ends the attempt and clears what it
/// stored, the invitation held beside it and the state. It answers at once, within the case's
/// bound; a stop that does not abort the attempt waits for it for as long as the attempt waits for
/// its host, and does not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_clears_the_waiting_attempt_the_held_invitation_and_the_state() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;
    let beside = device
        .read(&another_services_code())
        .expect("an invitation");
    let _ = device.hold_for(device.begin_intake(), beside);

    assert_eq!(answered(device).await, Some(Ok(())));
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the stop cleared the stored attempt"
    );
    let view = device.view();
    assert!(view.invitation.is_none(), "the held invitation is dropped");
    assert!(
        matches!(view.state, AttemptState::Idle),
        "the screen is back at its start: {:?}",
        view.state
    );
}

/// The owner releases the mark before it gives the page its notice: a start is admitted while the
/// notice is held. The notice here holds for up to 30 seconds (`HOLD_LIMIT`) and the wait for the
/// stop's answer after it is let go is the watchdog's 60 seconds, longer than the hold. The device
/// starts no page watcher, so the owner is the notice's only caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_is_admitted_while_the_owners_last_notice_is_held() {
    let _holding = holding().await;
    workers();
    let data = tempfile::tempdir().expect("a directory");
    let notice = HeldNotice::armed();
    let _let_go = LetGo(Arc::clone(&notice));
    let device = noticed_device(data.path(), Arc::new(CountingRoom::default()), &notice);

    let mut stop = waiting(&device);
    tokio::time::timeout(WATCHDOG, async {
        while notice.waiting() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner reaches its last notice");
    assert!(
        device.start_code(ANOTHER_CODE).is_ok(),
        "a start is admitted while the owner's last notice is held"
    );
    notice.disarm();
    notice.let_go();
    assert_eq!(ended(&mut stop).await, Ok(()));
    stopped(&device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A stop whose owner could not clear the stored file answers with the store's own words and not
/// with the words of a stop that has not ended: the attempt's task has ended, the screen is back
/// at its start, and a start is admitted once the mark is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_clear_is_refused_answers_with_the_stores_words() {
    let data = tempfile::tempdir().expect("a directory");
    let mut real = real_attempt(data.path()).await;
    let device = &real.device;

    let fault = device.pairing().hosts.fail_attempt_removal();
    let refusal = stopped(device)
        .await
        .expect_err("a stop that could not clear the file says so");
    assert!(
        refusal.message.contains("a test made this removal fail"),
        "{}",
        refusal.message
    );
    assert!(!refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    assert!(
        matches!(device.view().state, AttemptState::Idle),
        "the screen is back at its start"
    );
    drop(fault);
    released(device).await;
    // The host still offers the first invitation, and its code was spent on the attempt that was
    // stopped; the owner withdraws it and issues another, and the retry with that one writes its
    // own file over the stopped one.
    calls::cancel(
        real.environment,
        &mut real.client,
        real.invited.invitation_id,
        false,
    )
    .await
    .expect("the owner withdraws the first invitation");
    let again = invite_code(
        real.environment,
        &mut real.client,
        &Signer::OwnerDevice(&real.keys),
    )
    .await;
    let InviteEntry::Code { code, .. } = &again.entry else {
        panic!("a code invitation");
    };
    settled(device, code.as_str()).await;
    becomes_awaiting(device).await;
    assert!(
        matches!(
            device.pairing().hosts.resumable_attempt(),
            Resumable::Attempt(_)
        ),
        "the retry wrote a file with no mark over the stopped one"
    );
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A stop whose owner panicked in the clear answers that this computer could not confirm that what
/// the attempt stored is cleared, not that the attempt has not ended and not success: the attempt's
/// task had ended, the screen is back at its start, and a start is admitted once the mark is
/// released.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_clear_panics_answers_that_it_could_not_confirm() {
    let data = tempfile::tempdir().expect("a directory");
    let real = real_attempt(data.path()).await;
    let device = &real.device;

    let fault = device.pairing().hosts.panic_attempt_removal();
    let refusal = stopped(device)
        .await
        .expect_err("a stop whose clear panicked says so");
    assert!(
        refusal
            .message
            .contains("could not confirm that what it stored is cleared"),
        "{}",
        refusal.message
    );
    assert!(!refusal.message.contains(NOT_ENDED), "{}", refusal.message);
    assert!(
        matches!(device.view().state, AttemptState::Idle),
        "the screen is back at its start"
    );
    drop(fault);
    released(device).await;
    settled(device, &real.code).await;
    stopped(device)
        .await
        .expect("the stop that follows ends the new attempt");
}

/// A session to the host `record` names, made as this computer's owner device makes one: through
/// the device's own link, as the device the record gives it.
async fn dialled(device: &Device, record: &PairedHost) -> kr_client::session::Session {
    let pairing = device.pairing();
    pairing
        .link
        .connect_paired(&record.credentials(), &pairing.paired_identity_for(record))
        .await
        .expect("a session to the scripted host")
}

/// KR-REQ-20.12: the scripted host that the watcher's cases run against answers as a host does,
/// proven against a client session of this computer with no watcher. It answers `host.info`, lists
/// a request its owner can check and keeps it listed as answered once the owner's proof is taken,
/// and answers the completion with the one frame a host answers it with. Each step of its
/// `backup.checkpoint` script is read as scripted by the client's own read: a proven checkpoint
/// and a proven `nothing_published` are taken, each of the four unproven forms is `NotProven`, a
/// refusal that a host of an earlier release gives is `HostLacksIt`, generation 0 is `Malformed`,
/// and an ask that is held or never answered waits for its release or for the end of the
/// connection. The log names each request's connection, authenticated device, method and instant,
/// and sees a connection end. The settle takes a proven answer, and what a directory at the
/// checkpoints file or at its lock does to the look and to the settle is what the last rows say.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h0_the_scripted_host_answers_as_a_host_does() {
    use companion_tauri::device::HOSTS_DIRECTORY;
    use kr_client::pairing::checkpoint::{
        Acquisition, Answer, Outcome as Standing, SnapshotCause, Unsettled,
    };
    use kr_client::pairing::owner::{OwnerConfirmations, SessionChannel};
    use kr_client::session::Settled;
    use kr_protocol::confirmation::{
        OwnerConfirmationCompleteParams, OwnerConfirmationCompleteResult,
    };
    use kr_protocol::envelope::ActionTarget;
    use kr_protocol::hostinfo::HostInfoResult;
    use kr_protocol::pairing::ConfirmationChannel;
    use kr_protocol::scalars::DurationMs;
    use support::scripted::{self, Event, Form, ScriptedHost, Step, a_checkpoint};

    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = ScriptedHost::start(&owner_keys, "a scripted host").await;
    let data = tempfile::tempdir().expect("a directory");
    let device = scripted::owner_device(&host, &owner_keys, data.path());
    let pairing = device.pairing();
    let session = Arc::new(dialled(&device, &host.record).await);

    // The host tells who it is.
    let info: HostInfoResult = session
        .read(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("host.info is answered with a result");
    let channel = SessionChannel::open(Arc::clone(&session))
        .await
        .expect("the channel reads host.info");

    // It lists nothing, then one request this computer checks, and keeps it listed once it is
    // answered. The completion is answered by the owner's review, through the same code the
    // watcher's owner runs.
    let confirmations = OwnerConfirmations::new(
        host.record.clone(),
        device.identity().keys.authorisation.clone(),
        Arc::new(channel),
        Arc::clone(&pairing.clock),
    );
    assert!(
        confirmations
            .pending()
            .await
            .expect("pending is answered")
            .is_empty(),
        "nothing is asked of the owner"
    );
    let first = host.ask_owner();
    let listed = confirmations.pending().await.expect("pending is answered");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].request.confirmation_id, first);
    assert!(
        listed[0].subject.is_ok(),
        "the request passes this computer's check: {:?}",
        listed[0].subject.as_ref().err()
    );
    assert!(!listed[0].answered);
    let ceremony = StubCeremony::answering(CeremonyOutcome::Confirmed);
    assert_eq!(
        confirmations.review(&listed[0], &*ceremony).await,
        ReviewOutcome::Confirmed
    );
    let listed = confirmations.pending().await.expect("pending is answered");
    assert_eq!(listed.len(), 1, "an answered request stays listed");
    assert!(listed[0].answered, "and is listed as answered");
    assert_eq!(host.completions().len(), 1);
    assert_eq!(host.completions()[0].confirmation_id, first);

    // The answer to a completion is one frame, the method's own result, and no receipt.
    let second = host.ask_owner();
    let listed = confirmations.pending().await.expect("pending is answered");
    let request = &listed
        .iter()
        .find(|each| each.request.confirmation_id == second)
        .expect("the second request is listed")
        .request;
    let proof = kr_pairing::confirm::sign_confirmation(
        &device.identity().keys.authorisation,
        request,
        ConfirmationChannel::OwnerDevicePresence,
    )
    .expect("a proof");
    let settled = session
        .mutate(
            Method::OwnerConfirmationComplete,
            ActionTarget::environment(info.environment_id),
            None,
            &serde_json::json!({}),
            &OwnerConfirmationCompleteParams {
                proof,
                bootstrap_signer: Nullable::null(),
            },
            DurationMs::new(60_000),
        )
        .await
        .expect("the completion is answered");
    let Settled::Result(result) = settled else {
        panic!("the completion is answered with its result, not a receipt");
    };
    let result: OwnerConfirmationCompleteResult = result.to_typed().expect("the result");
    assert_eq!(result.confirmation_id, second);
    assert_eq!(result.channel, ConfirmationChannel::OwnerDevicePresence);
    assert_eq!(host.completions().len(), 2);

    // The checkpoint script, changed between asks on one connection. A proven answer is taken, and
    // a box that is not proven is refused in each of its four forms.
    let record = &host.record;
    let named = a_checkpoint(1, 7);
    for (step, expected) in [
        (
            Step::Checkpoint(named.clone()),
            Ok(Answer::Checkpoint(named.clone())),
        ),
        (Step::NothingPublished, Ok(Answer::NothingPublished)),
        (
            Step::Unproven(Form::Challenge, named.clone()),
            Err(ReadCause::NotProven),
        ),
        (
            Step::Unproven(Form::Endpoint, named.clone()),
            Err(ReadCause::NotProven),
        ),
        (
            Step::Unproven(Form::Checkpoint, named.clone()),
            Err(ReadCause::NotProven),
        ),
        (
            Step::Unproven(Form::Key, named.clone()),
            Err(ReadCause::NotProven),
        ),
        (Step::PermissionDenied, Err(ReadCause::HostLacksIt)),
        (Step::Malformed, Err(ReadCause::Malformed)),
    ] {
        host.script(step.clone());
        assert_eq!(
            read_checkpoint(&session, record).await,
            expected,
            "{step:?}"
        );
    }
    let asked = host.asked(Method::BackupCheckpoint).len();
    assert_eq!(asked, 8, "each ask reached the host once");

    // A held ask is not answered until the case releases it.
    host.script(Step::Held(Box::new(Step::Checkpoint(named.clone()))));
    let held = tokio::spawn({
        let (session, record) = (Arc::clone(&session), record.clone());
        async move { read_checkpoint(&session, &record).await }
    });
    host.until_withheld(1).await;
    assert!(!held.is_finished(), "a held ask is not answered");
    host.release();
    assert_eq!(
        tokio::time::timeout(WATCHDOG, held)
            .await
            .expect("the released ask is answered")
            .expect("the read ran"),
        Ok(Answer::Checkpoint(named.clone()))
    );

    // The settle takes what the host proved, and the look then says so.
    let checkpoints = pairing.hosts.checkpoints();
    assert_eq!(checkpoints.acquisition(record), Ok(Acquisition::Owed));
    host.script(Step::Checkpoint(named.clone()));
    let answer = read_checkpoint(&session, record)
        .await
        .expect("a proven answer");
    let now_ms = kr_ipc::now_ms().get();
    let settled = checkpoints
        .settle_checkpoint(record, &answer, now_ms)
        .expect("the proven answer is settled");
    assert_eq!(settled.outcome, Standing::New);
    assert!(settled.confirmed);
    assert_eq!(checkpoints.acquisition(record), Ok(Acquisition::Told));

    // A directory where the checkpoints file stands fails the look, and the settle too: the settle
    // reads the file under the lock before it decides anything.
    let hosts_directory = data.path().join(HOSTS_DIRECTORY);
    let file = hosts_directory.join("checkpoints.json");
    let lock = hosts_directory.join("checkpoints.lock");
    std::fs::remove_file(&file).expect("the file is removed");
    std::fs::create_dir(&file).expect("a directory stands where the file stood");
    assert_eq!(
        checkpoints.acquisition(record),
        Err(SnapshotCause::Unreadable)
    );
    assert_eq!(
        checkpoints.settle_checkpoint(record, &answer, now_ms),
        Err(Unsettled::Unreadable(SnapshotCause::Unreadable))
    );
    std::fs::remove_dir(&file).expect("the directory is removed");

    // The same where the lock file stands.
    std::fs::remove_file(&lock).expect("the lock file is removed");
    std::fs::create_dir(&lock).expect("a directory stands where the lock file stood");
    assert_eq!(checkpoints.acquisition(record), Err(SnapshotCause::Lock));
    assert_eq!(
        checkpoints.settle_checkpoint(record, &answer, now_ms),
        Err(Unsettled::Unreadable(SnapshotCause::Lock))
    );
    std::fs::remove_dir(&lock).expect("the directory is removed");
    assert_eq!(
        checkpoints.acquisition(record),
        Ok(Acquisition::Owed),
        "with both paths clear the file is read as empty"
    );

    // An ask that is never answered waits until the host ends the connection, and the read then
    // says the connection was lost. The proof is by order: a request on a second connection is
    // answered while the silent read still waits, so a host that logged the ask and answered it
    // would have answered it before that request was served.
    host.script(Step::Silent);
    let silent = tokio::spawn({
        let (session, record) = (Arc::clone(&session), record.clone());
        async move { read_checkpoint(&session, &record).await }
    });
    host.until_withheld(2).await;
    let control = dialled(&device, &host.record).await;
    let _: HostInfoResult = control
        .read(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("a second connection is served while the silent ask stands");
    assert!(
        !silent.is_finished(),
        "a silent host answers nothing, not even after a request on another connection is served"
    );
    host.end_connections();
    assert_eq!(
        tokio::time::timeout(WATCHDOG, silent)
            .await
            .expect("the read ends with the connection")
            .expect("the read ran"),
        Err(ReadCause::Lost)
    );
    host.until_ended(1).await;
    host.until_ended(2).await;

    // The peer's device switches from A's to B's, and the log tells the two apart.
    let device_b = DeviceId::new(kr_ipc::new_uuid());
    let record_b = host.pair(&owner_keys, device_b);
    let session_b = dialled(&device, &record_b).await;
    let _: HostInfoResult = session_b
        .read(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("host.info is answered to the second pairing");
    session_b.close();
    host.until_ended(3).await;

    // The log: connection, authenticated device, method and instant of each request, the beginning
    // of each connection and its end, in the order they happened.
    let log = host.log();
    assert!(
        log.windows(2).all(|pair| pair[0].at <= pair[1].at),
        "the instants never go back"
    );
    for connection in [1_u64, 2, 3] {
        let lines: Vec<_> = log
            .iter()
            .filter(|seen| seen.connection == connection)
            .collect();
        assert_eq!(lines.first().map(|seen| &seen.event), Some(&Event::Began));
        assert_eq!(lines.last().map(|seen| &seen.event), Some(&Event::Ended));
        let device_of = if connection == 3 {
            device_b
        } else {
            host.record.device_id
        };
        assert!(
            lines.iter().all(|seen| seen.device_id == device_of),
            "connection {connection} is authenticated as one device"
        );
    }
    assert_eq!(
        log.iter()
            .filter(|seen| seen.connection == 3)
            .filter_map(|seen| seen.method())
            .collect::<Vec<_>>(),
        vec![Method::HostInfo.entry().name],
        "the second pairing's connection asked for host.info and nothing else"
    );
    assert_eq!(
        log.iter().filter(|seen| seen.event == Event::Began).count(),
        3,
        "three connections were accepted"
    );
    host.stop().await;
}

/// A scripted host, this computer as its owner, and a session that this computer dialled to it.
struct Scripted {
    host: support::scripted::ScriptedHost,
    device: Arc<Device>,
    session: Arc<kr_client::session::Session>,
    owner_keys: DeviceKeys,
    _data: tempfile::TempDir,
}

impl Scripted {
    async fn start() -> Self {
        let owner_keys = DeviceKeys::generate().expect("keys");
        let host = support::scripted::ScriptedHost::start(&owner_keys, "a scripted host").await;
        let data = tempfile::tempdir().expect("a directory");
        let device = support::scripted::owner_device(&host, &owner_keys, data.path());
        let session = Arc::new(dialled(&device, &host.record).await);
        Self {
            host,
            device,
            session,
            owner_keys,
            _data: data,
        }
    }

    /// The read of `backup.checkpoint` that the watcher makes, on the session, as a task.
    fn reading(
        &self,
    ) -> tokio::task::JoinHandle<Result<kr_client::pairing::checkpoint::Answer, ReadCause>> {
        let (session, record) = (Arc::clone(&self.session), self.host.record.clone());
        tokio::spawn(async move { read_checkpoint(&session, &record).await })
    }
}

/// What the host lists as outstanding for its owner, read on `session`.
async fn outstanding(
    session: &kr_client::session::Session,
) -> Result<kr_protocol::confirmation::OwnerConfirmationPendingResult, kr_client::ClientError> {
    session
        .read(Method::OwnerConfirmationPending, &serde_json::json!({}))
        .await
}

/// The code of a refusal the host gave.
fn refusal_code(error: &kr_client::ClientError) -> Option<ErrorCode> {
    match error {
        kr_client::ClientError::Host(refusal) => Some(refusal.code),
        _ => None,
    }
}

/// KR-REQ-20.12: a request that the scripted host holds holds the frames behind it on the same
/// connection, as a host does that answers each frame before it reads the next; another connection
/// is served meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_a_held_ask_holds_the_later_frames_of_its_connection() {
    use kr_client::pairing::checkpoint::Answer;
    use kr_protocol::hostinfo::HostInfoResult;
    use support::scripted::{Step, a_checkpoint};

    let scripted = Scripted::start().await;
    let host = &scripted.host;
    let named = a_checkpoint(1, 7);
    host.script(Step::Held(Box::new(Step::Checkpoint(named.clone()))));
    let held = scripted.reading();
    host.until_asked(Method::BackupCheckpoint, 1).await;
    // A frame behind the held one on the same connection.
    let later = tokio::spawn({
        let session = Arc::clone(&scripted.session);
        async move {
            session
                .read::<_, HostInfoResult>(Method::HostInfo, &serde_json::json!({}))
                .await
        }
    });
    // Another connection is served while the first is held, and its host.info is the only one the
    // host has read: the later frame of the held connection is not read yet.
    let other = dialled(&scripted.device, &host.record).await;
    let _: HostInfoResult = other
        .read(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("the other connection is served while the first is held");
    let infos = host.asked(Method::HostInfo);
    assert_eq!(
        infos.len(),
        1,
        "the later frame is not read while one is held"
    );
    assert_eq!(infos[0].connection, 2);
    host.release();
    assert_eq!(
        tokio::time::timeout(WATCHDOG, held)
            .await
            .expect("the released ask is answered")
            .expect("the read ran"),
        Ok(Answer::Checkpoint(named))
    );
    tokio::time::timeout(WATCHDOG, later)
        .await
        .expect("the later frame is answered once the held ask is")
        .expect("the read ran")
        .expect("host.info is answered");
    let first: Vec<String> = host
        .log()
        .iter()
        .filter(|seen| seen.connection == 1)
        .filter_map(|seen| seen.method().map(str::to_owned))
        .collect();
    assert_eq!(
        first,
        [
            Method::BackupCheckpoint.entry().name,
            Method::HostInfo.entry().name
        ],
        "the frames of a connection are read in the order they were sent"
    );
    other.close();
    scripted.host.stop().await;
}

/// Runs a case on one thread as a task of its own, so that the case is woken by a line of the
/// host's log and runs before any task that the host started after it logged that line, as a case
/// that waits for the line does.
async fn on_one_thread(case: impl Future<Output = ()> + Send + 'static) {
    tokio::spawn(case).await.expect("the case ran");
}

/// KR-REQ-20.12: what the scripted host answers `backup.checkpoint` with is chosen when it reads
/// the ask, before the log shows the ask: a case that waits for the line and then changes the
/// script does not change the answer to the ask it waited for.
#[tokio::test]
async fn h2_the_script_is_read_when_the_ask_is_read() {
    on_one_thread(async {
        use kr_client::pairing::checkpoint::Answer;
        use support::scripted::{Step, a_checkpoint};

        let scripted = Scripted::start().await;
        let host = &scripted.host;
        let (named, later) = (a_checkpoint(1, 7), a_checkpoint(2, 9));
        host.script(Step::Checkpoint(named.clone()));
        let reading = scripted.reading();
        host.until_asked(Method::BackupCheckpoint, 1).await;
        host.script(Step::Checkpoint(later));
        assert_eq!(
            reading.await.expect("the read ran"),
            Ok(Answer::Checkpoint(named)),
            "the script that a case sets after the ask was logged is not that ask's answer"
        );
        scripted.host.stop().await;
    })
    .await;
}

/// KR-REQ-20.12: the same for the challenges the host lists: one made after the log shows the
/// ask for the list is not in that answer.
#[tokio::test]
async fn h7_the_challenges_are_read_when_the_ask_is_read() {
    on_one_thread(async {
        let scripted = Scripted::start().await;
        let host = &scripted.host;
        let session = Arc::clone(&scripted.session);
        let listing = tokio::spawn(async move { outstanding(&session).await });
        host.until_asked(Method::OwnerConfirmationPending, 1).await;
        host.ask_owner();
        let listed = listing
            .await
            .expect("the read ran")
            .expect("pending is answered");
        assert!(
            listed.pending.is_empty(),
            "a challenge made after the ask was logged is not in that ask's answer"
        );
        scripted.host.stop().await;
    })
    .await;
}

/// KR-REQ-20.12: a case can have the scripted host refuse `owner.confirmation.pending` while its
/// checkpoint endpoint still answers, and the host refuses it to a caller that is not its owner as
/// a host does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_a_refused_pending_request_leaves_the_checkpoint_endpoint_answering() {
    use kr_client::pairing::checkpoint::Answer;
    use support::scripted::{Pending, Step, a_checkpoint};

    let scripted = Scripted::start().await;
    let host = &scripted.host;
    host.script_pending(Pending::PermissionDenied);
    let refused = outstanding(&scripted.session)
        .await
        .expect_err("pending is refused");
    assert_eq!(refusal_code(&refused), Some(ErrorCode::PermissionDenied));
    let named = a_checkpoint(1, 7);
    host.script(Step::Checkpoint(named.clone()));
    assert_eq!(
        read_checkpoint(&scripted.session, &host.record).await,
        Ok(Answer::Checkpoint(named)),
        "the checkpoint endpoint answers while pending is refused"
    );
    host.script_pending(Pending::Lists);
    outstanding(&scripted.session)
        .await
        .expect("pending is listed again");

    // The device is paired again under another identity: the connection of the identity it
    // replaced is no owner's, and is refused as a caller that is not the owner is.
    host.pair(&scripted.owner_keys, DeviceId::new(kr_ipc::new_uuid()));
    let replaced = outstanding(&scripted.session)
        .await
        .expect_err("the replaced identity is no owner");
    assert_eq!(refusal_code(&replaced), Some(ErrorCode::PermissionDenied));
    scripted.host.stop().await;
}

/// KR-REQ-20.12: the scripted host takes a completion only as the host's own confirmation check
/// does: a proof from a key that is no owner's, on a channel that carries no owner confirmation,
/// signed for another request, presenting a bootstrap key, signed by a device other than the
/// caller, or other than the proof it already took, is refused, and none of them is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_a_completion_the_host_would_refuse_is_refused() {
    use kr_client::session::Settled;
    use kr_protocol::confirmation::OwnerConfirmationCompleteParams;
    use kr_protocol::envelope::ActionTarget;
    use kr_protocol::hostinfo::HostInfoResult;
    use kr_protocol::pairing::ConfirmationChannel;
    use kr_protocol::scalars::DurationMs;

    let scripted = Scripted::start().await;
    let (host, session) = (&scripted.host, &scripted.session);
    let environment = session
        .read::<_, HostInfoResult>(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("host.info is answered")
        .environment_id;
    let (first, second) = (host.ask_owner(), host.ask_owner());
    let listed = outstanding(session).await.expect("pending is answered");
    let find = |id| {
        listed
            .pending
            .iter()
            .find(|each| each.request.confirmation_id == id)
            .expect("the request is listed")
            .request
            .clone()
    };
    let (request, other_request) = (find(first), find(second));
    let sign = |request, channel| {
        kr_pairing::confirm::sign_confirmation(&scripted.owner_keys.authorisation, request, channel)
            .expect("a proof")
    };
    let complete = |session: Arc<kr_client::session::Session>,
                    proof: kr_protocol::pairing::OwnerConfirmationProof,
                    bootstrap_signer| async move {
        session
            .mutate(
                Method::OwnerConfirmationComplete,
                ActionTarget::environment(environment),
                None,
                &serde_json::json!({}),
                &OwnerConfirmationCompleteParams {
                    proof,
                    bootstrap_signer,
                },
                DurationMs::new(60_000),
            )
            .await
    };
    let refused = |outcome: Result<Settled, kr_client::ClientError>, why: &str| {
        refusal_code(&outcome.expect_err(why))
    };

    let stranger = DeviceKeys::generate().expect("keys");
    let from_a_stranger = kr_pairing::confirm::sign_confirmation(
        &stranger.authorisation,
        &request,
        ConfirmationChannel::OwnerDevicePresence,
    )
    .expect("a proof");
    assert_eq!(
        refused(
            complete(Arc::clone(session), from_a_stranger, Nullable::null()).await,
            "a stranger's proof is refused"
        ),
        Some(ErrorCode::OwnerConfirmationRequired)
    );
    assert_eq!(
        refused(
            complete(
                Arc::clone(session),
                sign(&request, ConfirmationChannel::Session),
                Nullable::null()
            )
            .await,
            "a proof on a channel that carries no owner confirmation is refused"
        ),
        Some(ErrorCode::OwnerConfirmationRequired)
    );
    let mut forged = sign(&other_request, ConfirmationChannel::OwnerDevicePresence);
    forged.request = request.clone();
    assert_eq!(
        refused(
            complete(Arc::clone(session), forged, Nullable::null()).await,
            "a signature over another request is refused"
        ),
        Some(ErrorCode::PairingAuthFailed)
    );
    assert_eq!(
        refused(
            complete(
                Arc::clone(session),
                sign(&request, ConfirmationChannel::OwnerDevicePresence),
                Nullable(Some(*scripted.owner_keys.authorisation.public()))
            )
            .await,
            "a proof that presents a bootstrap key is refused"
        ),
        Some(ErrorCode::OwnerConfirmationRequired)
    );
    assert!(
        host.completions().is_empty(),
        "no refused proof is recorded"
    );
    assert!(
        outstanding(session)
            .await
            .expect("pending is answered")
            .pending
            .iter()
            .all(|each| !each.answered),
        "and no challenge is listed as answered"
    );

    // The proof of the owner's device is taken, the same proof again is answered as before, and
    // another proof of the same challenge is refused.
    let proof = sign(&request, ConfirmationChannel::OwnerDevicePresence);
    let Settled::Result(taken) = complete(Arc::clone(session), proof.clone(), Nullable::null())
        .await
        .expect("the owner's proof is taken")
    else {
        panic!("the completion is answered with its result");
    };
    let again = complete(Arc::clone(session), proof, Nullable::null())
        .await
        .expect("the same proof is answered again");
    let Settled::Result(again) = again else {
        panic!("the repeated completion is answered with its result");
    };
    assert!(again == taken, "the same proof is answered as it was");
    assert_eq!(host.completions().len(), 1);
    assert_eq!(
        refused(
            complete(
                Arc::clone(session),
                sign(&request, ConfirmationChannel::PairedOwnerDevice),
                Nullable::null()
            )
            .await,
            "another proof of an answered challenge is refused"
        ),
        Some(ErrorCode::OwnerConfirmationRequired)
    );
    assert_eq!(host.completions().len(), 1);

    // The device is paired again under another identity: a proof signed with its key, carried by
    // the connection of the identity it replaced, is not the caller's own and is refused.
    host.pair(&scripted.owner_keys, DeviceId::new(kr_ipc::new_uuid()));
    assert_eq!(
        refused(
            complete(
                Arc::clone(session),
                sign(&other_request, ConfirmationChannel::OwnerDevicePresence),
                Nullable::null()
            )
            .await,
            "a device completes only what it signed itself"
        ),
        Some(ErrorCode::OwnerConfirmationRequired)
    );
    assert_eq!(host.completions().len(), 1);
    scripted.host.stop().await;
}

/// KR-REQ-20.12: a panic of the scripted host fails the case that owns it, at its next look at the
/// host or at its stop, instead of leaving a client that waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[should_panic(expected = "the scripted host's connection task panicked")]
async fn h5_a_panic_in_the_scripted_host_fails_the_case_that_owns_it() {
    use support::scripted::Step;

    let scripted = Scripted::start().await;
    scripted.host.script(Step::Panic);
    let _reading = scripted.reading();
    scripted.host.until_asked(Method::BackupCheckpoint, 1).await;
    scripted.host.stop().await;
}

/// KR-REQ-20.12: an answer that names the checkpoint after the largest generation is refused as not
/// proven, as every other unproven answer is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h6_the_largest_generation_is_still_refused_as_not_proven() {
    use support::scripted::{Form, Step, a_checkpoint};

    let scripted = Scripted::start().await;
    scripted
        .host
        .script(Step::Unproven(Form::Checkpoint, a_checkpoint(1, u64::MAX)));
    assert_eq!(
        tokio::time::timeout(WATCHDOG, scripted.reading())
            .await
            .expect("the ask is answered")
            .expect("the read ran"),
        Err(ReadCause::NotProven)
    );
    scripted.host.stop().await;
}

/// KR-REQ-20.12: an ask that the scripted host never answers holds the frames behind it on its
/// connection until the connection ends, as a host does that awaits an answer before it serves the
/// next ordinary frame; another connection is served meanwhile, and the end of the connection ends
/// the requests that were blocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h8_a_silent_ask_holds_the_later_frames_of_its_connection() {
    use kr_protocol::hostinfo::HostInfoResult;
    use support::scripted::Step;

    let scripted = Scripted::start().await;
    let host = &scripted.host;
    host.script(Step::Silent);
    let silent = scripted.reading();
    host.until_withheld(1).await;
    // A frame behind the silent ask on the same connection.
    let later = tokio::spawn({
        let session = Arc::clone(&scripted.session);
        async move {
            session
                .read::<_, HostInfoResult>(Method::HostInfo, &serde_json::json!({}))
                .await
        }
    });
    // Another connection is served while the first waits, and its host.info is the only one the
    // host has read: the later frame of the silent connection is not read.
    let other = dialled(&scripted.device, &host.record).await;
    let _: HostInfoResult = other
        .read(Method::HostInfo, &serde_json::json!({}))
        .await
        .expect("the other connection is served while the first waits for a silent ask");
    let infos = host.asked(Method::HostInfo);
    assert_eq!(
        infos.len(),
        1,
        "the later frame is not read while a silent ask stands"
    );
    assert_eq!(infos[0].connection, 2);
    assert!(!silent.is_finished(), "a silent host answers nothing");
    assert!(
        !later.is_finished(),
        "the later frame is not answered while a silent ask stands"
    );
    // The end of the connections ends the blocked requests, and the later frame was never read.
    host.end_connections();
    assert_eq!(
        tokio::time::timeout(WATCHDOG, silent)
            .await
            .expect("the silent read ends with its connection")
            .expect("the read ran"),
        Err(ReadCause::Lost)
    );
    assert!(
        tokio::time::timeout(WATCHDOG, later)
            .await
            .expect("the blocked request ends with its connection")
            .expect("the read ran")
            .is_err(),
        "a frame that was never read is not answered when the connection ends"
    );
    host.until_ended(1).await;
    assert_eq!(
        host.asked(Method::HostInfo).len(),
        1,
        "the later frame was never read"
    );
    scripted.host.stop().await;
}

/// The watcher's rates in these cases. Each is several visits long, so that a row measures its rate
/// and not the pause between two visits, and `attempt_within` is long enough that no dial on a busy
/// runner is cut: only the case of a hung read meets it.
const WATCH_RATES: Rates = Rates {
    visit_every: Duration::from_millis(50),
    owed_every: Duration::from_millis(200),
    owed_backoff_max: Duration::from_millis(800),
    empty_every: Duration::from_millis(600),
    recheck_every: Duration::from_millis(600),
    attempt_within: Duration::from_secs(5),
};

/// What the dial may take before the host logs the connection that carries a hung ask: the host's
/// log counts the connection from its handshake, which comes after the dial that the ask's bound
/// already counts, and a dial on a loaded runner in a debug build can be slow.
const DIAL_SLACK: Duration = Duration::from_secs(1);

/// How long a case waits for what the watcher must do, before it counts it as not done.
const AWAITED: Duration = Duration::from_secs(8);

/// The delays after a failure in `WATCH_RATES`: each one doubles the one before, up to the longest.
const BACK_OFF: [Duration; 4] = [
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(800),
];

/// A scripted host that started within `AWAITED`, or none.
async fn started(owner_keys: &DeviceKeys, name: &str) -> Option<ScriptedHost> {
    tokio::time::timeout(AWAITED, ScriptedHost::start(owner_keys, name))
        .await
        .ok()
}

/// This computer as the owner of one scripted host that answers `script`, with a watcher running at
/// `WATCH_RATES`.
struct Watched {
    host: ScriptedHost,
    device: Arc<Device>,
    owner_keys: DeviceKeys,
    _watcher: Arc<Owner>,
    _data: tempfile::TempDir,
}

impl Watched {
    /// The owner of a host that started within `AWAITED`, or none.
    async fn start(script: Step) -> Option<Self> {
        Self::start_with(script, WATCH_RATES, || {}).await
    }

    /// As `start`, with the rates and the `changed` callback that the case names.
    async fn start_with(
        script: Step,
        rates: Rates,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Option<Self> {
        let owner_keys = DeviceKeys::generate().expect("keys");
        let host = started(&owner_keys, "a scripted host").await?;
        host.script(script);
        let data = tempfile::tempdir().expect("a directory");
        let device = support::scripted::owner_device(&host, &owner_keys, data.path());
        let watcher = Owner::with_rates(
            Arc::clone(&device),
            StubCeremony::answering(CeremonyOutcome::Confirmed),
            rates,
            changed,
        );
        watcher.start();
        Some(Self {
            host,
            device,
            owner_keys,
            _watcher: watcher,
            _data: data,
        })
    }

    /// Whether the host stopped within `AWAITED`.
    async fn stopped(self) -> bool {
        host_stopped(self.host).await
    }

    /// The file that the settles write.
    fn file(&self) -> std::path::PathBuf {
        self.device
            .pairing()
            .hosts
            .directory()
            .join("checkpoints.json")
    }
}

/// What the file says of the pairing that `record` holds.
fn state_of(device: &Device, record: &PairedHost) -> Acquisition {
    device
        .pairing()
        .hosts
        .checkpoints()
        .acquisition(record)
        .expect("the checkpoints are looked at")
}

/// The requests for `method` that the host has logged once there are `count` of them, or once
/// `AWAITED` has passed.
async fn asks(host: &ScriptedHost, method: Method, count: usize) -> Vec<Seen> {
    let limit = Instant::now() + AWAITED;
    loop {
        let asked = host.asked(method);
        if asked.len() >= count || Instant::now() >= limit {
            return asked;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// When the case saw the file say `wanted` of the pairing that `record` holds: at once if it does,
/// else once it does, or none once `AWAITED` has passed.
async fn said_at(device: &Device, record: &PairedHost, wanted: Acquisition) -> Option<Instant> {
    said_within(device, record, wanted, AWAITED).await
}

/// When the case saw the file say `wanted` of the pairing that `record` holds: at once if it does,
/// else once it does, or none once `within` has passed.
async fn said_within(
    device: &Device,
    record: &PairedHost,
    wanted: Acquisition,
    within: Duration,
) -> Option<Instant> {
    let limit = Instant::now() + within;
    loop {
        if state_of(device, record) == wanted {
            return Some(Instant::now());
        }
        if Instant::now() >= limit {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether the file says `wanted` of the pairing that `record` holds, once it does or once
/// `AWAITED` has passed.
async fn says(device: &Device, record: &PairedHost, wanted: Acquisition) -> bool {
    said_at(device, record, wanted).await.is_some()
}

/// Whether the file says `wanted` of the pairing that `record` holds, once it does or once
/// `within` has passed.
async fn says_within(
    device: &Device,
    record: &PairedHost,
    wanted: Acquisition,
    within: Duration,
) -> bool {
    said_within(device, record, wanted, within).await.is_some()
}

/// Whether the pairing screen shows the host named `name` in contact, once it does or once
/// `AWAITED` has passed.
async fn in_contact_within(device: &Device, name: &str) -> bool {
    let limit = Instant::now() + AWAITED;
    loop {
        let shown = support::in_contact_with(device, name) == Some(true);
        if shown || Instant::now() >= limit {
            return shown;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The request that the host named `host_name` holds for its owner, once the watcher lists it or
/// once `AWAITED` has passed.
async fn listed_within(watcher: &Owner, host_name: &str) -> Option<RequestView> {
    let limit = Instant::now() + AWAITED;
    loop {
        let found = watcher
            .view()
            .requests
            .into_iter()
            .find(|request| request.host_name == host_name);
        if found.is_some() || Instant::now() >= limit {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The outcome of the review of `reference`, or none if it is not over within `within`.
async fn reviewed_within(
    watcher: &Arc<Owner>,
    reference: &str,
    within: Duration,
) -> Option<ReviewOutcome> {
    tokio::time::timeout(within, watcher.review(reference))
        .await
        .ok()
        .and_then(Result::ok)
}

/// The end of connection `connection` as the host logged it, once it is logged or once `AWAITED`
/// has passed.
async fn ended_connection(host: &ScriptedHost, connection: u64) -> Option<Seen> {
    let limit = Instant::now() + AWAITED;
    loop {
        let ended = host
            .log()
            .into_iter()
            .find(|seen| seen.connection == connection && seen.event == Event::Ended);
        if ended.is_some() || Instant::now() >= limit {
            return ended;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The numbers of the connections that carried a request for `method`.
fn connections_with(log: &[Seen], method: Method) -> BTreeSet<u64> {
    log.iter()
        .filter(|seen| seen.method() == Some(method.entry().name))
        .map(|seen| seen.connection)
        .collect()
}

/// The time between each request and the next.
fn gaps(asked: &[Seen]) -> Vec<Duration> {
    asked
        .windows(2)
        .map(|pair| pair[1].at.duration_since(pair[0].at))
        .collect()
}

/// The asks that a host that answers a failure receives, once there are five of them and once the
/// first three seconds after the first have passed, and how many of them came within those
/// seconds.
async fn asked_while_failing(host: &ScriptedHost) -> (Vec<Seen>, usize) {
    let asked = asks(host, Method::BackupCheckpoint, 5).await;
    if let Some(first) = asked.first() {
        let window = Duration::from_secs(3);
        tokio::time::sleep(window.saturating_sub(first.at.elapsed())).await;
    }
    let asked = host.asked(Method::BackupCheckpoint);
    let within = asked
        .iter()
        .filter(|seen| seen.at.duration_since(asked[0].at) <= Duration::from_secs(3))
        .count();
    (asked, within)
}

/// What the asks of a host that fails every ask must show of the back-off: no gap is shorter than
/// its delay in `BACK_OFF`, each of which is twice the delay before it until the longest, so that
/// a watcher that forgets its failures between two asks is caught; and no more than seven asks came
/// in the first three seconds.
///
/// No gap has an upper bound. A gap is its delay and the time that the watcher's task, the host's
/// task and the dial took on top of it, and on a busy runner that time has no limit that a gap
/// could be held to; a gap that is longer than its delay breaks no rule. The watcher's clock is the
/// system's, so the case cannot drive it. The schedule's own cases prove its exact delays, the
/// doubling and the longest, on instants that they give it; these cases prove that the watcher
/// keeps to them and asks again within `AWAITED`.
fn assert_backed_off(asked: &[Seen], within: usize) {
    let spaced = gaps(asked);
    assert!(
        spaced
            .iter()
            .zip(BACK_OFF)
            .all(|(gap, delay)| *gap >= delay),
        "a gap is shorter than its delay {BACK_OFF:?}: {spaced:?}"
    );
    assert!(within <= 7, "{within} asks in three seconds");
}

/// KR-REQ-20.12: a host that said it had published nothing is asked again after `empty_every`, and
/// the pairing holds the checkpoint it names then. The gap between the two asks is no shorter than
/// `empty_every`, and the second ask comes within `AWAITED`. Every ask is made on a connection of
/// its own, never on the one that carries the watcher's visits.
///
/// The gap has no upper bound. It is `empty_every` and the time that the watcher's task, the host's
/// task and the dial took on top of it, and on a busy runner that time has no limit that a gap
/// could be held to; a gap that is longer than `empty_every` breaks no rule. The schedule's own
/// cases prove that a host that published nothing is due `empty_every` after its settle, on
/// instants that they give it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w1_a_host_that_published_nothing_is_asked_again_on_a_connection_of_its_own() {
    let watched = Watched::start(Step::NothingPublished).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let host = &watched.host;
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once a visit found it in contact"
    );
    assert!(
        says(&watched.device, &host.record, Acquisition::NothingPublished).await,
        "what the host said, that it published nothing, is kept"
    );
    host.script(Step::Checkpoint(a_checkpoint(1, 1)));
    let second = asks(host, Method::BackupCheckpoint, 2).await;
    assert!(
        second.len() >= 2,
        "a host that published nothing is asked again"
    );
    let gap = second[1].at.duration_since(second[0].at);
    assert!(
        gap >= WATCH_RATES.empty_every,
        "asked again after {gap:?}, sooner than {:?}",
        WATCH_RATES.empty_every
    );
    let told = says(&watched.device, &host.record, Acquisition::Told).await;
    assert!(
        told,
        "the checkpoint the host names the second time is kept"
    );
    let log = host.log();
    let visits = connections_with(&log, Method::OwnerConfirmationPending);
    let reads = connections_with(&log, Method::BackupCheckpoint);
    assert_eq!(
        visits.len(),
        1,
        "one healthy session carries every visit: {visits:?}"
    );
    assert!(
        visits.is_disjoint(&reads),
        "an ask for the checkpoint came on the connection of the visits: {visits:?}, {reads:?}"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// How many asks of a host that published nothing a case waits for: five asks are four gaps, and a
/// watcher that asks at every visit shortens each of them to a visit.
const EMPTY_ASKS_SEEN: usize = 5;

/// KR-REQ-20.12: a host that published nothing is asked no oftener than `empty_every`, and what it
/// said is written once: the file does not change while the host is asked again.
///
/// The rule is a floor, so the case asserts a floor: no gap is shorter than `empty_every`. No gap
/// has an upper bound. A gap is `empty_every` and the time that the watcher's task, the host's task
/// and the dial took on top of it, and on a busy runner that time has no limit that a gap could be
/// held to; a gap that is longer than `empty_every` breaks no rule. The watcher's clock is the
/// system's, so the case cannot drive it. The wait for the asks is bounded by `AWAITED`, which only
/// a watcher that does not ask again exceeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w4_a_host_that_published_nothing_is_asked_no_oftener_than_empty_every() {
    let watched = Watched::start(Step::NothingPublished).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let host = &watched.host;
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once a visit found it in contact"
    );
    assert!(
        says(&watched.device, &host.record, Acquisition::NothingPublished).await,
        "what the host said, that it published nothing, is kept"
    );
    let written = std::fs::read(watched.file()).expect("the file is written once");
    let asked = asks(host, Method::BackupCheckpoint, EMPTY_ASKS_SEEN).await;
    assert!(
        asked.len() >= EMPTY_ASKS_SEEN,
        "a host that published nothing is asked again: {} asks within {AWAITED:?}",
        asked.len()
    );
    let spaced = gaps(&asked);
    assert!(
        spaced.iter().all(|gap| *gap >= WATCH_RATES.empty_every),
        "a gap is shorter than {:?}: {spaced:?}",
        WATCH_RATES.empty_every
    );
    assert_eq!(
        std::fs::read(watched.file()).expect("the file"),
        written,
        "the file does not change while the host is asked again"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: an owed host that refuses, as a host of an earlier release does, is asked again at
/// growing gaps up to the longest, and what it said is not kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w5_an_owed_host_that_refuses_is_asked_at_growing_gaps() {
    let watched = Watched::start(Step::PermissionDenied).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let host = &watched.host;
    let (asked, within) = asked_while_failing(host).await;
    assert!(
        asked.len() >= 5,
        "the host is asked again after each refusal: {} asks",
        asked.len()
    );
    assert_backed_off(&asked, within);
    assert_eq!(
        state_of(&watched.device, &host.record),
        Acquisition::Owed,
        "a refusal leaves the pairing owed"
    );
    assert!(
        !watched.file().exists(),
        "a refusal writes nothing to the file"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: an owed host whose answer does not prove itself for the ask is asked again at the
/// same growing gaps as a host that refuses, and the answer is not kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w5_an_owed_host_whose_answer_is_not_proven_is_asked_at_growing_gaps() {
    let watched = Watched::start(Step::Unproven(Form::Challenge, a_checkpoint(1, 1))).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let host = &watched.host;
    let (asked, within) = asked_while_failing(host).await;
    assert!(
        asked.len() >= 5,
        "the host is asked again after each answer that is not proven: {} asks",
        asked.len()
    );
    assert_backed_off(&asked, within);
    assert_eq!(
        state_of(&watched.device, &host.record),
        Acquisition::Owed,
        "an answer that is not proven leaves the pairing owed"
    );
    assert!(
        !watched.file().exists(),
        "an answer that is not proven writes nothing to the file"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: a pairing that holds a checkpoint is looked at again after `recheck_every`, and
/// asks the host again only if the file no longer holds it; a pairing that holds one makes no
/// request meanwhile. A file that is removed is asked for again, no sooner than `recheck_every`
/// after the ask that was settled, and is written again by the settle that follows.
///
/// The rule is a floor, so the case asserts a floor and an order: no gap is shorter than
/// `recheck_every`, a pairing that holds a checkpoint is asked nothing across three rechecks, and
/// each ask that follows a removal comes after it. No time has an upper bound but `AWAITED`, which
/// only a watcher that does not ask again, or does not write the file again, exceeds. The ask
/// waits for the next cycle of visits, which visits each host in turn and gives each up to
/// `VISIT_WITHIN`, then dials a connection of its own and settles in a blocking step, so that on a
/// busy runner the time from the removal to the file written again has no limit that a bound
/// could hold to. The schedule's own cases prove that a settled pairing is due `recheck_every`
/// after its settle, on instants that they give it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w8_a_removed_file_is_asked_for_again_within_a_recheck() {
    let watched = Watched::start(Step::Checkpoint(a_checkpoint(1, 1))).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let (host, device) = (&watched.host, &watched.device);
    assert!(
        in_contact_within(device, "a scripted host").await,
        "the pairing screen shows the host in contact"
    );
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once a visit found it in contact"
    );
    assert!(
        says(device, &host.record, Acquisition::Told).await,
        "the checkpoint is kept"
    );
    // Removed at once, so that the next ask is the first look's after `recheck_every`. The instant
    // is taken before the removal, so that an ask made at once after it is not taken for one that
    // came first when this task is slow to run the next line.
    let removed = Instant::now();
    std::fs::remove_file(watched.file()).expect("the file is removed");
    let second = asks(host, Method::BackupCheckpoint, 2).await;
    assert!(
        second.len() >= 2,
        "a pairing whose file was removed is asked again"
    );
    assert!(
        second[1].at >= removed,
        "the host was asked again before the file was removed"
    );
    let gap = second[1].at.duration_since(second[0].at);
    assert!(
        gap >= WATCH_RATES.recheck_every,
        "the host was asked again {gap:?} after the ask that was settled, sooner than {:?}",
        WATCH_RATES.recheck_every
    );
    assert!(
        says(device, &host.record, Acquisition::Told).await,
        "the file is written again by the settle of the ask that found it missing"
    );
    // A pairing that holds a checkpoint makes no request across three rechecks.
    tokio::time::sleep(WATCH_RATES.recheck_every * 3).await;
    assert_eq!(
        host.asked(Method::BackupCheckpoint).len(),
        2,
        "a pairing that holds a checkpoint asked the host again"
    );
    let removed = Instant::now();
    std::fs::remove_file(watched.file()).expect("the file is removed again");
    let third = asks(host, Method::BackupCheckpoint, 3).await;
    assert!(
        third.len() >= 3,
        "a pairing whose file was removed again is asked again"
    );
    assert!(
        third[2].at >= removed,
        "the host was asked again before the file was removed again"
    );
    assert!(
        says(device, &host.record, Acquisition::Told).await,
        "the file is written again by the settle of the ask that found it missing the second time"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// The rates of the case that replaces a pairing: no rate is measured, and a pairing that holds a
/// checkpoint is not looked at again within the case.
const W6_RATES: Rates = Rates {
    recheck_every: Duration::from_secs(60),
    ..WATCH_RATES
};

/// The first request for `method` that the host logged on a connection authenticated as
/// `device_id`, once there is one or once `AWAITED` has passed.
async fn asked_as(host: &ScriptedHost, device_id: DeviceId, method: Method) -> Option<Seen> {
    let limit = Instant::now() + AWAITED;
    loop {
        let found = host
            .asked(method)
            .into_iter()
            .find(|seen| seen.device_id == device_id);
        if found.is_some() || Instant::now() >= limit {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// KR-REQ-20.12: when this computer pairs with its host again while the watcher keeps a healthy
/// session to it, the session of the earlier pairing serves no visit of the later one: the host
/// is asked nothing on it after the replacement, the next visit is made on a new connection as the
/// later pairing, and the earlier connection ends. The later pairing is asked for its checkpoint as
/// itself, and the file no longer holds the earlier pairing's.
///
/// A gate holds a cycle after a visit that is complete and before it asks, so that the pairing is
/// replaced while no request of the earlier pairing is under way, whatever the runner's pace. The
/// case measures no rate, and the earlier pairing's recheck is far off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w6_a_session_of_an_earlier_pairing_serves_no_visit_of_the_pairing_that_replaced_it() {
    let gate = CycleGate::new();
    let at_gate = Arc::clone(&gate);
    let watched = Watched::start_with(Step::Checkpoint(a_checkpoint(1, 1)), W6_RATES, move || {
        at_gate.pass()
    })
    .await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let (host, device) = (&watched.host, &watched.device);
    let earlier = host.record.clone();
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once a visit found it in contact"
    );
    assert!(
        says(device, &earlier, Acquisition::Told).await,
        "the earlier pairing's checkpoint is kept"
    );
    let kept = connections_with(&host.log(), Method::OwnerConfirmationPending);
    assert_eq!(kept.len(), 1, "one session carries the visits: {kept:?}");
    // A request that the host holds is shown by a visit, which the gate holds before the cycle's
    // ask: the earlier pairing is not due, so the cycle asks nothing of it after the gate.
    gate.arm();
    host.ask_owner();
    assert!(
        gate.reached_within().await,
        "a cycle shows the request that the host holds for its owner"
    );
    let later_id = DeviceId::new(kr_ipc::new_uuid());
    let later = host.pair(&watched.owner_keys, later_id);
    device
        .pairing()
        .hosts
        .record(later.clone())
        .expect("the host is recorded under the pairing that replaces the earlier one");
    let replaced = Instant::now();
    host.script(Step::Checkpoint(a_checkpoint(1, 2)));
    gate.open();
    let visit = asked_as(host, later_id, Method::OwnerConfirmationPending).await;
    let log = host.log();
    let stale = log
        .iter()
        .filter(|seen| {
            seen.device_id == earlier.device_id
                && matches!(seen.event, Event::Asked(_))
                && seen.at > replaced
        })
        .count();
    assert_eq!(
        stale, 0,
        "the host was asked something on the earlier pairing's connection after the replacement"
    );
    assert!(
        visit
            .as_ref()
            .is_some_and(|visit| !kept.contains(&visit.connection)),
        "the next visit is made on a new connection as the later pairing: {visit:?}"
    );
    let ended = ended_connection(host, *kept.first().expect("the earlier connection")).await;
    assert!(ended.is_some(), "the earlier pairing's connection ends");
    let read = asked_as(host, later_id, Method::BackupCheckpoint).await;
    assert!(
        read.is_some(),
        "the later pairing is asked for its checkpoint as itself"
    );
    assert!(
        says(device, &later, Acquisition::Told).await,
        "the later pairing's checkpoint is kept"
    );
    let stored = std::fs::read_to_string(watched.file()).expect("the file");
    let earlier_id = serde_json::to_string(&earlier.device_id).expect("an identity");
    assert!(
        !stored.contains(&earlier_id),
        "the file still holds the earlier pairing's checkpoint"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: a read that the host never answers holds up neither a review nor another host's
/// checkpoint. The watcher asks on a connection of its own, so the review completes on the kept
/// session while the ask stands; another host's checkpoint is kept while it stands; the ask ends
/// with its connection, no sooner than the schedule's bound and within `AWAITED`; and a host that
/// refuses the watcher's visits is asked nothing. The other host is recorded once the hung ask
/// stands.
///
/// The schedule's bound, `attempt_within`, is a timer that the attempt sets before it dials, so the
/// connection that carries the ask, which the host counts from its handshake, lives no shorter than
/// the bound less the dial, for which `DIAL_SLACK` leaves room. The connection has no upper bound
/// on its life. It ends when the runtime fires the timer and the host sees the connection closed,
/// and on a busy runner that time has no limit that a bound could hold to; an end that comes late
/// breaks no rule. The case asserts that the end comes within `AWAITED`, which is longer than
/// `attempt_within`, so a watcher that does not end the ask exceeds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w3_a_hung_read_holds_up_neither_a_review_nor_another_hosts_checkpoint() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let hung = started(&owner_keys, "the hung host").await;
    let other = started(&owner_keys, "the other host").await;
    let refused = started(&owner_keys, "the refused host").await;
    assert!(
        hung.is_some() && other.is_some() && refused.is_some(),
        "a scripted host did not start within {AWAITED:?}"
    );
    let (hung, other, refused) = (
        hung.expect("the hung host started"),
        other.expect("the other host started"),
        refused.expect("the refused host started"),
    );
    hung.script(Step::Silent);
    other.script(Step::Checkpoint(a_checkpoint(2, 1)));
    refused.script_pending(Pending::PermissionDenied);
    hung.ask_owner();
    let data = tempfile::tempdir().expect("a directory");
    let device = support::scripted::owner_device(&hung, &owner_keys, data.path());
    device
        .pairing()
        .hosts
        .record(refused.record.clone())
        .expect("the host is recorded");
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        WATCH_RATES,
        || {},
    );
    watcher.start();
    let request = listed_within(&watcher, "the hung host").await;
    assert!(
        request.is_some(),
        "the request that the hung host holds for its owner is listed"
    );
    let request = request.expect("the request is listed");

    let held = asks(&hung, Method::BackupCheckpoint, 1).await;
    assert!(
        !held.is_empty(),
        "the hung host is asked for its checkpoint once a visit found it in contact"
    );
    let attempt = held[0].connection;
    // The other host is recorded only now that the hung ask stands, so that its first ask is made
    // while the hung one is held, and a lock that the reads share could not have been taken by it
    // first.
    device
        .pairing()
        .hosts
        .record(other.record.clone())
        .expect("the host is recorded");
    // The review is done well before the bound that ends the hung ask.
    let before_the_bound = WATCH_RATES
        .attempt_within
        .saturating_sub(Duration::from_secs(1));
    let outcome = reviewed_within(&watcher, &request.reference, before_the_bound).await;
    assert_eq!(
        outcome,
        Some(ReviewOutcome::Confirmed),
        "the review completes on the kept session while the ask stands"
    );
    assert_eq!(hung.completions().len(), 1, "the host took the completion");
    assert_eq!(
        support::in_contact_with(&device, "the hung host"),
        Some(true),
        "a host whose ask stands is still in contact"
    );
    let other_told = says(&device, &other.record, Acquisition::Told).await;
    let log = hung.log();
    assert!(other_told, "the other host's checkpoint is kept");
    assert!(
        !log.iter()
            .any(|seen| seen.connection == attempt && seen.event == Event::Ended),
        "the other host's checkpoint was kept only after the hung ask ended"
    );
    let visits = connections_with(&log, Method::OwnerConfirmationPending);
    let completions = connections_with(&log, Method::OwnerConfirmationComplete);
    assert!(
        !visits.contains(&attempt) && !completions.contains(&attempt),
        "the ask is on a connection that carried a visit or the completion: {attempt}, {visits:?}, {completions:?}"
    );

    let ended = ended_connection(&hung, attempt).await;
    assert!(ended.is_some(), "the hung ask's connection ends");
    let began = hung
        .log()
        .into_iter()
        .find(|seen| seen.connection == attempt && seen.event == Event::Began)
        .expect("the connection began");
    let lived = ended.map_or(Duration::ZERO, |ended| ended.at.duration_since(began.at));
    assert!(
        lived + DIAL_SLACK >= WATCH_RATES.attempt_within,
        "the hung ask's connection ended after {lived:?}, sooner than {:?}",
        WATCH_RATES.attempt_within
    );

    assert!(
        !refused.asked(Method::OwnerConfirmationPending).is_empty(),
        "the host that refuses the visits is visited"
    );
    assert_ne!(
        support::in_contact_with(&device, "the refused host"),
        Some(true)
    );
    assert!(
        refused.asked(Method::BackupCheckpoint).is_empty(),
        "a host whose visit is refused is asked for no checkpoint"
    );
    let stopped = (
        host_stopped(hung).await,
        host_stopped(other).await,
        host_stopped(refused).await,
    );
    assert_eq!(
        stopped,
        (true, true, true),
        "a scripted host did not stop within {AWAITED:?}: the hung host, the other, the refused"
    );
}

/// The rates of the case that holds a cycle: a delay after an empty answer that no pause between
/// two cycles reaches, and no look at a pairing that holds a checkpoint within the case.
const HELD_CYCLE_RATES: Rates = Rates {
    empty_every: Duration::from_secs(2),
    recheck_every: Duration::from_secs(60),
    ..WATCH_RATES
};

/// A barrier for a cycle of the watcher. The `changed` callback runs on the thread of the cycle,
/// inside the visit that shows a changed list, so a callback that waits holds the cycle there. Once
/// the case has armed the gate, the first call waits until the case opens it, or until `AWAITED`
/// has passed; every other call returns at once.
struct CycleGate {
    state: Mutex<GateState>,
    opened: Condvar,
}

/// Whether the case armed the gate, whether a call has reached it, and whether the case has opened
/// it.
#[derive(Default)]
struct GateState {
    armed: bool,
    reached: bool,
    open: bool,
}

impl CycleGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState::default()),
            opened: Condvar::new(),
        })
    }

    /// From now on the first call waits at the gate.
    fn arm(&self) {
        self.state.lock().expect("the gate").armed = true;
    }

    /// The watcher's `changed` callback.
    fn pass(&self) {
        let mut state = self.state.lock().expect("the gate");
        if !state.armed || state.reached {
            return;
        }
        state.reached = true;
        let _released = self
            .opened
            .wait_timeout_while(state, AWAITED, |state| !state.open)
            .expect("the gate");
    }

    /// Whether the cycle has reached the gate, once it has or once `AWAITED` has passed.
    async fn reached_within(&self) -> bool {
        let limit = Instant::now() + AWAITED;
        loop {
            let reached = self.state.lock().expect("the gate").reached;
            if reached || Instant::now() >= limit {
                return reached;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Lets the cycle go on.
    fn open(&self) {
        self.state.lock().expect("the gate").open = true;
        self.opened.notify_all();
    }
}

/// The requests for `method` that the host logged on connections it authenticated as `device_id`,
/// once there are `count` of them, or once `AWAITED` has passed.
async fn asks_by(
    host: &ScriptedHost,
    device_id: DeviceId,
    method: Method,
    count: usize,
) -> Vec<Seen> {
    let limit = Instant::now() + AWAITED;
    loop {
        let asked: Vec<Seen> = host
            .asked(method)
            .into_iter()
            .filter(|seen| seen.device_id == device_id)
            .collect();
        if asked.len() >= count || Instant::now() >= limit {
            return asked;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether `host` stopped within `AWAITED`: it ends its connections and the tasks that served them.
async fn host_stopped(host: ScriptedHost) -> bool {
    tokio::time::timeout(AWAITED, host.stop()).await.is_ok()
}

/// KR-REQ-20.12: a cycle that took its list of hosts before a pairing replaced the earlier one does
/// not remove the delay of the pairing that replaced it. The earlier pairing holds a checkpoint, so
/// the cycle's own ask of it is refused by the schedule. The cycle waits inside its visit of the
/// earlier pairing; a review refreshes the later pairing, whose first ask is answered at once, that
/// the host published nothing, and kept, so that the later pairing is due after the delay; then the
/// cycle goes on and prunes against its list, which holds the earlier pairing only. The next cycle
/// visits the later pairing, and the host is asked again no sooner than the delay after the first
/// ask. A prune that removed the later pairing's entry would lose the delay, and the host would be
/// asked again at that visit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cycle_that_took_its_list_earlier_removes_no_delay_of_a_pairing_made_since() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = started(&owner_keys, "a scripted host").await;
    assert!(
        host.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let host = host.expect("the scripted host started");
    host.script(Step::Checkpoint(a_checkpoint(1, 1)));
    let data = tempfile::tempdir().expect("a directory");
    let device = support::scripted::owner_device(&host, &owner_keys, data.path());
    let gate = CycleGate::new();
    let at_gate = Arc::clone(&gate);
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        HELD_CYCLE_RATES,
        move || at_gate.pass(),
    );
    watcher.start();
    assert!(
        says(&device, &host.record, Acquisition::Told).await,
        "the earlier pairing's checkpoint is kept"
    );
    // A second visit means that the first cycle, whose end may call `changed`, is over.
    let visited = host.asked(Method::OwnerConfirmationPending).len();
    let more = asks(&host, Method::OwnerConfirmationPending, visited + 1).await;
    assert!(more.len() > visited, "a second cycle visits the host");
    host.script(Step::NothingPublished);
    gate.arm();
    host.ask_owner();
    let reached = gate.reached_within().await;
    assert!(
        reached,
        "the cycle shows the request that the earlier pairing's host holds"
    );
    let request = listed_within(&watcher, "a scripted host").await;
    assert!(request.is_some(), "the request is listed");
    let request = request.expect("the request is listed");
    let later_id = DeviceId::new(kr_ipc::new_uuid());
    let later = host.pair(&owner_keys, later_id);
    device
        .pairing()
        .hosts
        .record(later.clone())
        .expect("the host is recorded under the pairing that replaces the earlier one");
    let outcome = reviewed_within(&watcher, &request.reference, AWAITED).await;
    assert!(outcome.is_some(), "the review of the later pairing ends");
    let first = asks_by(&host, later_id, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the review's refresh asks the host for the later pairing's checkpoint"
    );
    assert!(
        says(&device, &later, Acquisition::NothingPublished).await,
        "the later pairing's first answer, that the host published nothing, is kept"
    );
    let visits = asks_by(&host, later_id, Method::OwnerConfirmationPending, 0)
        .await
        .len();
    gate.open();
    let next = asks_by(
        &host,
        later_id,
        Method::OwnerConfirmationPending,
        visits + 1,
    )
    .await;
    assert!(
        next.len() > visits,
        "the next cycle visits the later pairing: {visits} visits, then {}",
        next.len()
    );
    let asked = asks_by(&host, later_id, Method::BackupCheckpoint, 2).await;
    assert!(asked.len() >= 2, "the later pairing is asked again");
    // The delay counts from the answer, which comes after its ask: the gap between the two asks is
    // at least the delay.
    let gap = asked[1].at.duration_since(asked[0].at);
    assert!(
        gap >= HELD_CYCLE_RATES.empty_every,
        "the host was asked again {gap:?} after the first ask, sooner than {:?}",
        HELD_CYCLE_RATES.empty_every
    );
    assert!(
        host_stopped(host).await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: the person may forget a host while the ceremony of a review waits for them, and
/// the review then makes no closing visit to it. The watcher makes one cycle only, the review is
/// held at its ceremony, the host is forgotten, and the ceremony is let through: the host is asked
/// for what it holds open no more often than before the ceremony ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_visits_no_host_that_was_forgotten_while_the_person_confirmed() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = started(&owner_keys, "a scripted host").await;
    assert!(
        host.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let host = host.expect("the scripted host started");
    host.ask_owner();
    let data = tempfile::tempdir().expect("a directory");
    let device = support::scripted::owner_device(&host, &owner_keys, data.path());
    let ceremony = GatedCeremony::new();
    // One cycle: the next one is an hour away.
    let rates = Rates {
        visit_every: Duration::from_secs(3600),
        ..WATCH_RATES
    };
    let watcher = Owner::with_rates(Arc::clone(&device), ceremony.clone(), rates, || {});
    watcher.start();
    let request = listed_within(&watcher, "a scripted host").await;
    assert!(request.is_some(), "the request is listed");
    let reference = request.expect("the request is listed").reference;
    let review = tokio::spawn({
        let watcher = Arc::clone(&watcher);
        async move { watcher.review(&reference).await }
    });
    let asked_person = tokio::time::timeout(AWAITED, ceremony.started.notified()).await;
    assert!(
        asked_person.is_ok(),
        "the person is asked to confirm the request within {AWAITED:?}"
    );
    device
        .pairing()
        .hosts
        .forget(host.record.host_device_id)
        .expect("the host is forgotten");
    let before = host.asked(Method::OwnerConfirmationPending).len();
    ceremony.gate.add_permits(1);
    let ended = tokio::time::timeout(AWAITED, review).await;
    assert!(
        ended.is_ok(),
        "the review ends within {AWAITED:?} of the person's answer"
    );
    let after = host.asked(Method::OwnerConfirmationPending).len();
    assert_eq!(
        after, before,
        "the review visited the host that was forgotten while the person confirmed"
    );
    assert!(
        host_stopped(host).await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// The most checkpoints that the file holds for the endpoint of one host: the file's own bound,
/// which a host cannot fill by naming more archives.
const MOST_PER_HOST: u8 = 16;

/// The time that the settles of a seed write for `taken_at`.
const SEEDED_AT_MS: u64 = 1_790_000_000_000;

/// How many visits the case with a checkpoints file that cannot be looked at waits for: enough for
/// two failed attempts at `WATCH_RATES`.
const UNLOOKABLE_VISITS: usize = 10;

/// How long the list of hosts stays unreadable in the case that breaks it: eight visits long, and
/// shorter than the third delay of `BACK_OFF`.
const HOSTS_UNREADABLE: Duration = Duration::from_millis(400);

/// This computer as the owner of one scripted host, with the files in place that a case sets up
/// before the watcher runs. [`Unwatched::watch`] starts the watcher at the rates the case names.
struct Unwatched {
    host: ScriptedHost,
    device: Arc<Device>,
    owner_keys: DeviceKeys,
    _data: tempfile::TempDir,
}

impl Unwatched {
    /// The owner of a host that started within `AWAITED`, answering `script`, or none.
    async fn start(script: Step) -> Option<Self> {
        let owner_keys = DeviceKeys::generate().expect("keys");
        let host = started(&owner_keys, "a scripted host").await?;
        host.script(script);
        let data = tempfile::tempdir().expect("a directory");
        let device = support::scripted::owner_device(&host, &owner_keys, data.path());
        Some(Self {
            host,
            device,
            owner_keys,
            _data: data,
        })
    }

    /// The file that the settles write.
    fn file(&self) -> std::path::PathBuf {
        self.device
            .pairing()
            .hosts
            .directory()
            .join("checkpoints.json")
    }

    /// Forgets the record that the host was recorded with, settles each of `checkpoints` under it,
    /// and records a pairing of the same host that replaces it. The file then holds the checkpoints
    /// for the host's endpoint and producer, the replacing pairing has no entry of its own, and the
    /// settles wrote no `told` entry: a record that `hosts.json` does not list is superseded, after
    /// the checkpoint it named was taken.
    fn seeded_under_an_earlier_pairing(&self, checkpoints: &[HostCheckpoint]) -> PairedHost {
        let earlier = self.host.record.clone();
        assert!(
            self.device
                .forget_host(kr_client::pairing::checkpoint::PairingId::of(&earlier))
                .is_ok(),
            "the earlier pairing is forgotten"
        );
        let settles = self.device.pairing().hosts.checkpoints();
        for checkpoint in checkpoints {
            let settled = settles.settle_checkpoint(
                &earlier,
                &kr_client::pairing::checkpoint::Answer::Checkpoint(checkpoint.clone()),
                SEEDED_AT_MS,
            );
            assert!(
                matches!(settled, Err(Unsettled::Superseded)),
                "a record that is no current pairing takes its checkpoint and is superseded"
            );
        }
        let later = self
            .host
            .pair(&self.owner_keys, DeviceId::new(kr_ipc::new_uuid()));
        self.device
            .pairing()
            .hosts
            .record(later.clone())
            .expect("the host is recorded under the pairing that replaces the earlier one");
        later
    }

    /// Starts the watcher at `rates`.
    fn watch(self, rates: Rates) -> Watched {
        let watcher = Owner::with_rates(
            Arc::clone(&self.device),
            StubCeremony::answering(CeremonyOutcome::Confirmed),
            rates,
            || {},
        );
        watcher.start();
        Watched {
            host: self.host,
            device: self.device,
            owner_keys: self.owner_keys,
            _watcher: watcher,
            _data: self._data,
        }
    }
}

/// KR-REQ-20.12: a settle that fails because the file holds no room for a new checkpoint of the
/// host's endpoint leaves the pairing owed, and the host is asked again at growing gaps. The file
/// holds sixteen archives of the host, which is all one endpoint may hold, under an earlier pairing
/// of the same host; the host then names a seventeenth. Each of at least four asks reaches the host
/// and fails at the settle, and the three gaps are no shorter than their delays, so that a settle
/// that failed for want of room is not read as one that settled and waits for a recheck. Once the
/// host names an archive that the file holds, at a higher generation, the next ask settles.
///
/// The rule is a floor, so the case asserts floors: each gap is no shorter than its delay, and the
/// fourth ask comes within `AWAITED`. No gap has an upper bound. A gap is its delay and the time
/// that the watcher's task, the host's task and the dial took on top of it, and on a busy runner
/// that time has no limit that a gap could be held to; a gap that is longer than its delay breaks
/// no rule. The schedule's own cases prove the delays and their doubling on instants that they
/// give it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w2_a_settle_that_finds_the_file_full_is_asked_again_at_growing_gaps() {
    let unwatched = Unwatched::start(Step::NothingPublished).await;
    assert!(
        unwatched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let unwatched = unwatched.expect("the scripted host started");
    let held: Vec<HostCheckpoint> = (1..=MOST_PER_HOST)
        .map(|archive| a_checkpoint(archive, 1))
        .collect();
    let later = unwatched.seeded_under_an_earlier_pairing(&held);
    assert_eq!(
        state_of(&unwatched.device, &later),
        Acquisition::Owed,
        "the pairing owes a checkpoint before the watcher starts"
    );
    let seeded = std::fs::read(unwatched.file()).expect("the seeded file");
    unwatched
        .host
        .script(Step::Checkpoint(a_checkpoint(MOST_PER_HOST + 1, 1)));
    let watched = unwatched.watch(WATCH_RATES);
    let (host, device) = (&watched.host, &watched.device);
    let asked = asks(host, Method::BackupCheckpoint, 4).await;
    assert!(
        asked.len() >= 4,
        "the host is asked again after each settle that fails: {} asks",
        asked.len()
    );
    let spaced = gaps(&asked);
    assert!(
        spaced
            .iter()
            .zip(BACK_OFF)
            .all(|(gap, delay)| *gap >= delay),
        "a gap is shorter than its delay {BACK_OFF:?}: {spaced:?}"
    );
    assert_eq!(
        state_of(device, &later),
        Acquisition::Owed,
        "a settle that fails leaves the pairing owed"
    );
    assert_eq!(
        std::fs::read(watched.file()).expect("the file"),
        seeded,
        "a settle that fails writes nothing"
    );
    host.script(Step::Checkpoint(a_checkpoint(1, 2)));
    assert!(
        says(device, &later, Acquisition::Told).await,
        "a checkpoint of an archive that the file holds, at a higher generation, is settled"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: a checkpoints file that cannot be looked at, here a directory where the file is,
/// sends no request to the host while it stands, and the host is asked once the directory is gone.
/// The case asserts an order and an event: the ask comes after the directory is removed, and within
/// `AWAITED`, which only a watcher that does not ask again exceeds. The time from the removal to the
/// ask has no upper bound. The ask waits for the next cycle of visits and for the delay that the
/// failed looks left, then dials and sends, and on a busy runner that time has no limit that a
/// bound could hold to. The case shows no lower bound on that ask: a failed look sends nothing, so
/// no instant in the host's log marks the delay that the look held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w12_a_checkpoints_file_that_cannot_be_looked_at_sends_no_request_until_it_can() {
    let unwatched = Unwatched::start(Step::Checkpoint(a_checkpoint(1, 1))).await;
    assert!(
        unwatched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let unwatched = unwatched.expect("the scripted host started");
    let blocked = unwatched.file();
    std::fs::create_dir(&blocked).expect("a directory stands where the file is");
    let watched = unwatched.watch(WATCH_RATES);
    let (host, device) = (&watched.host, &watched.device);
    let visits = asks(host, Method::OwnerConfirmationPending, UNLOOKABLE_VISITS).await;
    assert!(
        visits.len() >= UNLOOKABLE_VISITS,
        "the host is visited while the file cannot be looked at: {} visits",
        visits.len()
    );
    assert!(
        host.asked(Method::BackupCheckpoint).is_empty(),
        "the host was asked for its checkpoint while the file could not be looked at"
    );
    // Taken before the removal, so that an ask made at once after it is not taken for one that
    // came first when this task is slow to run the next line.
    let removed = Instant::now();
    std::fs::remove_dir(&blocked).expect("the directory is removed");
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once the file can be looked at"
    );
    assert!(
        first[0].at >= removed,
        "the host was asked for its checkpoint before the directory was removed"
    );
    assert!(
        says(device, &host.record, Acquisition::Told).await,
        "the checkpoint is kept"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: a list of hosts that cannot be read for a while makes a cycle that visits no host
/// and removes no schedule. An owed host that was asked three times is asked a fourth time no
/// sooner than its delay after the third, whether or not the list was unreadable meanwhile: a cycle
/// that took the failed read for an empty list would have forgotten the host, which is then due at
/// once. The list is overwritten with text that is no list, and written back, so that the file is
/// never absent, which reads as no host. The window with the list broken is several cycles long:
/// the host logs no visit in it after one cycle's slack, and no end of the connection that carried
/// the last visit. The case cannot tell a cycle that did not run from a cycle that read nothing:
/// the cycle timer and the resumption carry that.
///
/// The rule is a floor, so the case asserts a floor: the fourth ask is no sooner than its delay
/// after the third, and it comes within `AWAITED`. The gap has no upper bound. It is the delay and
/// the time that the watcher's task, the host's task and the dial took on top of it, and on a busy
/// runner that time has no limit that a gap could be held to; a gap that is longer than its delay
/// breaks no rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w12_a_list_of_hosts_that_cannot_be_read_visits_nothing_and_removes_no_delay() {
    let watched = Watched::start(Step::PermissionDenied).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let (host, device) = (&watched.host, &watched.device);
    let asked = asks(host, Method::BackupCheckpoint, 3).await;
    assert!(
        asked.len() >= 3,
        "an owed host that refuses is asked again: {} asks",
        asked.len()
    );
    let hosts_file = device.pairing().hosts.directory().join("hosts.json");
    let records = std::fs::read(&hosts_file).expect("the list of hosts");
    let kept = host
        .asked(Method::OwnerConfirmationPending)
        .last()
        .map(|seen| seen.connection);
    assert!(kept.is_some(), "the host is visited before the list breaks");
    let kept = kept.expect("a visit was logged");
    let broken = Instant::now();
    std::fs::write(&hosts_file, b"{").expect("the list of hosts is broken");
    tokio::time::sleep(HOSTS_UNREADABLE).await;
    let mended = Instant::now();
    std::fs::write(&hosts_file, &records).expect("the list of hosts is written back");
    // A visit that a cycle began before it read the broken list may be logged one cycle later.
    let counted_from = broken + WATCH_RATES.visit_every;
    let visits = host
        .asked(Method::OwnerConfirmationPending)
        .into_iter()
        .filter(|seen| seen.at > counted_from && seen.at < mended)
        .count();
    assert_eq!(
        visits, 0,
        "the host was visited while the list of hosts could not be read"
    );
    let ended = host.log().into_iter().find(|seen| {
        seen.connection == kept
            && seen.event == Event::Ended
            && seen.at > broken
            && seen.at < mended
    });
    assert!(
        ended.is_none(),
        "the connection that carried the last visit ended while the list of hosts could not be read: {ended:?}"
    );
    let asked = asks(host, Method::BackupCheckpoint, 4).await;
    assert!(
        asked.len() >= 4,
        "the host is asked again once the list of hosts can be read"
    );
    let gap = asked[3].at.duration_since(asked[2].at);
    assert!(
        gap >= BACK_OFF[2],
        "the host was asked again {gap:?} after the third ask, sooner than {:?}",
        BACK_OFF[2]
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// The checkpoints that the file at `path` holds.
fn checkpoints_held(path: &std::path::Path) -> serde_json::Value {
    let bytes = std::fs::read(path).expect("the file");
    let file: serde_json::Value = serde_json::from_slice(&bytes).expect("the file is a record");
    file["checkpoints"].clone()
}

/// Whether the file at `path` holds a checkpoint, once it does or once `AWAITED` has passed.
async fn file_holds_a_checkpoint(path: &std::path::Path) -> bool {
    let limit = Instant::now() + AWAITED;
    loop {
        let held = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|file| {
                file["checkpoints"]
                    .as_array()
                    .is_some_and(|entries| !entries.is_empty())
            });
        if held || Instant::now() >= limit {
            return held;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// KR-REQ-20.12: a host that names another manifest than the one held for the same generation is
/// settled, and is not asked again. The file holds the checkpoint of an archive at a generation,
/// under an earlier pairing of the same host, so that the later pairing owes one; the host names
/// the same archive and generation with another manifest. The answer settles the later pairing and
/// leaves the held checkpoint as it was, and across three rechecks the host is asked no more: the
/// look finds the pairing settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w14_a_host_that_names_another_manifest_for_a_held_generation_is_asked_no_more() {
    let unwatched = Unwatched::start(Step::NothingPublished).await;
    assert!(
        unwatched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let unwatched = unwatched.expect("the scripted host started");
    let held = a_checkpoint(1, 5);
    let later = unwatched.seeded_under_an_earlier_pairing(std::slice::from_ref(&held));
    assert_eq!(
        state_of(&unwatched.device, &later),
        Acquisition::Owed,
        "the pairing owes a checkpoint before the watcher starts"
    );
    let mut other = held.clone();
    other.encrypted_manifest_hash = Digest256::from_bytes([0xee; 32]);
    let before = checkpoints_held(&unwatched.file());
    unwatched.host.script(Step::Checkpoint(other));
    let watched = unwatched.watch(WATCH_RATES);
    let (host, device) = (&watched.host, &watched.device);
    let first = asks(host, Method::BackupCheckpoint, 1).await;
    assert!(
        !first.is_empty(),
        "the host is asked for its checkpoint once a visit found it in contact"
    );
    let told = said_at(device, &later, Acquisition::Told).await;
    assert!(
        told.is_some(),
        "an answer that names another manifest settles the pairing"
    );
    let told = told.expect("the pairing was settled");
    assert_eq!(
        checkpoints_held(&watched.file()),
        before,
        "the checkpoint held is unchanged by an answer that names another manifest"
    );
    // Rechecks run after the settle, so the window of three begins when the case saw the pairing
    // settled, and it counts only once the watcher has visited the host after the window.
    let window_ends = told + WATCH_RATES.recheck_every * 3;
    tokio::time::sleep(window_ends.saturating_duration_since(Instant::now())).await;
    let visited = host
        .asked(Method::OwnerConfirmationPending)
        .iter()
        .filter(|seen| seen.at <= window_ends)
        .count();
    let visits = asks(host, Method::OwnerConfirmationPending, visited + 1).await;
    assert!(
        visits.len() > visited,
        "the watcher did not visit the host after the three rechecks"
    );
    assert_eq!(
        host.asked(Method::BackupCheckpoint).len(),
        1,
        "a pairing whose host named another manifest asked the host again"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// How many of the later pairing's visits the case that holds an answer waits for, to show that the
/// host is asked on no second connection meanwhile.
const LATER_VISITS: usize = 5;

/// Whether what `weak` names is gone, once it is or once `AWAITED` has passed.
async fn gone_within<T>(weak: &Weak<T>) -> bool {
    let limit = Instant::now() + AWAITED;
    loop {
        let gone = weak.upgrade().is_none();
        if gone || Instant::now() >= limit {
            return gone;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether every connection that carried a request for a checkpoint to `host` has ended, once they
/// have, or false once `AWAITED` has passed for one of them.
async fn attempts_ended(host: &ScriptedHost) -> bool {
    loop {
        let connections = connections_with(&host.log(), Method::BackupCheckpoint);
        for connection in &connections {
            if ended_connection(host, *connection).await.is_none() {
                return false;
            }
        }
        if connections_with(&host.log(), Method::BackupCheckpoint) == connections {
            return true;
        }
    }
}

/// KR-REQ-20.12: an answer that comes after the pairing was replaced settles nothing for the
/// replacing pairing. The host holds the earlier pairing's answer; the pairing is forgotten and the
/// host paired again as another identity. While the answer is held the host is asked for its
/// checkpoint on no second connection, whatever the later pairing's visits do. Once the answer is
/// released the earlier pairing's connection ends, the later pairing is asked as itself on a
/// connection of its own, still owes a checkpoint while its own answer is held, and is settled by
/// that answer. The case does not show that the later pairing is asked only after the earlier
/// connection ended, because the host logs that end from a task of its own and the log cannot order
/// it against the next connection's first request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w7_an_answer_that_comes_after_the_pairing_was_replaced_settles_nothing_for_the_later_one()
{
    let watched = Watched::start(Step::Held(Box::new(Step::Checkpoint(a_checkpoint(1, 1))))).await;
    assert!(
        watched.is_some(),
        "the scripted host did not start within {AWAITED:?}"
    );
    let watched = watched.expect("the scripted host started");
    let (host, device) = (&watched.host, &watched.device);
    host.until_withheld(1).await;
    let held = host.asked(Method::BackupCheckpoint);
    assert_eq!(held.len(), 1, "the earlier pairing's ask is held: {held:?}");
    let attempt = held[0].connection;
    assert!(
        device
            .forget_host(kr_client::pairing::checkpoint::PairingId::of(&host.record))
            .is_ok(),
        "the earlier pairing is forgotten"
    );
    let later_id = DeviceId::new(kr_ipc::new_uuid());
    let later = host.pair(&watched.owner_keys, later_id);
    device
        .pairing()
        .hosts
        .record(later.clone())
        .expect("the host is recorded under the pairing that replaces the earlier one");
    let visits = asks_by(
        host,
        later_id,
        Method::OwnerConfirmationPending,
        LATER_VISITS,
    )
    .await;
    assert!(
        visits.len() >= LATER_VISITS,
        "the later pairing is visited while the earlier ask is held: {} visits",
        visits.len()
    );
    let log = host.log();
    let attempts = connections_with(&log, Method::BackupCheckpoint);
    assert_eq!(
        attempts,
        BTreeSet::from([attempt]),
        "a second connection asked for the checkpoint while the earlier ask was held"
    );
    assert!(
        !log.iter()
            .any(|seen| seen.connection == attempt && seen.event == Event::Ended),
        "the earlier ask's connection ended before the answer was released"
    );
    let released = Instant::now();
    host.release();
    assert!(
        ended_connection(host, attempt).await.is_some(),
        "the earlier ask's connection ends"
    );
    // The superseded settle still takes the checkpoint that the answer names, so the file shows
    // that the earlier ask is settled. The later pairing's own answer is held, so it owes a
    // checkpoint until the case releases that answer: a settle that is labelled with the later
    // pairing would have told it already.
    assert!(
        file_holds_a_checkpoint(&watched.file()).await,
        "the earlier ask's answer is not taken within {AWAITED:?}"
    );
    assert_eq!(
        state_of(device, &later),
        Acquisition::Owed,
        "the earlier pairing's answer settled the later pairing"
    );
    let first = asked_as(host, later_id, Method::BackupCheckpoint).await;
    assert!(
        first.is_some(),
        "the later pairing is asked for its checkpoint as itself"
    );
    let first = first.expect("the later pairing was asked");
    // The host logs the end of a connection when its own task drops it, which can come after the
    // next connection's first request, so the instant of an end is no bound for what comes after
    // it; the release is, and the held ask above shows that no second connection opens before it.
    assert!(
        first.at >= released,
        "the later pairing was asked before the earlier ask's answer was released"
    );
    assert_ne!(
        first.connection, attempt,
        "the later pairing was asked on the earlier ask's connection"
    );
    host.release();
    assert!(
        says(device, &later, Acquisition::Told).await,
        "the later pairing's own answer settles it"
    );
    assert!(
        watched.stopped().await,
        "the scripted host did not stop within {AWAITED:?}"
    );
}

/// KR-REQ-20.12: a watcher that is dropped ends with its owner, while an ask of its own is held, and
/// the watcher that starts over the same directory asks the pairings that owe a checkpoint at its
/// first visit and no pairing that holds one. One host named a checkpoint, one published nothing and
/// one is owed, its ask held until the first watcher is gone; the second watcher asks the owed host
/// and the host that published nothing once a visit finds each in contact, asks the second again no
/// sooner than `empty_every`, and asks the host whose checkpoint is held no time.
///
/// The second watcher starts with a schedule of its own: the first one would not ask the host that
/// published nothing again for 60 seconds, and the second asks it twice within `AWAITED`. No time
/// between a visit and the ask that follows it has an upper bound. The ask is made after the visit
/// ends, in a task that dials a connection of its own, and on a busy runner the visit, the dial and
/// the task's start have no limit that a bound could hold to. The schedule's own cases prove that
/// a pairing that it has not seen is due at once, on instants that they give it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w11_a_restart_asks_the_pairings_that_owe_a_checkpoint_and_no_settled_one() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let settled = started(&owner_keys, "the settled host").await;
    let empty = started(&owner_keys, "the empty host").await;
    let owed = started(&owner_keys, "the owed host").await;
    assert!(
        settled.is_some() && empty.is_some() && owed.is_some(),
        "a scripted host did not start within {AWAITED:?}"
    );
    let (settled, empty, owed) = (
        settled.expect("the settled host started"),
        empty.expect("the empty host started"),
        owed.expect("the owed host started"),
    );
    settled.script(Step::Checkpoint(a_checkpoint(1, 1)));
    empty.script(Step::NothingPublished);
    owed.script(Step::Held(Box::new(Step::PermissionDenied)));
    let data = tempfile::tempdir().expect("a directory");
    let device = support::scripted::owner_device(&settled, &owner_keys, data.path());
    for host in [&empty, &owed] {
        device
            .pairing()
            .hosts
            .record(host.record.clone())
            .expect("the host is recorded");
    }
    // The first watcher asks the host that published nothing once: its next ask would fall in the
    // cycle that holds the owed host's ask, and an ask of the first watcher that the host has not
    // yet logged would count as the second watcher's.
    let first = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        Rates {
            empty_every: Duration::from_secs(60),
            ..WATCH_RATES
        },
        || {},
    );
    first.start();
    assert!(
        says(&device, &settled.record, Acquisition::Told).await,
        "the first watcher keeps the checkpoint that the host names"
    );
    assert!(
        says(&device, &empty.record, Acquisition::NothingPublished).await,
        "the first watcher keeps that the host published nothing"
    );
    owed.until_withheld(1).await;
    let held = owed.asked(Method::BackupCheckpoint);
    assert_eq!(held.len(), 1, "the owed host's ask is held: {held:?}");
    let weak = Arc::downgrade(&first);
    drop(first);
    assert!(
        gone_within(&weak).await,
        "the watcher is still alive after its owner was dropped, while an ask of its own is held"
    );
    assert!(
        !owed
            .log()
            .iter()
            .any(|seen| seen.connection == held[0].connection && seen.event == Event::Ended),
        "the ask of the dropped watcher ended before the answer was released"
    );
    owed.release();
    owed.script(Step::PermissionDenied);
    let ended = (
        attempts_ended(&settled).await,
        attempts_ended(&empty).await,
        attempts_ended(&owed).await,
    );
    assert_eq!(
        ended,
        (true, true, true),
        "the first watcher's connections did not end within {AWAITED:?}: the settled host, the empty one, the owed one"
    );
    let before = [
        settled.asked(Method::BackupCheckpoint).len(),
        empty.asked(Method::BackupCheckpoint).len(),
        owed.asked(Method::BackupCheckpoint).len(),
    ];
    let visited = [
        settled.asked(Method::OwnerConfirmationPending).len(),
        empty.asked(Method::OwnerConfirmationPending).len(),
        owed.asked(Method::OwnerConfirmationPending).len(),
    ];
    let second = Owner::with_rates(
        Arc::clone(&device),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        WATCH_RATES,
        || {},
    );
    second.start();
    let owed_visits = asks(&owed, Method::OwnerConfirmationPending, visited[2] + 1).await;
    let empty_visits = asks(&empty, Method::OwnerConfirmationPending, visited[1] + 1).await;
    assert!(
        owed_visits.len() > visited[2] && empty_visits.len() > visited[1],
        "the second watcher did not visit the owed host and the host that published nothing"
    );
    let owed_asks = asks(&owed, Method::BackupCheckpoint, before[2] + 1).await;
    let empty_asks = asks(&empty, Method::BackupCheckpoint, before[1] + 2).await;
    assert!(
        owed_asks.len() > before[2],
        "the second watcher asked the owed host nothing"
    );
    assert!(
        empty_asks.len() >= before[1] + 2,
        "the second watcher asked the host that published nothing less than twice"
    );
    // Each ask follows the second watcher's first visit to its host, which the host's own log
    // shows: the ask is made once a visit has found the host in contact.
    assert!(
        owed_asks[before[2]].at >= owed_visits[visited[2]].at,
        "the owed host was asked before the second watcher's first visit"
    );
    assert!(
        empty_asks[before[1]].at >= empty_visits[visited[1]].at,
        "the host that published nothing was asked before the second watcher's first visit"
    );
    let gap = empty_asks[before[1] + 1]
        .at
        .duration_since(empty_asks[before[1]].at);
    assert!(
        gap >= WATCH_RATES.empty_every,
        "the host that published nothing was asked again after {gap:?}, sooner than {:?}",
        WATCH_RATES.empty_every
    );
    let visits = asks(
        &settled,
        Method::OwnerConfirmationPending,
        visited[0] + LATER_VISITS,
    )
    .await;
    assert!(
        visits.len() >= visited[0] + LATER_VISITS,
        "the second watcher visits the host whose checkpoint is held"
    );
    assert_eq!(
        settled.asked(Method::BackupCheckpoint).len(),
        before[0],
        "the second watcher asked a pairing that holds a checkpoint"
    );
    let stopped = (
        host_stopped(settled).await,
        host_stopped(empty).await,
        host_stopped(owed).await,
    );
    assert_eq!(
        stopped,
        (true, true, true),
        "a scripted host did not stop within {AWAITED:?}: the settled host, the empty one, the owed one"
    );
    drop(second);
}

/// KR-REQ-20.12: a host that had published nothing when this computer read it, and publishes a
/// generation afterwards, is asked again and settles to the checkpoint it names, end to end with a
/// real daemon. The daemon holds one key set, as a daemon does in the product, so that it proves
/// its checkpoint with the key its pairing declares, which is the proof that the client's read
/// takes. The file says that the host published nothing, as the client's own read and settle leave
/// it when a device is committed as an owner; the daemon then publishes a generation, and a watcher
/// started after that settles the pairing to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w13_a_host_that_publishes_after_the_first_read_is_asked_again_and_settles() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let started = tokio::time::timeout(WATCHDOG, Host::start_in_one_key_store(&owner_keys)).await;
    assert!(
        started.is_ok(),
        "the stage reached is the daemon's start: it did not start within {WATCHDOG:?}"
    );
    let host = started.expect("the daemon started");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    store_device_keys(&*secrets, "device", &owner_keys).expect("the owner's keys are kept");
    let data = tempfile::tempdir().expect("a directory");
    // The device is made with no change callback: the shared helper's callback holds the device it
    // belongs to, and a device that holds itself outlives the case with its key store.
    let owner = Device::with(
        data.path(),
        support::parts(secrets, Arc::new(host.room.clone())),
        || {},
    )
    .expect("the device opens");
    owner.start();
    support::record_owned(&owner, &host, "the real host");
    let mut owned = owner.read_owner_hosts().expect("the list of hosts is read");
    assert_eq!(owned.len(), 1, "this computer owns the one host");
    let record = owned.remove(0);

    let dial = tokio::time::timeout(WATCHDOG, dialled(&owner, &record)).await;
    assert!(
        dial.is_ok(),
        "the stage reached is the first dial: the daemon took no connection within {WATCHDOG:?}"
    );
    let session = dial.expect("a session to the daemon");
    let read = tokio::time::timeout(WATCHDOG, read_checkpoint(&session, &record)).await;
    assert!(
        read.is_ok(),
        "the stage reached is the first read: the daemon gave no answer within {WATCHDOG:?}"
    );
    let answer = read
        .expect("the first read ended")
        .expect("the host answers the first read");
    assert!(
        matches!(
            answer,
            kr_client::pairing::checkpoint::Answer::NothingPublished
        ),
        "the host has published nothing: {answer:?}"
    );
    assert!(
        owner
            .pairing()
            .hosts
            .checkpoints()
            .settle_checkpoint(&record, &answer, SEEDED_AT_MS)
            .is_ok(),
        "the answer settles the pairing"
    );
    drop(session);
    assert_eq!(
        state_of(&owner, &record),
        Acquisition::NothingPublished,
        "the file says that the host published nothing"
    );

    let service = host.controller().backup();
    let published = backup_seed::SeededBackups::set_up(service).publish(service, 3);
    let watcher = Owner::with_rates(
        Arc::clone(&owner),
        StubCeremony::answering(CeremonyOutcome::Confirmed),
        WATCH_RATES,
        || {},
    );
    watcher.start();
    assert!(
        says_within(&owner, &record, Acquisition::Told, WATCHDOG).await,
        "the stage reached is the watcher's settle: the file says {:?} {WATCHDOG:?} after the \
         host published a generation, where the watcher settles the pairing to it",
        state_of(&owner, &record)
    );
    let kr_client::pairing::checkpoint::Held::Read { entries, owed, .. } =
        owner.pairing().hosts.checkpoints().held_checkpoints()
    else {
        panic!("the checkpoints are readable");
    };
    assert_eq!(owed, 0, "the host has answered");
    assert_eq!(entries.len(), 1, "one archive is held");
    assert_eq!(
        entries[0].archive_id,
        backup_seed::SeededBackups::archive_id()
    );
    assert_eq!(entries[0].service_origin, published.service_origin);
    assert_eq!(entries[0].backup_generation, published.backup_generation);
    assert_eq!(
        entries[0].encrypted_manifest_hash,
        published.encrypted_manifest_hash
    );
    drop(watcher);
    let device = Arc::downgrade(&owner);
    drop(owner);
    assert!(
        gone_within(&device).await,
        "the device is still alive after the watcher and the case dropped it"
    );
    host.stop().await;
}

/// A wait for the pairing screen that runs out says what each question and each dial of the device
/// came to: the first dial reaches the host, the first question put to it is lost, and every dial
/// after it fails, so the pairing stays at `reconnecting` and the report names the error of each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_that_runs_out_says_what_each_question_and_dial_came_to() {
    let owner_keys = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner_keys).await;
    let dials = Arc::new(AtomicUsize::new(0));
    let phone = support::unpaired_phone_behind(&host, support::losing_the_host(Arc::clone(&dials)));
    support::invited_under(
        &phone,
        &host,
        &owner_keys,
        proposal(&[ActionRight::SessionView]),
    )
    .await;

    // The device asks its first question at once and loses it, then waits one, two and four
    // seconds before each next dial, so a wait of eight sees three of them fail.
    let report = phone
        .companion
        .try_reached(Duration::from_secs(8), |state| state["state"] == "paired")
        .await
        .expect_err("a pairing the owner never approves does not end paired");
    let asked = dials.load(Ordering::SeqCst);
    assert!(asked >= 2, "the device dialled again: {report}");
    // The first dial may have ended before the wait began, and then it is not a dial of the wait.
    let failed = asked - 1;
    assert!(
        [asked, failed].iter().any(|counted| {
            report.contains(&format!(
                "dial: {counted} asked, {failed} failed, 0 not answered"
            ))
        }),
        "the report counts the dials: {report}"
    );
    for words in [
        "reconnecting@",
        "pair.status: 1 asked, 1 failed, 0 not answered",
        support::NO_ROUTE,
        support::QUESTION_LOST,
    ] {
        assert!(report.contains(words), "the report has {words:?}: {report}");
    }
    host.stop().await;
}
