//! The computers the account lists reach the page as rows with no key, and no row reaches pairing.
//!
//! The account service is not trusted to say which computers a person may reach. A listed row is
//! information for the person: it adds no invitation, code, key, address or approval, so reading
//! the list dials nothing, starts no attempt, holds no invitation and changes no pairing. The
//! device is this crate's own, on the mock runtime with the commands the page calls; the service is
//! a stand-in that answers the list and counts what it was asked.
#![cfg(desktop)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use companion_tauri::account::carrier::{Boxed, Carrier, Ending, Plan, Unavailable};
use companion_tauri::account::{Account, AccountSlot};
use companion_tauri::device::ManagedService;
use companion_tauri::machines::Offering;
use kr_client::pairing::BoxFuture;
use kr_client::pairing::candidate::CandidateRoom;
use kr_client::pairing::paired::{PairedHost, PairedHosts};
use kr_client::pairing::room::{RoomError, RoomSocket};
use kr_client::services::account::{
    AccountService, AccountToken, Client, IssuedGrant, MACHINE_LIST_SCOPE, PendingAuthorisation,
    RefreshToken, SignedInAccount, USAGE_SCOPE,
};
use kr_client::services::machines::OfferedScopes;
use kr_client::services::{
    NullService, ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer,
};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId};
use kr_protocol::pairing::{Locator, NetworkConfig, ProposedGrant, RendezvousOrigin};
use kr_protocol::scalars::{CanonicalSet, Nullable, to_base64url};
use kr_protocol::service::GatewayOrigin;
use serde_json::json;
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

/// A device that carries no sign-in: the list is what is under test, not the ceremony.
struct NoCarrier;

impl Carrier for NoCarrier {
    fn plan(&self) -> Boxed<'_, Result<Plan, Unavailable>> {
        Box::pin(async { Err(Unavailable::NoReturningBrowser) })
    }

    fn carry<'a>(
        &'a self,
        _plan: &'a Plan,
        _url: String,
        _pending: &'a mut PendingAuthorisation,
        _cancel: watch::Receiver<bool>,
    ) -> Boxed<'a, Ending> {
        Box::pin(async { Ending::Cancelled })
    }
}

/// The scopes the stand-in service says it offers: the list's.
struct OffersTheList;

impl Offering for OffersTheList {
    fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
        let document = json!({ "scopes_supported": [MACHINE_LIST_SCOPE] }).to_string();
        Box::pin(async move { OfferedScopes::from_metadata(document.as_bytes()) })
    }
}

/// A service that answers every read with one list and keeps what it was asked.
#[derive(Debug)]
struct ListService {
    list: String,
    asked: Mutex<Vec<(&'static str, String)>>,
}

impl ListService {
    fn answering(list: String) -> Arc<Self> {
        Arc::new(Self {
            list,
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<(&'static str, String)> {
        self.asked.lock().expect("the record").clone()
    }
}

impl ServiceHttp for ListService {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        _body: &'a [u8],
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.asked
            .lock()
            .expect("the record")
            .push(("POST", url.to_owned()));
        Box::pin(async {
            Ok(ServiceHttpAnswer {
                status: 200,
                body: br#"{"ok":true,"data":{}}"#.to_vec(),
            })
        })
    }

    fn get_json<'a>(
        &'a self,
        url: &'a str,
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.asked
            .lock()
            .expect("the record")
            .push(("GET", url.to_owned()));
        let body = self.list.clone().into_bytes();
        Box::pin(async move { Ok(ServiceHttpAnswer { status: 200, body }) })
    }
}

/// The record a device keeps of a host it is paired with, made from keys of its own: nothing here
/// reaches the host.
fn pairing_record() -> PairedHost {
    let keys = DeviceKeys::generate().expect("keys").public_keys();
    PairedHost {
        host_device_id: DeviceId::new(kr_ipc::new_uuid()),
        host_key_revision: DeviceKeyRevision::new(1),
        host_endpoint_id: keys.transport,
        host_keys: keys,
        network_config: NetworkConfig::empty(),
        device_id: DeviceId::new(kr_ipc::new_uuid()),
        grant_id: GrantId::new(kr_ipc::new_uuid()),
        proposed_grant: ProposedGrant {
            parent_grant_id: Nullable::null(),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: CanonicalSet::new(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: true,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        },
        name: Some("a paired computer".to_owned()),
        paired_at_ms: 1,
        device_key_revision: DeviceKeyRevision::new(1),
    }
}

/// One row of the service's list: the computer's key and its endpoint, and a listing made from `n`.
fn row(n: u8, host_key: &[u8], endpoint: &[u8]) -> String {
    row_of_os(n, host_key, endpoint, "macos")
}

/// The same row, for a computer whose platform word is `os`.
fn row_of_os(n: u8, host_key: &[u8], endpoint: &[u8], os: &str) -> String {
    format!(
        r#"{{"listing_id":"{n:08x}-0000-4000-8000-{n:012x}","host_key":"{}","endpoint_id":"{}","os":"{os}","listed_at_ms":{}}}"#,
        to_base64url(host_key),
        to_base64url(endpoint),
        1_790_000_000_000_u64 + u64::from(n),
    )
}

/// The service's whole answer to a read of the list made of `rows`.
fn list_of(rows: &[String]) -> String {
    format!(
        r#"{{"ok":true,"data":{{"machines":[{}],"read_at_ms":1790251200000}}}}"#,
        rows.join(",")
    )
}

/// An account signed in with the scopes given, at a service that offers the list.
async fn signed_in(origin: &GatewayOrigin, scopes: &[&str]) -> Arc<Account> {
    let service: Arc<dyn AccountService> = Arc::new(NullService);
    let tokens = Arc::new(SignedInAccount::new(
        Arc::clone(&service),
        Arc::new(MemoryStore::new()),
        Client::Desktop,
    ));
    tokens
        .commit(
            IssuedGrant {
                access_token: AccountToken::new("an-access-token").expect("a token"),
                expires_in_seconds: 600,
                refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
                scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
                subject: "account-1".to_owned(),
                client: Client::Desktop,
            },
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    let deletion = companion_tauri::account::deletion::never_deleting(origin, &tokens);
    Arc::new(Account::new(
        tokens,
        service,
        origin.clone(),
        Arc::new(NoCarrier),
        Arc::new(|_| {}),
        deletion,
        Arc::new(OffersTheList),
    ))
}

/// The rows of an answer to a read, in the order the page is given them.
fn rows_of(answer: &serde_json::Value) -> &Vec<serde_json::Value> {
    assert_eq!(answer["state"], "listed", "{answer}");
    answer["rows"].as_array().expect("the rows")
}

/// A device paired with one computer, signed in to an account whose service lists three: that
/// computer, one this device holds nothing of, and one that names the pairing's endpoint under
/// another key.
struct Scene {
    companion: support::Companion,
    service: Arc<ListService>,
    paired_key: [u8; 32],
    paired_endpoint: [u8; 32],
    _data: tempfile::TempDir,
}

async fn scene() -> Scene {
    scene_listing(|paired_key, paired_endpoint| {
        list_of(&[
            // A row that is this device's own pairing: its key and its endpoint.
            row(1, paired_key, paired_endpoint),
            // A row that is nothing this device holds.
            row(2, &[0x22; 32], &[0x32; 32]),
            // A row that names a pairing's endpoint under another key: it is dropped.
            row(3, &[0x23; 32], paired_endpoint),
        ])
    })
    .await
}

/// The same device and account, at a service whose answer to a read is `answer` made from the
/// paired computer's key and endpoint.
async fn scene_listing(answer: impl FnOnce(&[u8; 32], &[u8; 32]) -> String) -> Scene {
    let paired = pairing_record();
    let paired_key = *paired.host_keys.authorisation.as_bytes();
    let paired_endpoint = *paired.host_endpoint_id.as_bytes();
    let service = ListService::answering(answer(&paired_key, &paired_endpoint));
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    let mut parts = support::parts(
        Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
        Arc::new(NoRoom),
    );
    parts.managed = Some(ManagedService {
        origin: origin.clone(),
        http: Arc::clone(&service) as Arc<dyn ServiceHttp>,
        pins: None,
        after_the_look: None,
    });
    let data = tempfile::tempdir().expect("a directory");
    // Startup marks existing pairings as seen. A later insert can select the host
    // between the two reads that check what the account commands changed.
    PairedHosts::open(data.path().join(companion_tauri::device::HOSTS_DIRECTORY))
        .expect("the pairing store opens")
        .record(paired)
        .expect("the pairing is recorded");
    let companion = support::Companion::start_with_voice(
        data.path(),
        parts,
        Arc::new(support::NoOwner),
        support::StubIntake::holding("", false)
            as Arc<dyn companion_tauri::pairing::IntakePlatform>,
        companion_tauri::voice::Calls::absent(),
        AccountSlot::ready(signed_in(&origin, &["openid", MACHINE_LIST_SCOPE]).await),
    );
    Scene {
        companion,
        service,
        paired_key,
        paired_endpoint,
        _data: data,
    }
}

/// A row of the account's list adds no invitation, code, key, address or approval, and no row
/// reaches pairing, a grant, a connection or an owner action. Reading the list gives the page rows
/// with no key; the device's link is asked nothing; no attempt starts, no invitation is held and the
/// pairings stand as they were; the service is asked the one read and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_listed_row_reaches_pairing_a_grant_a_connection_or_an_owner_action() {
    // `_data` is named first so the directory of the records outlives the device that reads them: a
    // field left out of this pattern would be dropped at the end of the statement.
    let Scene {
        _data,
        companion,
        service,
        paired_key,
        paired_endpoint,
    } = scene().await;
    let before = companion
        .call("pairing_view", json!({}))
        .expect("the pairing view");
    assert_eq!(
        before["hosts"].as_array().expect("the hosts").len(),
        1,
        "{before}"
    );

    let began = Instant::now();
    let answer = companion
        .call("account_machines", json!({}))
        .expect("the list is read");

    // The page is given the two rows that stayed, with no key, and says which is paired here.
    let rows = rows_of(&answer);
    assert_eq!(rows.len(), 2, "{answer}");
    assert_eq!(rows.iter().filter(|row| row["here"] == true).count(), 1);
    let printed = answer.to_string();
    for secret in [
        to_base64url(&paired_key),
        to_base64url(&paired_endpoint),
        to_base64url(&[0x22; 32]),
        "00000001-0000".to_owned(),
        "00000002-0000".to_owned(),
    ] {
        assert!(!printed.contains(&secret), "{printed}");
    }
    for member in rows.iter().flat_map(|row| row.as_object().expect("a row")) {
        assert!(
            ["reference", "platform", "mark", "here", "listed_at_ms"].contains(&member.0.as_str()),
            "a member the page is not told of: {}",
            member.0
        );
    }

    // Nothing was dialled or asked of a host; the pairing view stands as it was.
    let trace = companion.trace.since(began);
    assert!(
        trace.contains("asked for nothing"),
        "the device's link was asked something: {trace}"
    );
    let after = companion
        .call("pairing_view", json!({}))
        .expect("the pairing view");
    assert_eq!(after["state"], before["state"], "{after}");
    assert_eq!(after["invitation"], before["invitation"], "{after}");
    assert_eq!(after["hosts"], before["hosts"], "{after}");

    // The row that is paired here carries the mark the pairing screen shows for that host.
    let here = rows
        .iter()
        .find(|row| row["here"] == true)
        .expect("the row that is paired here");
    assert_eq!(here["mark"], before["hosts"][0]["mark"], "{answer}");

    // The service was asked the one read and nothing else.
    let asked = service.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0, "GET");
    assert!(asked[0].1.ends_with("/api/machines"), "{}", asked[0].1);
}

/// A remove goes by the reference of a row of the latest read and nothing else: a reference that
/// no read gave sends no request, the reference of a row sends one, and neither changes a pairing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remove_goes_by_a_reference_of_the_latest_read_and_touches_no_pairing() {
    // `_data` is named first so the directory of the records outlives the device that reads them.
    let Scene {
        _data,
        companion,
        service,
        ..
    } = scene().await;
    let before = companion
        .call("pairing_view", json!({}))
        .expect("the pairing view");
    // The device holds one pairing before anything is asked, so the comparison below is of a
    // pairing that stands and not of two empty lists.
    assert_eq!(
        before["hosts"].as_array().expect("the hosts").len(),
        1,
        "{before}"
    );

    // Before any read, and with a reference made up: refused, and no request goes.
    for reference in ["", "000000000000000000000000", "a-made-up-reference"] {
        let refused = companion
            .call("account_machine_remove", json!({ "reference": reference }))
            .expect("the remove answers");
        assert_eq!(refused["state"], "not_listed", "{refused}");
    }
    assert!(service.asked().is_empty(), "{:?}", service.asked());

    // After a read, the reference of a row goes: one request, and the row is forgotten.
    let answer = companion
        .call("account_machines", json!({}))
        .expect("the list is read");
    let reference = rows_of(&answer)[1]["reference"]
        .as_str()
        .expect("a reference")
        .to_owned();
    let removed = companion
        .call("account_machine_remove", json!({ "reference": reference }))
        .expect("the remove answers");
    assert_eq!(removed["state"], "removed", "{removed}");
    let asked = service.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[1].0, "POST");
    assert!(
        asked[1].1.ends_with("/api/machines/remove"),
        "{}",
        asked[1].1
    );
    let again = companion
        .call("account_machine_remove", json!({ "reference": reference }))
        .expect("the remove answers");
    assert_eq!(again["state"], "not_listed", "{again}");
    assert_eq!(service.asked().len(), 2, "no second request went");

    // No pairing changed: the list and its remove are the account's, not the device's.
    let after = companion
        .call("pairing_view", json!({}))
        .expect("the pairing view");
    assert_eq!(
        after["hosts"].as_array().expect("the hosts").len(),
        1,
        "{after}"
    );
    assert_eq!(after["hosts"], before["hosts"], "{after}");
}

/// What the command that reads the account's computers tells the page when the service lists `rows`.
async fn told_for(rows: Vec<String>) -> serde_json::Value {
    // `_data` is named first so the directory of the records outlives the device that reads them.
    let Scene {
        _data, companion, ..
    } = scene_listing(|_, _| list_of(&rows)).await;
    companion
        .call("account_machines", json!({}))
        .expect("the list is read")
}

/// A directory of a service that is not trusted is read whole or not at all: a list that gives a
/// computer's key twice is not shown, though the row before the repeat is good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_that_repeats_a_key_shows_no_computer() {
    // The same two rows with no repeat are shown: the refusal is the repeat's and nothing else's.
    let whole = told_for(vec![
        row(1, &[0x21; 32], &[0x31; 32]),
        row(2, &[0x22; 32], &[0x32; 32]),
    ])
    .await;
    assert_eq!(rows_of(&whole).len(), 2, "{whole}");
    let answer = told_for(vec![
        row(1, &[0x21; 32], &[0x31; 32]),
        row(2, &[0x21; 32], &[0x32; 32]),
    ])
    .await;
    assert_eq!(answer["state"], "could_not_read", "{answer}");
}

/// The same for a listing that appears twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_that_repeats_a_listing_shows_no_computer() {
    let answer = told_for(vec![
        row(1, &[0x21; 32], &[0x31; 32]),
        row(1, &[0x22; 32], &[0x32; 32]),
    ])
    .await;
    assert_eq!(answer["state"], "could_not_read", "{answer}");
}

/// The same for a platform word that is not in its form.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_with_a_platform_word_out_of_its_form_shows_no_computer() {
    for os in ["Mac OS", "", "a.b", "abcdefghijklmnopq"] {
        let answer = told_for(vec![
            row(1, &[0x21; 32], &[0x31; 32]),
            row_of_os(2, &[0x22; 32], &[0x32; 32], os),
        ])
        .await;
        assert_eq!(answer["state"], "could_not_read", "{os:?} {answer}");
    }
}

/// The account view says whether the sign-in holds the right to read the list, apart from the right
/// to read usage: a sign-in made before the list was offered says no, and the page asks for a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_account_view_says_whether_the_sign_in_may_read_the_list() {
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    for (scopes, usage, machines) in [
        (vec!["openid", MACHINE_LIST_SCOPE], false, true),
        (vec!["openid", USAGE_SCOPE], true, false),
        (vec!["openid"], false, false),
    ] {
        let account = signed_in(&origin, &scopes).await;
        let view =
            serde_json::to_value(account.view().await).expect("the view as the page reads it");
        assert_eq!(view["state"], "signed_in", "{view}");
        assert_eq!(view["usage_readable"], usage, "{scopes:?} {view}");
        assert_eq!(view["machines_readable"], machines, "{scopes:?} {view}");
    }
}
