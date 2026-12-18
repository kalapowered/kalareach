//! A host lists itself in the person's account: what its sign-in asks for, and as which client.
//!
//! These cases start a real daemon from a configuration document, with the account services as
//! stand-ins on loopback sockets that speak the account system's wire, and play the person's
//! browser. The service is untrusted for admission, so nothing here shows a listing admitting a
//! device: they show only what the host asks of the account service and what it keeps.

mod net_support;

// A stand-in proxy that records what it is asked, for the case that shows where the listing goes.
#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use connect_proxy::ConnectProxy;
use kr_client::services::AccountToken;
use kr_client::services::account::{
    Client, IssuedGrant, OFFERED_SCOPES_PATH, Redirect, RefreshToken, code_challenge, issuer_of,
};
use kr_client::services::relay::RelayRequestPayload;
use kr_controller::machine_listing::Answer;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::sign::{SigningTranscript, verify};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::ProtocolError;
use kr_protocol::host_account::{
    AccountReport, AccountSignInParams, AccountState, AccountStatusParams,
};
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};
use kr_protocol::ids::ActionId;
use kr_protocol::method::Method;
use kr_protocol::privacy::{PrivacyReport, PrivacySetParams, PrivacyStatusParams};
use kr_protocol::scalars::{
    AuthorisationKey, Digest256, Nonce256, Nullable, Signature64, TimestampMs, from_base64url,
    to_base64url,
};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};
use net_support::{AccountAt, Host};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The code the stand-in exchanges for tokens: the one it sent the browser back with.
const CODE: &str = "the-code";

/// Where the service takes a sign-in's ending.
const REVOKE_PATH: &str = "/auth/oauth2/revoke";

/// Where the service takes the listing of a computer.
const PUBLISH_PATH: &str = "/api/machines/publish";

/// What the service's metadata document says.
#[derive(Clone)]
enum Offers {
    /// A document that lists these scopes.
    These(Vec<&'static str>),
    /// An answer that is not a document.
    Failure,
}

/// One request an account service stand-in was given.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    form: BTreeMap<String, String>,
    /// The request's `Authorization` header, when it had one.
    authorization: Option<String>,
    /// The request's body, whole.
    body: Vec<u8>,
}

/// What an account service stand-in has been told of the sign-in it sent the browser to, and what
/// it has issued.
struct State {
    issuer: String,
    offers: Offers,
    nonce: String,
    challenge: String,
    scope: String,
    client: String,
    issued: u32,
    access: String,
    refresh: String,
}

impl State {
    /// A token answer: the next access token and refresh token, and an identity token when the
    /// answer is to an authorisation code.
    fn issue(&mut self, with_identity: bool) -> serde_json::Value {
        self.issued += 1;
        self.access = format!("access-{}", self.issued);
        self.refresh = format!("refresh-{}", self.issued);
        let mut answer = serde_json::json!({
            "access_token": self.access,
            "token_type": "Bearer",
            "expires_in": 600,
            "refresh_token": self.refresh,
            "scope": self.scope,
        });
        if with_identity {
            let encode = |value: &serde_json::Value| {
                base64::Engine::encode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    serde_json::to_vec(value).expect("json"),
                )
            };
            let now = kr_ipc::now_ms().get() / 1000;
            let claims = serde_json::json!({
                "iss": self.issuer,
                "sub": "account-1",
                "aud": self.client,
                "nonce": self.nonce,
                "iat": now - 5,
                "exp": now + 3600,
            });
            answer["id_token"] = serde_json::Value::String(format!(
                "{}.{}.signature",
                encode(&serde_json::json!({"alg": "RS256", "typ": "JWT"})),
                encode(&claims)
            ));
        }
        answer
    }
}

/// An account service on a loopback socket that records every request it is given and answers its
/// metadata, the token endpoint and the identity read as the account system does.
struct AccountServer {
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    state: Arc<Mutex<State>>,
    /// When there is one, a revocation waits for a permit of it before the service answers.
    gate: Option<Arc<tokio::sync::Semaphore>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for AccountServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl AccountServer {
    async fn start(offers: Offers) -> Self {
        Self::serving(offers, None).await
    }

    /// A service that takes a revocation late: each one waits until [`Self::release_revocations`]
    /// lets it go.
    async fn holding_revocations(offers: Offers) -> Self {
        Self::serving(offers, Some(Arc::new(tokio::sync::Semaphore::new(0)))).await
    }

    async fn serving(offers: Offers, gate: Option<Arc<tokio::sync::Semaphore>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let origin = format!("http://{}", listener.local_addr().expect("an address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(Mutex::new(State {
            issuer: issuer_of(&origin),
            offers,
            nonce: String::new(),
            challenge: String::new(),
            scope: String::new(),
            client: String::new(),
            issued: 0,
            access: String::new(),
            refresh: String::new(),
        }));
        let (record, held) = (Arc::clone(&seen), Arc::clone(&state));
        let waiting = gate.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (record, held) = (Arc::clone(&record), Arc::clone(&held));
                let waiting = waiting.clone();
                tokio::spawn(async move {
                    answer(stream, &record, &held, waiting.as_deref()).await;
                });
            }
        });
        Self {
            origin,
            seen,
            state,
            gate,
            task,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("what was seen").clone()
    }

    /// Lets `count` held revocations go: the service takes them.
    fn release_revocations(&self, count: usize) {
        if let Some(gate) = &self.gate {
            gate.add_permits(count);
        }
    }

    /// How many revocations the service was asked to take.
    fn revocations_asked(&self) -> usize {
        self.seen()
            .iter()
            .filter(|seen| seen.path == REVOKE_PATH)
            .count()
    }

    /// Every listing of a computer the service was sent.
    fn publishes(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.path == PUBLISH_PATH)
            .collect()
    }

    /// How many times the service was asked what it offers.
    fn metadata_reads(&self) -> usize {
        self.seen()
            .iter()
            .filter(|seen| seen.path == OFFERED_SCOPES_PATH)
            .count()
    }

    /// Learns which sign-in the browser was sent to from the address it was sent to.
    fn expect_sign_in(&self, authorise_url: &str) {
        let url = url::Url::parse(authorise_url).expect("an address");
        assert_eq!(url.origin().ascii_serialization(), self.origin);
        let query: BTreeMap<String, String> = url
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let mut state = self.state.lock().expect("the state");
        state.nonce = query["nonce"].clone();
        state.challenge = query["code_challenge"].clone();
        state.scope = query["scope"].clone();
        state.client = query["client_id"].clone();
    }
}

/// Reads one request and answers it as the account system does.
async fn answer(
    mut stream: TcpStream,
    record: &Mutex<Vec<Seen>>,
    state: &Mutex<State>,
    gate: Option<&tokio::sync::Semaphore>,
) {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let (head_end, length) = loop {
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (end + 4, length);
        }
    };
    while bytes.len() < head_end + length {
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&bytes[..head_end]).into_owned();
    let path = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
    let authorization = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_owned())
    });
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(&bytes[head_end..head_end + length])
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
    record.lock().expect("what was seen").push(Seen {
        path: path.clone(),
        form: form.clone(),
        authorization: authorization.clone(),
        body: bytes[head_end..head_end + length].to_vec(),
    });
    if path == REVOKE_PATH
        && let Some(gate) = gate
    {
        gate.acquire()
            .await
            .expect("a gate that stays open")
            .forget();
    }
    let (status, body) = account_answer(state, &path, authorization.as_deref(), &form);
    let body = serde_json::to_vec(&body).expect("json");
    let mut out = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    let _ = stream.write_all(&out).await;
}

/// The account system's answers: its metadata, the token endpoint, the identity read and the
/// revocation.
fn account_answer(
    state: &Mutex<State>,
    path: &str,
    authorization: Option<&str>,
    form: &BTreeMap<String, String>,
) -> (u16, serde_json::Value) {
    let mut state = state.lock().expect("the state");
    let refused = || (400, serde_json::json!({"error": "invalid_grant"}));
    match path {
        OFFERED_SCOPES_PATH => match &state.offers {
            Offers::These(scopes) => (
                200,
                serde_json::json!({"issuer": state.issuer, "scopes_supported": scopes}),
            ),
            Offers::Failure => (500, serde_json::json!({"error": "server_error"})),
        },
        "/auth/oauth2/token" => match form.get("grant_type").map(String::as_str) {
            Some("authorization_code") => {
                let redeemable = form.get("code").map(String::as_str) == Some(CODE)
                    && form.get("redirect_uri").map(String::as_str)
                        == Some(Redirect::Loopback.uri())
                    && form.get("client_id").map(String::as_str) == Some(state.client.as_str())
                    && code_challenge(form.get("code_verifier").map_or("", String::as_str))
                        == state.challenge;
                if redeemable {
                    (200, state.issue(true))
                } else {
                    refused()
                }
            }
            Some("refresh_token")
                if form.get("refresh_token").map(String::as_str)
                    == Some(state.refresh.as_str())
                    && form.get("client_id").map(String::as_str) == Some(state.client.as_str()) =>
            {
                (200, state.issue(false))
            }
            _ => refused(),
        },
        "/auth/oauth2/userinfo" => {
            if authorization != Some(format!("Bearer {}", state.access).as_str()) {
                return (401, serde_json::json!({"error": "invalid_token"}));
            }
            (
                200,
                serde_json::json!({"sub": "account-1", "email": "owner@example.test"}),
            )
        }
        REVOKE_PATH => (200, serde_json::json!({})),
        PUBLISH_PATH => (
            200,
            serde_json::json!({"ok": true, "data": {"state": "listed"}}),
        ),
        _ => (404, serde_json::json!({"error": "not_found"})),
    }
}

fn document(
    voice: Option<&str>,
    relay: Option<&str>,
    storage: Option<&str>,
) -> ConfigurationDocument {
    let some = |origin: Option<&str>| {
        origin.map_or_else(Nullable::null, |origin| Nullable::some(origin.to_owned()))
    };
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.voice.broker_origin = some(voice);
    document.relay.origin = some(relay);
    document.storage.origin = some(storage);
    document
}

/// A host over `document`, with the account service at `managed` standing as the managed one.
async fn host_over(document: &ConfigurationDocument, managed: &AccountServer) -> Host {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        Host::start_with_document_at(&owner, document, AccountAt::Origin(managed.origin.clone()))
            .await;
    // Each sign-in listens on a loopback port the system gives it, so suites do not wait for one
    // another.
    let any = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    host.controller().host_account().listen_on(any);
    host.controller().storage_account().listen_on(any);
    host
}

/// A mutation of the host's own account methods, under a fresh action.
async fn mutate(host: &Host, method: Method) -> Result<ParamsValue, ProtocolError> {
    let target = ActionTarget::environment(host.environment_id);
    host.client()
        .await
        .mutate(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
}

/// A read of where an account stands, at the host's local socket.
async fn report(host: &Host, method: Method) -> Result<AccountReport, ProtocolError> {
    host.client()
        .await
        .request(method, &AccountStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .map(|answer| answer.to_typed().expect("a report"))
}

/// Starts a sign-in and returns the address the browser opens and the one it comes back to.
async fn start_sign_in(host: &Host, sign_in: Method, status: Method) -> (String, String) {
    mutate(host, sign_in).await.expect("the sign-in starts");
    match report(host, status).await.expect("the status reads").state {
        AccountState::WaitingForBrowser {
            authorise_url,
            redirect_address,
            ..
        } => (authorise_url, redirect_address),
        other => panic!("a sign-in waits for the browser: {}", other.name()),
    }
}

/// Waits until no sign-in of the account is waiting or finishing, and returns where it stands.
async fn settled(host: &Host, status: Method) -> AccountReport {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let report = report(host, status).await.expect("the status reads");
            if !matches!(
                report.state,
                AccountState::WaitingForBrowser { .. } | AccountState::Finishing
            ) {
                return report;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the sign-in settles")
}

/// The browser coming back to the daemon with the code the account service gave it.
async fn browser_answers(redirect_address: &str, authorise_url: &str) {
    let url = url::Url::parse(authorise_url).expect("an address");
    let state = url
        .query_pairs()
        .find(|(name, _)| name == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the sign-in names its state");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", CODE)
        .append_pair("state", &state)
        .append_pair("iss", &issuer_of(&url.origin().ascii_serialization()))
        .finish();
    let mut stream = TcpStream::connect(redirect_address)
        .await
        .expect("the daemon listens");
    stream
        .write_all(
            format!("GET /oauth/callback?{query} HTTP/1.1\r\nHost: {redirect_address}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("the answer is sent");
    let mut page = String::new();
    let _ = stream.read_to_string(&mut page).await;
}

/// What an authorisation address asks: the scopes and the client.
fn asked(authorise_url: &str) -> (Vec<String>, String) {
    let url = url::Url::parse(authorise_url).expect("an address");
    let query: BTreeMap<String, String> = url
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    (
        query["scope"].split(' ').map(str::to_owned).collect(),
        query["client_id"].clone(),
    )
}

/// The client of every refresh the service was given.
fn refreshed_as(server: &AccountServer) -> Vec<String> {
    server
        .seen()
        .into_iter()
        .filter(|seen| seen.form.get("grant_type").map(String::as_str) == Some("refresh_token"))
        .map(|seen| seen.form["client_id"].clone())
        .collect()
}

/// Signs the managed host in at `managed` and returns what the sign-in asked for and how many times
/// the service had been asked what it offers when the sign-in showed where the browser goes: the
/// sign-in's own reads, before the host is signed in and its listing keeper asks anything.
async fn signed_in_at(host: &Host, managed: &AccountServer) -> (Vec<String>, String, usize) {
    let (authorise_url, redirect_address) =
        start_sign_in(host, Method::AccountSignIn, Method::AccountStatus).await;
    let reads_by_the_sign_in = managed.metadata_reads();
    managed.expect_sign_in(&authorise_url);
    browser_answers(&redirect_address, &authorise_url).await;
    let after = settled(host, Method::AccountStatus).await;
    assert!(
        matches!(after.state, AccountState::SignedIn { .. }),
        "the sign-in is whole: {}",
        after.state.name()
    );
    let (scopes, client) = asked(&authorise_url);
    (scopes, client, reads_by_the_sign_in)
}

/// A service that offers the publish scope has the host's client, so the host asks as that client
/// and for the scope, and the grant it is given is refreshed as that client: the stand-in refuses
/// a refresh made as another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_offers_the_publish_scope_signs_the_host_in_as_the_hosts_client() {
    let managed = AccountServer::start(Offers::These(vec![
        "openid",
        "voice",
        "relay.lease",
        "machine.publish",
        "machine.list",
    ]))
    .await;
    let host = host_over(
        &document(Some(&managed.origin), Some(&managed.origin), None),
        &managed,
    )
    .await;

    let (scopes, client, _) = signed_in_at(&host, &managed).await;
    assert_eq!(client, Client::Host.id());
    assert!(scopes.iter().any(|scope| scope == "machine.publish"));
    assert!(
        !scopes.iter().any(|scope| scope == "machine.list"),
        "the host never asks for the scope that lists: {scopes:?}"
    );
    assert_eq!(managed.metadata_reads(), 1);

    host.controller()
        .host_account()
        .relay_payer_token(&managed.origin, true)
        .await
        .expect("a token after a refresh");
    assert_eq!(
        refreshed_as(&managed),
        [Client::Host.id()],
        "the first refresh of the grant is made as the host's client"
    );
    host.stop().await;
}

/// A service that does not offer the scope is asked as the desktop's client for what the host
/// asked for before, the sign-in is whole, and its refresh is made as the desktop's client.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_does_not_offer_the_publish_scope_signs_the_host_in_as_the_desktop() {
    for offers in [
        Offers::These(vec!["openid", "voice", "relay.lease"]),
        // The scope that lists is not the scope that publishes.
        Offers::These(vec!["openid", "voice", "relay.lease", "machine.list"]),
        // A read of the offered scopes that fails asks for none and stops nothing.
        Offers::Failure,
    ] {
        let managed = AccountServer::start(offers).await;
        let host = host_over(
            &document(Some(&managed.origin), Some(&managed.origin), None),
            &managed,
        )
        .await;

        let (scopes, client, reads_by_the_sign_in) = signed_in_at(&host, &managed).await;
        assert_eq!(client, Client::Desktop.id());
        for scope in ["machine.publish", "machine.list"] {
            assert!(
                !scopes.iter().any(|asked| asked == scope),
                "no machine scope is asked: {scopes:?}"
            );
        }
        for scope in ["voice", "relay.lease"] {
            assert!(
                scopes.iter().any(|asked| asked == scope),
                "what the host asked for before is still asked: {scopes:?}"
            );
        }
        assert_eq!(
            reads_by_the_sign_in, 1,
            "the sign-in reads what the service offers once"
        );
        // The host's listing keeper, which finds the grant without the publish scope, reads what the
        // service offers to learn whether the scope is one it could have been given: at most once
        // more, whenever its first try comes.
        assert!(
            managed.metadata_reads() <= 2,
            "the service was asked what it offers {} times",
            managed.metadata_reads()
        );

        host.controller()
            .host_account()
            .relay_payer_token(&managed.origin, true)
            .await
            .expect("a token after a refresh");
        assert_eq!(refreshed_as(&managed), [Client::Desktop.id()]);
        host.stop().await;
    }
}

/// The account of a storage service the person runs asks as the desktop's client and for backup
/// storage alone, and does not read what the service offers, whatever that is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_storage_sign_in_asks_as_the_desktop_and_reads_no_offered_scopes() {
    let managed = AccountServer::start(Offers::These(vec!["openid", "machine.publish"])).await;
    let storage = AccountServer::start(Offers::These(vec![
        "openid",
        "backup.write",
        "machine.publish",
    ]))
    .await;
    let host = host_over(
        &document(
            Some(&managed.origin),
            Some(&managed.origin),
            Some(&storage.origin),
        ),
        &managed,
    )
    .await;

    let (authorise_url, _) = start_sign_in(
        &host,
        Method::AccountStorageSignIn,
        Method::AccountStorageStatus,
    )
    .await;
    let (scopes, client) = asked(&authorise_url);
    assert_eq!(client, Client::Desktop.id());
    assert!(scopes.iter().any(|scope| scope == "backup.write"));
    assert!(
        !scopes.iter().any(|scope| scope.starts_with("machine.")),
        "{scopes:?}"
    );
    assert_eq!(storage.metadata_reads(), 0);
    assert_eq!(managed.metadata_reads(), 0);
    host.stop().await;
}

/// The publish token is the signed-in host's, for the publish scope. It carries the account and a
/// name of the sign-in (sixteen characters) that is the same on every read, and it is asked for by
/// that scope. The case holds one sign-in: a sign-in that is replaced during a read is not shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_publish_token_carries_the_account_and_one_sign_in_name_for_the_publish_scope() {
    let managed = AccountServer::start(Offers::These(vec![
        "openid",
        "voice",
        "relay.lease",
        "machine.publish",
    ]))
    .await;
    let host = host_over(
        &document(Some(&managed.origin), Some(&managed.origin), None),
        &managed,
    )
    .await;
    signed_in_at(&host, &managed).await;

    let account = host.controller().host_account();
    let first = account
        .machine_token(&managed.origin)
        .await
        .expect("the publish token");
    let second = account
        .machine_token(&managed.origin)
        .await
        .expect("the publish token again");
    assert_eq!(first.account_id, "account-1");
    assert_eq!(first.generation.len(), 16, "a digest of the grant's name");
    assert_eq!(first.generation, second.generation);
    assert!(
        account
            .token_scopes_asked()
            .iter()
            .any(|scope| scope == "machine.publish"),
        "the token is asked for by the publish scope"
    );
    host.stop().await;
}

/// A sign-in made where the service did not offer the scope holds no publish token, and asking for
/// one sends the service nothing: the sign-in is not refreshed for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_without_the_publish_scope_holds_no_publish_token() {
    let managed = AccountServer::start(Offers::These(vec!["openid", "voice", "relay.lease"])).await;
    let host = host_over(
        &document(Some(&managed.origin), Some(&managed.origin), None),
        &managed,
    )
    .await;
    signed_in_at(&host, &managed).await;

    let refused = host
        .controller()
        .host_account()
        .machine_token(&managed.origin)
        .await
        .expect_err("no publish scope");
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        refreshed_as(&managed).is_empty(),
        "no refresh was made for a scope the grant does not carry"
    );
    host.stop().await;
}

/// No publish token goes to a service other than the account service, to a host that is signed
/// out, or from the account of a storage service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_publish_token_is_handed_to_another_service_or_from_another_account() {
    let managed = AccountServer::start(Offers::These(vec![
        "openid",
        "voice",
        "relay.lease",
        "machine.publish",
    ]))
    .await;
    let storage = AccountServer::start(Offers::These(vec!["openid", "backup.write"])).await;
    let host = host_over(
        &document(
            Some(&managed.origin),
            Some(&managed.origin),
            Some(&storage.origin),
        ),
        &managed,
    )
    .await;

    // Signed out: no token, and the service is asked for nothing.
    let signed_out = host
        .controller()
        .host_account()
        .machine_token(&managed.origin)
        .await
        .expect_err("signed out");
    assert_eq!(
        signed_out.code(),
        kr_protocol::error::ErrorCode::HostNotConfigured
    );

    signed_in_at(&host, &managed).await;
    let account = host.controller().host_account();
    // Another service, which a bearer token is never sent to.
    account
        .machine_token(&storage.origin)
        .await
        .expect_err("a token for the account service only");
    account
        .machine_token("http://127.0.0.1:9")
        .await
        .expect_err("a token for the account service only");
    // The storage account hands out its one scope and no other, signed in or not.
    let from_storage = host
        .controller()
        .storage_account()
        .machine_token(&storage.origin)
        .await
        .expect_err("the storage account hands out backup storage only");
    assert_eq!(
        from_storage.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        storage
            .seen()
            .iter()
            .all(|seen| !seen.path.starts_with("/auth/oauth2/")),
        "the storage service was asked for nothing"
    );
    host.stop().await;
}

/// What the listing keeper reads first, the sign-ins this host holds or still owes an ending for,
/// comes after the recovery of an earlier run. A host that starts with an ending still queued,
/// which the service takes late, names nothing while the service has not taken it, and nothing
/// once it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sign_ins_held_wait_for_a_queued_ending_that_the_service_takes_late() {
    use kr_controller::account::{HostAccount, Service};
    use kr_controller::config::Outbound;

    let managed = AccountServer::holding_revocations(Offers::These(vec![
        "openid",
        "voice",
        "relay.lease",
        "machine.publish",
    ]))
    .await;
    let origin = GatewayOrigin::new(managed.origin.clone()).expect("an origin");
    let temporary = kr_ipc::testing::TempHost::create();
    let environment = temporary.environment();
    environment.create().expect("the environment's directories");
    let opened = kr_crypto::store::open_store_in(&environment.secrets_dir())
        .expect("the daemon's secret store");
    let store: Arc<dyn kr_crypto::store::SecretStore> = Arc::from(opened.store);
    let account = |outbound: Outbound| {
        Arc::new(HostAccount::new(
            Arc::clone(&store),
            temporary.environment_id(),
            environment.runtime_root(),
            Ok(Service::at_origin(&origin, Vec::new(), outbound)),
            None,
        ))
    };

    // A sign-out that could not reach the service leaves its ending queued.
    let earlier = account(Outbound::Closed("the service is not asked".to_owned()));
    earlier
        .keep_for_test(IssuedGrant {
            client: Client::Desktop,
            access_token: AccountToken::new("a-token").expect("a token"),
            expires_in_seconds: 3600,
            refresh_token: RefreshToken::new("a-token-refresh".to_owned()).expect("a token"),
            scopes: vec!["openid".to_owned(), "machine.publish".to_owned()],
            subject: "account-1".to_owned(),
        })
        .await;
    earlier
        .sign_out(&|| Ok(()))
        .await
        .expect("the host signs out");
    drop(earlier);
    assert_eq!(managed.revocations_asked(), 0, "the first run sent nothing");

    // The host starts again over an open route, and its look begins at once.
    let restarted = account(Outbound::Direct);
    let looking = {
        let restarted = Arc::clone(&restarted);
        tokio::spawn(async move { restarted.sign_ins_held().await })
    };
    let mut waited = 0;
    while managed.revocations_asked() == 0 {
        assert!(
            waited < 2_000,
            "the service is never asked to take the ending"
        );
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !looking.is_finished(),
        "the look waits while the service has not taken the ending"
    );
    managed.release_revocations(8);
    let held = tokio::time::timeout(std::time::Duration::from_secs(60), looking)
        .await
        .expect("the look ends once the service has taken the ending")
        .expect("a task")
        .expect("the endings are read");
    assert!(
        held.is_empty(),
        "no sign-in is held after the service took the ending: {held:?}"
    );
}

/// Waits, for at most a minute, for what `wait` waits for.
async fn within<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(60), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}"))
}

/// What the daemon's diagnostics say of this computer's listing.
async fn listing_check(host: &Host) -> DoctorCheck {
    host.doctor()
        .await
        .checks
        .into_iter()
        .find(|check| check.id() == "machine-listing")
        .expect("the diagnostics hold the listing check")
}

/// Where privacy mode stands and what has left the host, as `privacy.status` says.
async fn privacy_status(host: &Host) -> PrivacyReport {
    host.client()
        .await
        .request(Method::PrivacyStatus, &PrivacyStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .expect("privacy mode's report")
        .to_typed()
        .expect("decodes")
}

/// Turns privacy mode on or off, as a person at this machine does, and returns the report the
/// daemon answers with.
async fn privacy_set(host: &Host, enabled: bool) -> PrivacyReport {
    host.client()
        .await
        .mutate(
            Method::PrivacySet,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &PrivacySetParams { enabled },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("privacy mode answers")
        .to_typed()
        .expect("decodes")
}

/// What a privacy report says of this computer's listing in the account.
fn listing_in(report: &PrivacyReport) -> Option<kr_protocol::privacy::PrivacyExported> {
    report
        .exported
        .iter()
        .find(|item| item.kind == "account list")
        .cloned()
}

/// Whether the credential of a request is a signature under `key` over the digest, the method and
/// the service it names.
fn signed_by(key: &AuthorisationKey, origin: &str, credential: &serde_json::Value) -> bool {
    let payload = &credential["payload"];
    let text = |value: &serde_json::Value| value.as_str().expect("a text").to_owned();
    let digest = from_base64url(&text(&payload["body_digest"])).expect("base64url");
    let nonce = from_base64url(&text(&payload["nonce"])).expect("base64url");
    let signature = from_base64url(&text(&credential["signature"])).expect("base64url");
    let covered = RelayRequestPayload {
        body_digest: Digest256::from_bytes(
            <[u8; 32]>::try_from(digest.as_slice()).expect("32 bytes"),
        ),
        gateway_origin: GatewayOrigin::new(origin).expect("an origin"),
        method: text(&payload["method"]),
        nonce: Nonce256::from_bytes(<[u8; 32]>::try_from(nonce.as_slice()).expect("32 bytes")),
        signed_at_ms: TimestampMs::new(
            text(&payload["signed_at_ms"])
                .parse()
                .expect("a whole number of milliseconds"),
        ),
    };
    let transcript = SigningTranscript::from_canonical_bytes(
        ServiceRequestSigner::Host.domain(),
        covered
            .signing_input(ServiceRequestSigner::Host)
            .expect("canonical bytes"),
    )
    .expect("a domain-tagged transcript");
    let signature =
        Signature64::from_bytes(<[u8; 64]>::try_from(signature.as_slice()).expect("64 bytes"));
    verify(key, &transcript, &signature).is_ok()
}

/// A signed-in daemon lists this computer at the account service and nowhere else, as the host that
/// it is, and says so in its diagnostics and in what `privacy.status` and `privacy.set` answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_in_daemon_lists_this_computer_as_the_host_at_the_account_service_alone() {
    let managed = AccountServer::start(Offers::These(vec![
        "openid",
        "voice",
        "relay.lease",
        "machine.publish",
    ]))
    .await;
    let storage = AccountServer::start(Offers::These(vec![
        "openid",
        "backup.write",
        "machine.publish",
    ]))
    .await;
    let host = host_over(
        &document(
            Some(&managed.origin),
            Some(&managed.origin),
            Some(&storage.origin),
        ),
        &managed,
    )
    .await;

    // Signed out, the daemon has told the service nothing and says it lists nothing.
    let before = listing_check(&host).await;
    assert_eq!(before.status, DoctorStatus::NotApplicable);
    assert_eq!(
        before.detail(),
        "This computer is not signed in, so it does not list itself."
    );
    assert_eq!(listing_in(&privacy_status(&host).await), None);
    assert!(managed.publishes().is_empty());

    signed_in_at(&host, &managed).await;
    within("the daemon lists this computer", async {
        while managed.publishes().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let listed = within("the check says the service lists this computer", async {
        loop {
            let check = listing_check(&host).await;
            if check.status == DoctorStatus::Ok {
                return check;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        listed.detail().starts_with("Listed in your account."),
        "{}",
        listed.detail()
    );

    // One request, to the account service, carrying its token and the three members.
    let publishes = managed.publishes();
    assert_eq!(publishes.len(), 1, "one try follows a sign-in");
    let access = managed.state.lock().expect("the state").access.clone();
    assert_eq!(
        publishes[0].authorization.as_deref(),
        Some(format!("Bearer {access}").as_str())
    );
    let sent: serde_json::Value = serde_json::from_slice(&publishes[0].body).expect("a JSON body");
    assert_eq!(
        sent["body"],
        serde_json::json!({
            "account_id": "account-1",
            "endpoint_id": to_base64url(host.endpoint_id().as_bytes()),
            "os": std::env::consts::OS,
        }),
        "the body has the account, the endpoint and the platform and nothing else"
    );

    // The request is signed as the host, with the key the daemon holds.
    let credential = &sent["signature"];
    let key = host.declared_keys().authorisation;
    assert_eq!(credential["signer"], "host");
    assert_eq!(credential["public_key"], to_base64url(key.as_bytes()));
    assert_eq!(credential["payload"]["method"], "machine.publish");
    assert!(
        signed_by(&key, &managed.origin, credential),
        "the credential verifies under the host's key for the account service"
    );
    let other = kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key pair");
    assert!(
        !signed_by(other.public(), &managed.origin, credential),
        "the credential verifies under no other key"
    );

    // The storage service the host also names is sent neither the listing nor a token.
    assert!(
        storage.seen().iter().all(|seen| seen.path != PUBLISH_PATH
            && seen.authorization.as_deref() != Some(format!("Bearer {access}").as_str())),
        "the storage service was sent a listing or the account's token: {:?}",
        storage.seen()
    );

    // What left the computer is listed by `privacy.status` and by the answer of `privacy.set`, as a
    // copy that this host cannot delete.
    let status = privacy_status(&host).await;
    let item = listing_in(&status).expect("privacy status lists what the account service was told");
    assert_eq!(item.reference, "this computer");
    assert!(!item.deletable);
    assert!(
        status
            .unlisted
            .iter()
            .all(|unlisted| unlisted.subsystem != "account list"),
        "{:?}",
        status.unlisted
    );
    assert_eq!(listing_in(&privacy_set(&host, false).await), Some(item));
    host.stop().await;
}

/// The listing of this computer leaves through the proxy the configuration document selects: a proxy
/// that refuses the tunnel leaves the service unreached, and the keeper's try is a failed request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_listing_goes_to_the_account_service_through_the_proxy_the_document_selects() {
    let proxy = ConnectProxy::refusing(403).await;
    let mut named = document(Some("https://account.example.test"), None, None);
    named.network.proxy_url = Nullable::some(proxy.url.clone());
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_with_document(&owner, &named).await;
    // The daemon's own start check asks the proxy once for a tunnel to the first service the
    // document names, which is the account service here. The keeper asks nothing before the host
    // is signed in, so what it asks is what comes after these.
    let at_start = proxy.asked().len();

    host.controller()
        .host_account()
        .keep_for_test(IssuedGrant {
            client: Client::Host,
            access_token: AccountToken::new("an-access-token").expect("a token"),
            expires_in_seconds: 3600,
            refresh_token: RefreshToken::new("a-refresh-token".to_owned()).expect("a token"),
            scopes: ["openid", "voice", "machine.publish"]
                .map(str::to_owned)
                .to_vec(),
            subject: "account-1".to_owned(),
        })
        .await;
    let keeper = host
        .controller()
        .machine_keeper()
        .expect("a host that signs in at a service has a keeper");
    within("the keeper's try ends", async {
        while keeper.observed().last != Some(Answer::Failed) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let asked = proxy.asked();
    let after_the_start = asked.get(at_start..).unwrap_or_default();
    assert!(
        !after_the_start.is_empty(),
        "the keeper asked the proxy after the start check did: {asked:?}"
    );
    assert!(
        after_the_start
            .iter()
            .all(|line| line == "CONNECT account.example.test:443 HTTP/1.1"),
        "what the keeper asked the proxy for is the account service: {asked:?}"
    );
    host.stop().await;
}

/// A daemon whose document names no account service lists nothing: it has made no request for the
/// listing, and it says it is not signed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_signs_in_nowhere_lists_nothing_and_says_it_is_not_signed_in() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_with_document(&owner, &document(None, None, None)).await;
    assert!(
        host.controller()
            .machine_keeper()
            .is_none_or(|keeper| keeper.observed().last.is_none()),
        "no request for the listing was made"
    );
    let check = listing_check(&host).await;
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(
        check.detail(),
        "This computer is not signed in, so it does not list itself."
    );
    assert_eq!(listing_in(&privacy_status(&host).await), None);
    host.stop().await;
}
