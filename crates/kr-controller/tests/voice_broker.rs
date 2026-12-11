//! A host whose configuration names a managed voice broker brokers calls through it, under the
//! account an operator signed in on the host.
//!
//! The daemon is the real one, started from a configuration document that names the broker, and
//! the device is a paired one over a real connection. The broker and the account service are
//! stand-ins on the loopback interface that speak the services' wire, so what these prove is what
//! the daemon sends and what it does with the answers. No test here makes a live provider call.

mod net_support;

#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;

use std::sync::{Arc, Mutex};

use connect_proxy::ConnectProxy;
use kr_client::services::account::{
    AccountToken, Client, IssuedGrant, OFFERED_SCOPES_PATH, Redirect, RefreshToken, code_challenge,
    issuer_of,
};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::ProtocolError;
use kr_protocol::host_account::{
    AccountAttempt, AccountReport, AccountSignInParams, AccountSignInStarted, AccountSignOutParams,
    AccountSignedOut, AccountState, AccountStatusParams, SignInUnavailable,
};
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::{ActionId, EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable};
use kr_protocol::voice::{
    VoiceGrantParams, VoicePrepareParams, VoicePrepareProvider, VoicePrepareResult,
    VoiceStartOutcome, VoiceStartParams, VoiceStartResult, VoiceStopParams,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// How long a mutation over the network asks the host to hold its admission for.
const NETWORK_LIFETIME: DurationMs = DurationMs::new(120_000);

/// One request the stand-in broker received.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    /// The names of the request's headers, in lower case.
    headers: Vec<String>,
    body: serde_json::Value,
    /// How many bytes the request's body held.
    body_bytes: usize,
}

/// Whether `request` is the one read of the service's public metadata that the host's keeper of the
/// account's list makes when the sign-in was not given the scope that lists computers: a GET, with
/// no body, no authorization and no signature.
fn is_the_public_read(request: &Seen) -> bool {
    request.method == "GET"
        && request.path == OFFERED_SCOPES_PATH
        && request.body_bytes == 0
        && request.authorization.is_none()
        && !request
            .headers
            .iter()
            .any(|name| name.contains("signature"))
}

/// What the stand-in account service has issued, and what it will do next.
struct Account {
    /// What the service names as its issuer in every ID token: its own origin and `/auth`.
    issuer: String,
    /// The nonce and the challenge of the sign-in the browser was sent to.
    nonce: String,
    challenge: String,
    /// How many seconds the next token it issues lasts.
    expires_in: u64,
    issued: u32,
    access: String,
    refresh: String,
    /// The family ended: a refresh token presented twice, or the service ending the sign-in.
    ended: bool,
    /// Every refresh token presented to it, in order.
    refreshes: Vec<String>,
    /// Names this service's tokens, so two services' tokens are never alike.
    label: String,
    /// The account the service says is signed in.
    subject: String,
    /// The account the identity read names, when it is not the one the code was issued for.
    userinfo_subject: Option<String>,
    /// A nonce the identity token carries in place of the one the sign-in asked for.
    nonce_override: Option<String>,
    /// Whether a revocation is refused, as a service that cannot be reached refuses it.
    revoke_fails: bool,
    /// Every refresh token revoked at it, in order.
    revoked: Vec<String>,
}

impl Account {
    fn issue(&mut self, with_identity: bool) -> serde_json::Value {
        self.issued += 1;
        self.access = format!("access-{}-{}", self.label, self.issued);
        self.refresh = format!("refresh-{}-{}", self.label, self.issued);
        let mut answer = serde_json::json!({
            "access_token": self.access,
            "token_type": "Bearer",
            "expires_in": self.expires_in,
            "refresh_token": self.refresh,
            "scope": "openid profile email offline_access voice",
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
                "sub": self.subject,
                "aud": Client::Desktop.id(),
                "nonce": self.nonce_override.as_ref().unwrap_or(&self.nonce),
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

/// A request the stand-in holds until the suite lets it go.
struct Hold {
    path: String,
    reached: Arc<tokio::sync::Notify>,
    released: tokio::sync::watch::Receiver<bool>,
    /// What the hold keeps back, and from which requests.
    kind: HoldKind,
    /// Whether a request has been given to a hold that keeps back one request only.
    taken: std::sync::atomic::AtomicBool,
}

/// What a request the stand-in holds is kept back from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HoldKind {
    /// Every request for the path waits before the service decides what to say.
    EveryRequest,
    /// The next request for the path alone waits before the service decides what to say.
    NextRequest,
    /// The next request for the path alone is decided as it arrives, and its answer waits: as a
    /// service that has answered and whose answer is still on its way.
    NextAnswer,
}

/// The suite's end of a held request: when it has arrived, and the way to let it go.
struct Held {
    reached: Arc<tokio::sync::Notify>,
    release: tokio::sync::watch::Sender<bool>,
}

impl Held {
    /// Waits until the request is at the stand-in, not yet answered.
    async fn reached(&self) {
        self.reached.notified().await;
    }

    /// Lets the request be answered.
    fn release(self) {
        let _ = self.release.send(true);
    }
}

/// What the stand-in voice service says of the call its account has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    /// The call is open.
    Open,
    /// The service ended it: the account has no call.
    Ended,
    /// The service cannot answer.
    Unreachable,
}

/// Everything the stand-in services share.
struct Shared {
    seen: Mutex<Vec<Seen>>,
    account: Mutex<Account>,
    holds: Mutex<Vec<Hold>>,
    call: Mutex<Call>,
}

/// A managed voice service and its account service on the loopback interface, as far as their
/// wire goes.
struct Broker {
    origin: String,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Broker {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let listener_port = listener.local_addr().expect("an address").port();
        let origin = format!("http://{}", listener.local_addr().expect("an address"));
        let shared = Arc::new(Shared {
            seen: Mutex::default(),
            holds: Mutex::default(),
            call: Mutex::new(Call::Open),
            account: Mutex::new(Account {
                issuer: issuer_of(&origin),
                nonce: String::new(),
                challenge: String::new(),
                expires_in: 600,
                issued: 0,
                access: String::new(),
                refresh: String::new(),
                ended: false,
                refreshes: Vec::new(),
                label: listener_port.to_string(),
                subject: "account-1".to_owned(),
                userinfo_subject: None,
                nonce_override: None,
                revoke_fails: false,
                revoked: Vec::new(),
            }),
        });
        let record = Arc::clone(&shared);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let record = Arc::clone(&record);
                tokio::spawn(async move {
                    answer(stream, &record).await;
                });
            }
        });
        Self {
            origin,
            shared,
            task,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().expect("what was seen").clone()
    }

    /// Holds the next request for `path` unanswered, after it has been checked, until the returned
    /// handle lets it go.
    fn hold(&self, path: &str) -> Held {
        self.hold_as(path, HoldKind::EveryRequest)
    }

    /// Holds the next request for `path` and no other, unanswered and undecided, until the
    /// returned handle lets it go. A request for `path` that comes after it is not held by it.
    fn hold_the_next(&self, path: &str) -> Held {
        self.hold_as(path, HoldKind::NextRequest)
    }

    /// Holds the answer to the next request for `path` and no other: the service has decided it
    /// as the request arrived, and the answer is sent when the returned handle lets it go.
    fn hold_the_answer_to_the_next(&self, path: &str) -> Held {
        self.hold_as(path, HoldKind::NextAnswer)
    }

    fn hold_as(&self, path: &str, kind: HoldKind) -> Held {
        let reached = Arc::new(tokio::sync::Notify::new());
        let (release, released) = tokio::sync::watch::channel(false);
        self.shared.holds.lock().expect("the holds").push(Hold {
            path: path.to_owned(),
            reached: Arc::clone(&reached),
            released,
            kind,
            taken: std::sync::atomic::AtomicBool::new(false),
        });
        Held { reached, release }
    }

    /// A sign-in the service has issued, as a finished browser sign-in leaves one, whose tokens
    /// last `expires_in` seconds.
    fn issue_grant(&self, expires_in: u64) -> IssuedGrant {
        let mut account = self.shared.account.lock().expect("the account");
        account.expires_in = expires_in;
        let answer = account.issue(false);
        IssuedGrant {
            client: kr_client::services::account::Client::Desktop,
            access_token: AccountToken::new(answer["access_token"].as_str().expect("a token"))
                .expect("a token"),
            expires_in_seconds: expires_in,
            refresh_token: RefreshToken::new(answer["refresh_token"].as_str().expect("a token"))
                .expect("a token"),
            scopes: ["openid", "profile", "email", "offline_access", "voice"]
                .map(str::to_owned)
                .to_vec(),
            subject: "account-1".to_owned(),
        }
    }

    /// Has the service end the account's call, as it does when no client has been on the call for
    /// a while: the account then has no call.
    fn end_the_call(&self) {
        *self.shared.call.lock().expect("the call") = Call::Ended;
    }

    /// Has the service fail to answer what the account's call is doing.
    fn fail_to_say_what_the_call_is_doing(&self) {
        *self.shared.call.lock().expect("the call") = Call::Unreachable;
    }

    /// The service no longer honours the sign-in: its next refresh is refused.
    fn end_the_sign_in(&self) {
        self.shared.account.lock().expect("the account").ended = true;
    }

    /// The access token this service issues as its `n`th.
    fn access(&self, n: u32) -> String {
        format!(
            "access-{}-{n}",
            self.shared.account.lock().expect("the account").label
        )
    }

    /// The refresh token this service issues as its `n`th.
    fn refresh(&self, n: u32) -> String {
        format!(
            "refresh-{}-{n}",
            self.shared.account.lock().expect("the account").label
        )
    }

    /// Has the service refuse revocations, as one that cannot be reached would.
    fn refuse_revocations(&self, refuse: bool) {
        self.shared
            .account
            .lock()
            .expect("the account")
            .revoke_fails = refuse;
    }

    /// The refresh tokens revoked at the service, in order.
    fn revoked(&self) -> Vec<String> {
        self.shared
            .account
            .lock()
            .expect("the account")
            .revoked
            .clone()
    }

    /// Has the identity token carry a nonce the sign-in did not ask for, so its answer is refused.
    fn answer_with_another_nonce(&self) {
        self.shared
            .account
            .lock()
            .expect("the account")
            .nonce_override = Some("a-nonce-nobody-asked-for".to_owned());
    }

    /// Has the identity read name another account than the one the code was issued for.
    fn name_another_account(&self) {
        self.shared
            .account
            .lock()
            .expect("the account")
            .userinfo_subject = Some("account-2".to_owned());
    }

    /// The refresh tokens presented to the service, in order.
    fn refreshes(&self) -> Vec<String> {
        self.shared
            .account
            .lock()
            .expect("the account")
            .refreshes
            .clone()
    }

    /// Tells the stand-in which sign-in the browser was sent to, which is a sign-in at this
    /// service: the daemon opens the authorisation address of the account service it is
    /// configured for.
    fn expect_sign_in(&self, authorise_url: &str) {
        let url = url::Url::parse(authorise_url).expect("an address");
        assert_eq!(url.origin().ascii_serialization(), self.origin);
        let query: std::collections::BTreeMap<String, String> = url
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let mut account = self.shared.account.lock().expect("the account");
        account.nonce = query["nonce"].clone();
        account.challenge = query["code_challenge"].clone();
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads one request and answers it in the services' envelopes.
async fn answer(mut stream: TcpStream, shared: &Shared) {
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
    let method = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or("")
        .to_owned();
    let headers = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name.trim().to_lowercase())
        .collect();
    let authorization = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_owned())
    });
    let raw = &bytes[head_end..head_end + length];
    let body: serde_json::Value = if path.starts_with("/auth/") {
        serde_json::Value::Object(
            url::form_urlencoded::parse(raw)
                .map(|(name, value)| {
                    (
                        name.into_owned(),
                        serde_json::Value::String(value.into_owned()),
                    )
                })
                .collect(),
        )
    } else {
        serde_json::from_slice(raw).unwrap_or_default()
    };
    shared.seen.lock().expect("what was seen").push(Seen {
        method,
        path: path.clone(),
        authorization: authorization.clone(),
        headers,
        body: body.clone(),
        body_bytes: raw.len(),
    });
    // A request the suite holds waits here, after it is recorded, whichever service it is for.
    let held = shared
        .holds
        .lock()
        .expect("the holds")
        .iter()
        .find(|hold| {
            hold.path == path
                && (hold.kind == HoldKind::EveryRequest
                    || !hold.taken.swap(true, std::sync::atomic::Ordering::SeqCst))
        })
        .map(|hold| (Arc::clone(&hold.reached), hold.released.clone(), hold.kind));
    let mut decided = None;
    if let Some((reached, mut released, kind)) = held {
        if kind == HoldKind::NextAnswer && path.starts_with("/auth/") {
            decided = Some(account_answer(
                shared,
                &path,
                authorization.as_deref(),
                &body,
            ));
        }
        reached.notify_one();
        let _ = released.wait_for(|released| *released).await;
    }
    if path.starts_with("/auth/") {
        let (status, answer) = decided
            .unwrap_or_else(|| account_answer(shared, &path, authorization.as_deref(), &body));
        let _ = stream
            .write_all(&response(
                status,
                &serde_json::to_vec(&answer).expect("json"),
            ))
            .await;
        return;
    }
    // The voice service accepts the access token the account service issued last, and no other.
    let unauthenticated = {
        let account = shared.account.lock().expect("the account");
        account.issued > 0
            && authorization.as_deref() != Some(format!("Bearer {}", account.access).as_str())
    };
    if unauthenticated {
        let refusal = br#"{"ok":false,"error":{"code":"UNAUTHENTICATED","message":"No."}}"#;
        let _ = stream.write_all(&response(401, refusal)).await;
        return;
    }
    let call = *shared.call.lock().expect("the call");
    let data = match path.as_str() {
        "/api/voice/metadata" => serde_json::json!({
            "enabled": true,
            "model": "gpt-live-1",
            "disclosure": ["The managed service can read the conversation."],
            "admissionNote": "An acknowledgement is not execution.",
            "delegationNote": "A delegation identifier is correlation data.",
            "alternatives": ["Your own coding agent"],
            "rate": {
                "version": "2026-09",
                "minorUnitsPerSecond": "1",
                "minimumSeconds": 15,
                "currency": "USD"
            },
            "maximumSessionSeconds": 1800,
            "minimumRequestSeconds": 60,
            "heartbeatSeconds": 20,
            "contextBytes": 500
        }),
        "/api/voice/sessions" => serde_json::json!({
            "callId": "call-1",
            "attemptId": "attempt-1",
            "providerSessionId": "live_1",
            "answerSdp": "v=0\r\na=answered-by-the-stand-in\r\n",
            "model": "gpt-live-1",
            "closesAt": "2099-01-01T00:10:00Z",
            "reservationEndsAt": "2099-01-01T00:10:15Z",
            "controlPath": "/api/voice/sessions/call-1/control",
            "heartbeatSeconds": 20,
            "sidebandReady": true,
            "hold": {
                "reservationId": "hold-1",
                "reserved": "600",
                "ceiling": "600",
                "deadline": "2099-01-01T00:10:15Z"
            },
            "reasoningHold": null,
            "rate": {
                "version": "2026-09",
                "minorUnitsPerSecond": "1",
                "minimumSeconds": 15,
                "currency": "USD"
            },
            "latency": { "creationToAnswerMs": 10, "sidebandReadyMs": 5 },
            "replayed": false,
            "disclosure": ["The managed service can read the conversation."]
        }),
        "/api/voice/sessions/current" => match call {
            Call::Open => serde_json::json!({
                "callId": "call-1",
                "state": "live",
                "closesAt": "2099-01-01T00:10:00Z",
                "controlPath": "/api/voice/sessions/call-1/control",
                "heartbeatSeconds": 20,
                "usageSeconds": 30,
                "usageProvisional": true,
                "delegations": [],
                "disclosure": ["The managed service can read the conversation."]
            }),
            Call::Ended => {
                let refusal = br#"{"ok":false,"error":{"code":"NOT_FOUND","message":"This account has no managed call."}}"#;
                let _ = stream.write_all(&response(404, refusal)).await;
                return;
            }
            Call::Unreachable => {
                let refusal = br#"{"ok":false,"error":{"code":"INTERNAL","message":"Try again."}}"#;
                let _ = stream.write_all(&response(503, refusal)).await;
                return;
            }
        },
        "/api/voice/sessions/call-1/close" => serde_json::json!({
            "callId": "call-1",
            "state": "finalised",
            "usageSeconds": 0,
            "usageProvisional": true
        }),
        _ => {
            let refusal =
                br#"{"ok":false,"error":{"code":"NOT_FOUND","message":"No such route."}}"#;
            let _ = stream.write_all(&response(404, refusal)).await;
            return;
        }
    };
    let envelope = serde_json::json!({ "ok": true, "data": data });
    let body = serde_json::to_vec(&envelope).expect("an envelope");
    let _ = stream.write_all(&response(200, &body)).await;
}

/// The account service's answers: the token endpoint, the identity read and the revocation.
fn account_answer(
    shared: &Shared,
    path: &str,
    authorization: Option<&str>,
    form: &serde_json::Value,
) -> (u16, serde_json::Value) {
    let mut account = shared.account.lock().expect("the account");
    let refused = || (400, serde_json::json!({"error": "invalid_grant"}));
    match path {
        "/auth/oauth2/token" => match form["grant_type"].as_str() {
            Some("authorization_code") => {
                let redeemable = form["code"] == "the-code"
                    && form["redirect_uri"] == Redirect::Loopback.uri()
                    && form["client_id"] == Client::Desktop.id()
                    && code_challenge(form["code_verifier"].as_str().unwrap_or(""))
                        == account.challenge;
                if !redeemable {
                    return refused();
                }
                (200, account.issue(true))
            }
            Some("refresh_token") => {
                let presented = form["refresh_token"].as_str().unwrap_or("").to_owned();
                account.refreshes.push(presented.clone());
                // A refresh token presented a second time ends the whole family.
                if account.ended || presented != account.refresh {
                    account.ended = true;
                    return refused();
                }
                (200, account.issue(false))
            }
            _ => refused(),
        },
        "/auth/oauth2/userinfo" => {
            if authorization != Some(format!("Bearer {}", account.access).as_str()) {
                return (401, serde_json::json!({"error": "invalid_token"}));
            }
            (
                200,
                serde_json::json!({
                    "sub": account.userinfo_subject.as_ref().unwrap_or(&account.subject),
                    "email": "someone@example.test"
                }),
            )
        }
        "/auth/oauth2/revoke" => {
            if account.revoke_fails {
                return (503, serde_json::json!({"error": "temporarily_unavailable"}));
            }
            let revoked = form["token"].as_str().unwrap_or("").to_owned();
            account.revoked.push(revoked);
            (200, serde_json::json!({}))
        }
        _ => (404, serde_json::json!({"error": "not_found"})),
    }
}

fn response(status: u16, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

/// The document an operator writes to name the broker.
fn document_naming(origin: &str) -> ConfigurationDocument {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.voice.broker_origin = Nullable::some(origin.to_owned());
    document
}

/// Signs the host in as a finished browser sign-in would, with the tokens the service issued.
async fn sign_in_with(host: &net_support::Host, grant: IssuedGrant) {
    host.controller().host_account().keep_for_test(grant).await;
}

/// A sign-in at a service the test has no stand-in for.
fn grant(access: &str, refresh: &str, expires_in_seconds: u64) -> IssuedGrant {
    IssuedGrant {
        client: kr_client::services::account::Client::Desktop,
        access_token: AccountToken::new(access).expect("a token"),
        expires_in_seconds,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: ["openid", "voice"].map(str::to_owned).to_vec(),
        subject: "account-1".to_owned(),
    }
}

/// Starts the host's own sign-in at its local socket and returns the address the browser opens.
///
/// The daemon listens on a free loopback port of its own, so suites do not wait for one another.
async fn start_sign_in(host: &net_support::Host) -> (String, String) {
    let mut local = host.client().await;
    local
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the daemon starts the sign-in");
    let report = account_report(host).await;
    match report.state {
        AccountState::WaitingForBrowser {
            authorise_url,
            redirect_address,
            ..
        } => (authorise_url, redirect_address),
        other => panic!("a sign-in is waiting for the browser: {other:?}"),
    }
}

/// Where the host's sign-in stands, read at its local socket.
async fn account_report(host: &net_support::Host) -> AccountReport {
    host.client()
        .await
        .request(Method::AccountStatus, &AccountStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .expect("the daemon reports")
        .to_typed()
        .expect("a report")
}

/// Has the daemon listen for sign-ins on a loopback port the system gives it, a new one at each
/// sign-in, instead of the registered address. The report of a sign-in that is waiting names the
/// address the daemon bound, and a case reads it from there: a port a case chose and let go is one
/// another process can take before the daemon binds it.
fn listen_for_sign_ins(host: &net_support::Host) {
    host.controller()
        .host_account()
        .listen_on(std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
}

/// Waits until no sign-in is waiting or finishing, and returns where the host stands.
async fn settled(host: &net_support::Host) -> AccountReport {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let report = account_report(host).await;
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

/// Waits until the host has read which scopes `broker` offers, which its keeper of the account's
/// list does once when a sign-in is held, and returns everything the stand-in has seen by then.
async fn seen_after_the_scopes_were_read(broker: &Broker) -> Vec<Seen> {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let seen = broker.seen();
            if seen
                .iter()
                .any(|request| request.path == OFFERED_SCOPES_PATH)
            {
                return seen;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the host reads which scopes the service offers")
}

/// How many requests for a token that lists this computer the host's account has been asked for.
fn machine_publish_asks(host: &net_support::Host) -> usize {
    host.controller()
        .host_account()
        .token_scopes_asked()
        .iter()
        .filter(|scope| scope.as_str() == "machine.publish")
        .count()
}

/// The browser coming back to the daemon with `code`, as the service sends it on to the address
/// the sign-in named. Returns the page the daemon answered with.
async fn browser_answers(redirect_address: &str, authorise_url: &str, code: &str) -> String {
    let url = url::Url::parse(authorise_url).expect("an address");
    let state = url
        .query_pairs()
        .find(|(name, _)| name == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the sign-in names its state");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", code)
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
    page
}

async fn try_mutate<P: serde::Serialize + ?Sized>(
    session: &kr_client::session::Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> Result<ParamsValue, kr_client::error::ClientError> {
    session
        .mutate(
            method,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            params,
            NETWORK_LIFETIME,
        )
        .await
        .map(|settled| {
            settled
                .result()
                .cloned()
                .expect("a voice mutation answers with its result")
        })
}

async fn mutate<P: serde::Serialize + ?Sized>(
    session: &kr_client::session::Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> ParamsValue {
    try_mutate(session, environment_id, method, params)
        .await
        .expect("the host answers")
}

/// Signs the host out at its local socket under the action given, on the connection given.
async fn sign_out_on(
    client: &mut kr_ipc::client::LocalClient,
    host: &net_support::Host,
    action: ActionId,
) -> Result<AccountSignedOut, ProtocolError> {
    client
        .mutate(
            Method::AccountSignOut,
            action,
            ActionTarget::environment(host.environment_id),
            &AccountSignOutParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .map(|answer| answer.to_typed().expect("a sign-out answer"))
}

/// Signs the host out at its local socket under the action given.
async fn sign_out_as(
    host: &net_support::Host,
    action: ActionId,
) -> Result<AccountSignedOut, ProtocolError> {
    sign_out_on(&mut host.client().await, host, action).await
}

/// Signs the host out, under a new action.
async fn sign_out(host: &net_support::Host) -> AccountSignedOut {
    sign_out_as(host, ActionId::new(kr_ipc::new_uuid()))
        .await
        .expect("the daemon signs the host out")
}

/// What a device asks to start a call with, from what it was shown.
fn start_params(session_id: SessionId, prepared: &VoicePrepareResult) -> VoiceStartParams {
    let terms = prepared
        .managed()
        .unwrap_or_else(|| panic!("the service's terms: {:?}", prepared.unavailable()));
    VoiceStartParams {
        session_ids: [session_id].into_iter().collect(),
        offer_sdp: "v=0\r\n".to_owned(),
        duration_seconds: 600,
        reasoning_budget_minor: Nullable::null(),
        prepared: prepared.prepared,
        expected_rate_version: Nullable::some(terms.rate.version.clone()),
    }
}

/// A call a paired device starts, brokered under the account the host is signed in as.
async fn start_a_call(
    host: &net_support::Host,
    owner: &DeviceKeys,
) -> (
    net_support::Device,
    kr_client::session::Session,
    Box<kr_protocol::voice::VoiceSessionDescriptor>,
) {
    let (device, session, session_id, prepared) = ready(host, owner).await;
    let started: VoiceStartResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &start_params(session_id, &prepared),
    )
    .await
    .to_typed()
    .expect("a start result");
    let VoiceStartOutcome::Started { session: call } = started.outcome else {
        panic!("the broker created the call: {:?}", started.outcome);
    };
    (device, session, call)
}

/// A paired device with a voice grant, and the preparation it read.
async fn ready(
    host: &net_support::Host,
    owner: &DeviceKeys,
) -> (
    net_support::Device,
    kr_client::session::Session,
    SessionId,
    VoicePrepareResult,
) {
    let (device, session) = net_support::paired_device(
        host,
        owner,
        &[ActionRight::SessionView, ActionRight::AgentPrompt],
    )
    .await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let device_id = host
        .controller()
        .devices()
        .devices()
        .expect("the device directory answers")
        .into_iter()
        .find(|record| {
            let owner = host.owner.as_ref().map(|owner| owner.device_id);
            record.is_paired() && owner != Some(record.device_id)
        })
        .expect("the paired device")
        .device_id;
    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceGrant,
        &VoiceGrantParams {
            device_id,
            session_ids: [session_id].into_iter().collect(),
            actions: Nullable::null(),
        },
    )
    .await;
    let prepared: VoicePrepareResult = session
        .read(
            Method::VoicePrepare,
            &VoicePrepareParams {
                session_ids: [session_id].into_iter().collect(),
                selected: CanonicalSet::from_iter([]),
            },
        )
        .await
        .expect("the host answers what a call would be");
    (device, session, session_id, prepared)
}

/// KR-REQ-15.01, KR-REQ-15.19 and KR-REQ-17.14: a host whose document names a broker reads the
/// service's terms for a device that asks what a call would be, starts the call there under the
/// account an operator signed in on the host and the rate the device was shown, and tells the
/// broker when the call ends, all through the client the daemon holds for the managed voice
/// service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_document_names_a_broker_brokers_a_call_through_it() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;

    let terms = prepared
        .managed()
        .unwrap_or_else(|| panic!("the service's terms: {:?}", prepared.unavailable()));
    assert_eq!(terms.rate.version, "2026-09");
    assert!(
        matches!(&prepared.provider, VoicePrepareProvider::Managed { broker_origin, .. } if *broker_origin == broker.origin),
        "{:?}",
        prepared.provider
    );

    let offer = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\na=the-devices-own-offer\r\n";
    let started: VoiceStartResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: offer.to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some(terms.rate.version.clone()),
        },
    )
    .await
    .to_typed()
    .expect("a start result");
    let VoiceStartOutcome::Started { session: call } = started.outcome else {
        panic!("the broker created the call: {:?}", started.outcome);
    };
    assert_eq!(call.call_id, "call-1");
    assert_eq!(call.answer_sdp, "v=0\r\na=answered-by-the-stand-in\r\n");

    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;

    let seen = broker.seen();
    let count = |path: &str| seen.iter().filter(|request| request.path == path).count();
    assert!(
        count("/api/voice/metadata") >= 1,
        "the host asked the service what a call is"
    );
    assert_eq!(count("/api/voice/sessions"), 1, "the host started one call");
    assert_eq!(
        count("/api/voice/sessions/call-1/close"),
        1,
        "the host told the service the call ended"
    );
    let start = seen
        .iter()
        .find(|request| request.path == "/api/voice/sessions")
        .expect("the start request");
    // The host's keeper of the account's list makes one read of the service's public metadata
    // when the host signs in, to learn which scopes the service offers: a GET with no body, no
    // authorization and no signature. Every request to that path is held to that shape, whatever it
    // carries; every other request carries the signed-in account's token.
    let token = format!("Bearer {}", broker.access(1));
    let (to_the_metadata, others): (Vec<&Seen>, Vec<&Seen>) = seen
        .iter()
        .partition(|request| request.path == OFFERED_SCOPES_PATH);
    assert!(
        to_the_metadata.len() <= 1,
        "the host sent {} requests to the service's public metadata",
        to_the_metadata.len()
    );
    for request in to_the_metadata {
        assert!(
            is_the_public_read(request),
            "a request to the service's public metadata was not the public read: {request:?}"
        );
    }
    for request in others {
        assert_eq!(
            request.authorization.as_deref(),
            Some(token.as_str()),
            "{} {} carried the signed-in account's token",
            request.method,
            request.path
        );
    }
    assert!(
        broker.refreshes().is_empty(),
        "a token with ten minutes left is not replaced"
    );
    assert_eq!(
        start.body["offerSdp"], offer,
        "the device's own offer reached the service unchanged"
    );
    assert_eq!(start.body["expectedRateVersion"], "2026-09");
    host.stop().await;
}

/// KR-REQ-15.01: a host whose document names no broker starts no call, whatever a device asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_document_names_no_broker_starts_no_call() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &ConfigurationDocument::empty()).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    assert!(
        prepared.managed().is_none(),
        "no service is named, so no terms are offered"
    );

    let refused = try_mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: "v=0\r\n".to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some("2026-09".to_owned()),
        },
    )
    .await
    .expect_err("a host that names no service starts no call");
    let kr_client::error::ClientError::Host(refusal) = refused else {
        panic!("the host refuses it: {refused:?}");
    };
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::HostNotConfigured,
        "{refusal:?}"
    );
    assert!(broker.seen().is_empty(), "nothing reached a service");
    host.stop().await;
}

/// KR-REQ-26.14: the host reaches the broker through the proxy its document selects, and through
/// nothing else: a proxy that refuses the tunnel leaves the service unreachable rather than
/// reached around it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_reaches_the_broker_through_the_proxy_its_document_selects() {
    let proxy = ConnectProxy::refusing(403).await;
    let origin = "https://voice.example.test";
    let mut document = document_naming(origin);
    document.network.proxy_url = Nullable::some(proxy.url.clone());
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start_with_document(&owner, &document).await;
    sign_in_with(&host, grant("an-access-token", "a-refresh-token", 600)).await;
    let (_device, _session, _session_id, prepared) = ready(&host, &owner).await;

    assert!(
        prepared.managed().is_none(),
        "the proxy refused the tunnel, so the service's terms were not read"
    );
    assert!(
        proxy
            .asked()
            .contains(&"CONNECT voice.example.test:443 HTTP/1.1".to_owned()),
        "the host asked the proxy for the broker: {:?}",
        proxy.asked()
    );
    host.stop().await;
}

/// KR-REQ-17.23: an operator signs the host in through a browser, the daemon keeps the account and
/// shows none of it, and a call presents the token of the account it signed in. The address the
/// browser opens asks for the voice scope. A browser answer that is not for the attempt the host is
/// waiting on is set aside, and a second sign-in ends the first and takes its address over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operator_signs_the_host_in_and_a_call_presents_the_account_it_signed_in() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let before = account_report(&host).await;
    assert_eq!(before.state, AccountState::SignedOut);
    assert_eq!(before.service.as_ref(), Some(&broker.origin));

    let (first_url, first_address) = start_sign_in(&host).await;
    // One address for both attempts, as the registered one is: the second can bind the address the
    // first listens on only if the first has let it go.
    host.controller()
        .host_account()
        .listen_on(first_address.parse().expect("the address the daemon bound"));
    let (second_url, second_address) = start_sign_in(&host).await;
    assert_eq!(
        first_address, second_address,
        "the second attempt took the address over"
    );
    assert_ne!(first_url, second_url, "a second sign-in is a new attempt");
    assert_eq!(
        account_report(&host).await.last_attempt.as_ref(),
        Some(&AccountAttempt::Superseded),
        "the first attempt ended because the second began"
    );
    broker.expect_sign_in(&second_url);
    let asked: std::collections::BTreeMap<String, String> = url::Url::parse(&second_url)
        .expect("an address")
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    assert!(
        asked["scope"].split(' ').any(|scope| scope == "voice"),
        "the sign-in asks for the voice scope: {}",
        asked["scope"]
    );
    assert_eq!(asked["code_challenge_method"], "S256");
    assert_eq!(asked["redirect_uri"], Redirect::Loopback.uri());

    // The first attempt's state is not the second's, so the browser that carries it is told so and
    // the host goes on waiting.
    let stray = browser_answers(&second_address, &first_url, "the-code").await;
    assert!(stray.starts_with("HTTP/1.1 400"), "{stray}");
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::WaitingForBrowser { .. }
        ),
        "a stray answer does not end the sign-in"
    );
    // The sign-in reads what the service offers before it shows its address, which exchanges nothing.
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| !request.path.starts_with("/auth/")
                || request.path == OFFERED_SCOPES_PATH),
        "nothing was exchanged for it"
    );

    let page = browser_answers(&second_address, &second_url, "the-code").await;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");

    let report = settled(&host).await;
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::SignedIn)
    );
    let AccountState::SignedIn {
        origin,
        email,
        scopes,
    } = &report.state
    else {
        panic!("the account is signed in: {report:?}");
    };
    assert_eq!(origin, &broker.origin);
    assert_eq!(
        email.as_ref().map(String::as_str),
        Some("someone@example.test")
    );
    assert!(scopes.iter().any(|scope| scope == "voice"), "{scopes:?}");
    // The grant the host keeps names the issuer of the service it signed in at, which the host's
    // scope for it is named by as well.
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(kept).expect("the grant is kept"))
            .expect("a grant document");
    assert_eq!(document["issuer"], issuer_of(&broker.origin));
    let said = serde_json::to_string(&report).expect("a report");
    for held in [broker.access(1), broker.refresh(1)] {
        assert!(!said.contains(&held), "the report says no token: {said}");
        assert!(!format!("{report:?}").contains(&held));
    }

    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    let terms = prepared
        .managed()
        .unwrap_or_else(|| panic!("the service's terms: {:?}", prepared.unavailable()));
    let started: VoiceStartResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: "v=0\r\n".to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some(terms.rate.version.clone()),
        },
    )
    .await
    .to_typed()
    .expect("a start result");
    assert!(matches!(started.outcome, VoiceStartOutcome::Started { .. }));
    for request in broker.seen() {
        if request.path.starts_with("/api/voice/") {
            assert_eq!(
                request.authorization.as_deref(),
                Some(format!("Bearer {}", broker.access(1)).as_str()),
                "{} carried the account the host signed in",
                request.path
            );
        }
    }
    host.stop().await;
}

/// KR-REQ-17.23: a sign-in that does not complete leaves the host signed out and says why: the
/// service refusing the code, the identity read naming another account than the one the code was
/// issued for, and another program holding the address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_does_not_complete_leaves_the_host_signed_out_and_says_why() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);

    // The service does not redeem a code it did not issue.
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let _ = browser_answers(&address, &url, "a-code-the-service-never-issued").await;
    let report = settled(&host).await;
    assert_eq!(report.state, AccountState::SignedOut);
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::ServiceRefused)
    );

    // The identity read disagrees with the code's account: the sign-in is undone, not kept.
    broker.name_another_account();
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let _ = browser_answers(&address, &url, "the-code").await;
    let report = settled(&host).await;
    assert_eq!(report.state, AccountState::SignedOut, "{report:?}");
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::NotForThisAttempt)
    );

    // Another program holds the address.
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    host.controller()
        .host_account()
        .listen_on(held.local_addr().expect("an address"));
    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("the address is held");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );
    assert_eq!(
        account_report(&host).await.last_attempt.as_ref(),
        Some(&AccountAttempt::PortBusy)
    );
    host.stop().await;
}

/// KR-REQ-17.23: a request to start a sign-in that is sent again, as one whose answer was lost is,
/// is answered from the first and does not end the attempt that is waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_request_sent_again_is_answered_from_the_first() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let action = ActionId::new(kr_ipc::new_uuid());
    let mut asked = Vec::new();
    let mut waiting = Vec::new();
    // On one connection, as a retry of a request whose answer was lost is: the digest the host
    // keeps covers the window the request was sent under.
    let mut client = host.client().await;
    for _ in 0..2 {
        asked.push(
            client
                .mutate(
                    Method::AccountSignIn,
                    action,
                    ActionTarget::environment(host.environment_id),
                    &AccountSignInParams {},
                )
                .await
                .expect("the call reaches the daemon")
                .expect("the daemon starts the sign-in")
                .to_typed::<AccountSignInStarted>()
                .expect("a started sign-in"),
        );
        let AccountState::WaitingForBrowser {
            authorise_url,
            redirect_address,
            ..
        } = account_report(&host).await.state
        else {
            panic!("one sign-in is waiting");
        };
        waiting.push((authorise_url, redirect_address));
    }
    assert_eq!(asked[0], asked[1], "the repeat is the first one's answer");
    // The attempt is the same one: a repeat that started another would carry another state and nonce.
    assert_eq!(
        waiting[0], waiting[1],
        "the repeat left the waiting attempt alone"
    );
    let (authorise_url, redirect_address) = waiting.remove(1);
    broker.expect_sign_in(&authorise_url);
    let page = browser_answers(&redirect_address, &authorise_url, "the-code").await;
    assert!(
        page.starts_with("HTTP/1.1 200"),
        "the attempt the repeat left alone still completes: {page}"
    );
    host.stop().await;
}

/// KR-REQ-26.42: a person adds an account to a host and needs no Cloudflare, Stripe, Firebase or
/// Apple account to do it. The host is signed out; the sign-in sends the person's browser to the
/// account service the host names and asks it for nothing but the service's own authorisation
/// code flow; the browser comes back with a code, and the daemon redeems it at that service with
/// the five fields of that flow and no other credential; the host then holds the account. Nothing
/// is asked of any other service: every request the service saw is for the account system's own
/// paths.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_26_42_a_person_adds_an_account_with_no_account_at_any_other_provider() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    assert_eq!(
        account_report(&host).await.state,
        AccountState::SignedOut,
        "the host holds no account"
    );

    let (authorise_url, redirect_address) = start_sign_in(&host).await;
    broker.expect_sign_in(&authorise_url);
    let url = url::Url::parse(&authorise_url).expect("an address");
    let asked: std::collections::BTreeSet<String> = url
        .query_pairs()
        .map(|(name, _)| name.into_owned())
        .collect();
    assert_eq!(
        asked,
        [
            "client_id",
            "code_challenge",
            "code_challenge_method",
            "nonce",
            "prompt",
            "redirect_uri",
            "response_type",
            "scope",
            "state",
        ]
        .map(str::to_owned)
        .into_iter()
        .collect(),
        "the browser is sent to the account service with the authorisation code flow's own fields \
         and no hint of another provider: {authorise_url}"
    );

    let page = browser_answers(&redirect_address, &authorise_url, "the-code").await;
    assert!(
        page.starts_with("HTTP/1.1 200"),
        "the browser's answer: {page}"
    );
    let report = settled(&host).await;
    assert!(
        matches!(
            &report.state,
            AccountState::SignedIn { origin, .. } if *origin == broker.origin
        ),
        "the person's host holds the account: {report:?}"
    );

    let seen = broker.seen();
    assert!(
        seen.iter()
            .all(|request| request.path.starts_with("/auth/")),
        "the daemon asked the account service and nothing else: {:?}",
        seen.iter().map(|request| &request.path).collect::<Vec<_>>()
    );
    let exchange = seen
        .iter()
        .find(|request| request.path == "/auth/oauth2/token")
        .expect("the code is redeemed at the account service");
    let fields: std::collections::BTreeSet<&str> = exchange
        .body
        .as_object()
        .expect("a form")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        std::collections::BTreeSet::from([
            "client_id",
            "code",
            "code_verifier",
            "grant_type",
            "redirect_uri",
        ]),
        "the code is redeemed with the flow's fields and no other credential: {exchange:?}"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call closes under the account it started under, so a sign-in is refused
/// while a call is open, and one that is waiting when a call opens ends without spending its code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_never_changes_the_account_a_call_closes_under() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;

    // A sign-in begins, and then a call opens while the person is in the browser.
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let (_device, session, call) = start_a_call(&host, &owner).await;
    let _ = browser_answers(&address, &url, "the-code").await;
    let report = settled(&host).await;
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::CallOpen)
    );
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| request.path != "/auth/oauth2/token"),
        "the code was not spent"
    );

    // And a new sign-in is refused outright while the call is open.
    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a call is open");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );

    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    start_sign_in(&host).await;
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: the call watch is the managed account's. On a host that also holds an
/// account at a storage service its owner runs, a sign-in of the managed account is refused while a
/// call is open, and the storage account's sign-in is not held by the call: no call is made under
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_call_holds_the_managed_account_and_not_the_storage_account() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let mut document = document_naming(&broker.origin);
    document.storage.origin = Nullable::some("https://owner.example".to_owned());
    let host = net_support::Host::start_with_document(&owner, &document).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, call) = start_a_call(&host, &owner).await;

    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a call is open");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );

    let storage = host.controller().storage_account();
    storage.listen_on("127.0.0.1:0".parse().expect("an address"));
    storage
        .sign_in(
            &|| Ok(()),
            std::sync::Arc::new(|| Ok(kr_controller::account::Guard::none())),
        )
        .await
        .expect("the storage account's sign-in is not held by the call");

    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    host.stop().await;
}

/// KR-REQ-17.23: signing the host out removes the grant at once and asks the service to end it, so
/// a call after it presents no account; a revocation the service does not acknowledge is sent
/// again when the daemon next starts; and signing out a host with no account changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_the_host_out_ends_the_grant_and_a_call_presents_no_account_after_it() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::SignedIn { .. }
    ));

    let done = sign_out(&host).await;
    assert_eq!(
        done,
        AccountSignedOut {
            was_signed_in: true,
            service_told: true
        }
    );
    assert_eq!(broker.revoked(), [broker.refresh(1)]);
    let report = account_report(&host).await;
    assert_eq!(report.state, AccountState::SignedOut);
    assert_eq!(report.last_attempt.as_ref(), None);
    let (_device, _session, _session_id, prepared) = ready(&host, &owner).await;
    assert!(
        prepared.managed().is_none(),
        "no terms were read without an account"
    );
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| request.authorization.is_none()),
        "the broker was shown no account"
    );

    // With no account signed in there is nothing to end, and nothing more is sent.
    assert_eq!(
        sign_out(&host).await,
        AccountSignedOut {
            was_signed_in: false,
            service_told: true
        }
    );
    assert_eq!(broker.revoked().len(), 1);

    // A service that cannot be told leaves the grant gone from this host, and is told when the
    // daemon next starts.
    sign_in_with(&host, broker.issue_grant(600)).await;
    broker.refuse_revocations(true);
    assert_eq!(
        sign_out(&host).await,
        AccountSignedOut {
            was_signed_in: true,
            service_told: false
        }
    );
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    assert_eq!(broker.revoked().len(), 1, "the service refused it");
    let stopped = host.shut_down().await;
    broker.refuse_revocations(false);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while broker.revoked().len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon sends the revocation again");
    assert_eq!(broker.revoked(), [broker.refresh(1), broker.refresh(2)]);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call closes under the account it started under, so a sign-out is
/// refused while a call is open and leaves the account as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_never_changes_the_account_a_call_closes_under() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, call) = start_a_call(&host, &owner).await;

    let refused = sign_out_as(&host, ActionId::new(kr_ipc::new_uuid()))
        .await
        .expect_err("a call is open");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::SignedIn { .. }
    ));
    assert!(broker.revoked().is_empty(), "nothing was revoked");

    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    assert!(sign_out(&host).await.was_signed_in);
    host.stop().await;
}

/// KR-REQ-17.23: a request to sign out that is sent again, as one whose answer was lost is, is
/// answered from the first and does not sign out an account signed in since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_request_sent_again_is_answered_from_the_first() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    // On one connection, as a retry of a request whose answer was lost is: the digest the host
    // keeps covers the window the request was sent under.
    let mut client = host.client().await;
    let first = sign_out_on(&mut client, &host, action)
        .await
        .expect("the daemon signs the host out");
    assert!(first.was_signed_in);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let again = sign_out_on(&mut client, &host, action)
        .await
        .expect("the repeat is answered");
    assert_eq!(first, again, "the repeat is the first one's answer");
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::SignedIn { .. }
        ),
        "the account signed in since is still signed in"
    );
    assert_eq!(broker.revoked(), [broker.refresh(1)]);
    host.stop().await;
}

/// KR-REQ-17.23: signing the host out ends a sign-in that is waiting for the browser, so it cannot
/// sign the host in again afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_ends_the_sign_in_that_is_waiting() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);

    assert!(!sign_out(&host).await.was_signed_in);
    let report = account_report(&host).await;
    assert_eq!(report.state, AccountState::SignedOut);
    assert_eq!(report.last_attempt.as_ref(), None);
    // The address is let go when the last copy of the listener's socket is closed, which is a
    // condition to wait for rather than an instant.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while TcpStream::connect(&address).await.is_ok() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("nothing listens for the browser any more");
    // The sign-in reads what the service offers before it shows its address, which exchanges nothing.
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| !request.path.starts_with("/auth/")
                || request.path == OFFERED_SCOPES_PATH),
        "no code was exchanged"
    );
    host.stop().await;
}

/// A sign-in at the host's local socket, and what the daemon answers.
async fn try_sign_in(host: &net_support::Host) -> Result<(), ProtocolError> {
    sign_in_as(host, ActionId::new(kr_ipc::new_uuid())).await
}

/// Starts the host's own sign-in at its local socket under the action given.
async fn sign_in_as(host: &net_support::Host, action: ActionId) -> Result<(), ProtocolError> {
    sign_in_on(&mut host.client().await, host, action).await
}

/// Starts the host's own sign-in on the connection given, under the action given.
async fn sign_in_on(
    client: &mut kr_ipc::client::LocalClient,
    host: &net_support::Host,
    action: ActionId,
) -> Result<(), ProtocolError> {
    client
        .mutate(
            Method::AccountSignIn,
            action,
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .map(|_| ())
}

/// Runs `call` to the place a sign-in or a sign-out asks whether its request still stands, owes
/// this host a fence there, lets the call go, and returns what it answered. With `second` the call
/// is let go of the first of its two asks and stopped at the second, where its change is about to
/// land.
async fn answered_with_a_fence_owed_at_the_ask<T>(
    host: &net_support::Host,
    second: bool,
    call: impl std::future::Future<Output = T>,
) -> T {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    let account = host.controller().host_account();
    let (arrived, go) = account.pause_before_it_asks_whether_it_stands();
    let (answered, ()) = tokio::join!(call, async {
        tokio::time::timeout(WAIT, arrived)
            .await
            .expect("the call reaches its ask")
            .expect("the pause is armed");
        if second {
            let (again, go_again) = account.pause_before_it_asks_whether_it_stands();
            go.send(()).expect("the call goes on");
            tokio::time::timeout(WAIT, again)
                .await
                .expect("the call reaches its second ask")
                .expect("the pause is armed");
            host.controller().hold_fence(true);
            go_again.send(()).expect("the call goes on");
        } else {
            host.controller().hold_fence(true);
            go.send(()).expect("the call goes on");
        }
    });
    host.controller().hold_fence(false);
    answered
}

/// KR-REQ-09.09: a sign-out waits for the call to settle and for the sign-in that waits, and asks
/// the admission it carries again before it ends that sign-in. A fence this host comes to owe in
/// the wait stops it: the sign-in that waits is not ended and the sign-out is refused. The control:
/// with no fence the same sign-out ends the sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_that_meets_a_fence_before_it_ends_a_waiting_sign_in_ends_nothing() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let _waiting = start_sign_in(&host).await;

    let refused = answered_with_a_fence_owed_at_the_ask(
        &host,
        false,
        sign_out_as(&host, ActionId::new(kr_ipc::new_uuid())),
    )
    .await
    .expect_err("a sign-out under a fence this host owes is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::WaitingForBrowser { .. }
        ),
        "the sign-in that waits is not ended"
    );

    sign_out(&host).await;
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    host.stop().await;
}

/// KR-REQ-09.09: a sign-out asks the admission it carries again after its waits, before it removes
/// the grant. A fence this host comes to owe at that place stops it: the grant stays and the host
/// stays signed in. The control: with no fence the same sign-out removes the grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_that_meets_a_fence_before_it_removes_the_grant_removes_nothing() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;

    let refused = answered_with_a_fence_owed_at_the_ask(
        &host,
        true,
        sign_out_as(&host, ActionId::new(kr_ipc::new_uuid())),
    )
    .await
    .expect_err("a sign-out under a fence this host owes is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::SignedIn { .. }
        ),
        "the grant is still held"
    );

    assert!(sign_out(&host).await.was_signed_in);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    host.stop().await;
}

/// KR-REQ-09.09: a sign-in is shown as waiting for the browser under the lock that shows it, and its
/// admission is asked again under that lock, immediately before. A fence this host comes to owe
/// after the sign-in's last early ask stops it: the sign-in is refused and the account is not shown
/// as waiting. The control: with no fence the same sign-in waits for the browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_meets_a_fence_before_it_is_shown_as_waiting_is_not_shown_as_waiting() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let account = host.controller().host_account();
        let (arrived, go) = account.pause_before_it_is_shown_as_waiting();
        let (answered, ()) = tokio::join!(
            sign_in_as(&host, ActionId::new(kr_ipc::new_uuid())),
            async {
                tokio::time::timeout(WAIT, arrived)
                    .await
                    .expect("the sign-in reaches the place it is shown as waiting")
                    .expect("the pause is armed");
                host.controller().hold_fence(owed);
                go.send(()).expect("the sign-in goes on");
            }
        );
        host.controller().hold_fence(false);
        if owed {
            let refused = answered.expect_err("a sign-in under a fence this host owes is refused");
            assert_eq!(
                refused.code,
                kr_protocol::error::ErrorCode::PermissionDenied,
                "{refused:?}"
            );
            assert_eq!(
                account_report(&host).await.state,
                AccountState::SignedOut,
                "the account is not shown as waiting"
            );
        } else {
            answered.expect("the control starts");
            assert!(
                matches!(
                    account_report(&host).await.state,
                    AccountState::WaitingForBrowser { .. }
                ),
                "the control waits for the browser"
            );
        }
        host.stop().await;
    }
}

/// What a refusal of a request under a fence this host owes says, whole.
const FENCE_OWED_REFUSAL: &str = "this host withdrew authority and the fence that withdrawal owes \
     could not be raised yet, so nothing admitted under it is dispatched; run kr doctor to see what \
     stopped it";

/// What the browser is shown when the authority a sign-in was started under ended while it waited
/// and the revocation of what the service issued was queued or sent.
const AUTHORITY_ENDED_PAGE: &str = "This host's authority for this sign-in ended while the sign-in \
     waited for you. Nothing was signed in. The host revokes what the account service issued. To \
     sign in, start again on the host.";

/// What the browser is shown when the same happened and the revocation reached neither the service
/// nor the queue.
const AUTHORITY_ENDED_REVOCATION_OWED_PAGE: &str = "This host's authority for this sign-in ended \
     while the sign-in waited for you. Nothing was signed in. The host could not confirm that the \
     account service revoked what it issued. What was issued ends by itself when it expires. To \
     sign in, start again on the host.";

/// What the browser is shown when a call opened while a sign-in's code was exchanged.
const CALL_OPEN_PAGE: &str = "A voice call is open on this host. End it, then sign in again.";

/// What the browser is shown when the same happened and the revocation of what the service issued
/// reached neither the service nor the queue.
const CALL_OPEN_REVOCATION_OWED_PAGE: &str = "A voice call is open on this host. End it, then sign \
     in again. The host could not confirm that the account service revoked what it issued. What \
     was issued ends by itself when it expires.";

/// What the browser is shown when the grant could not be kept and the revocation of what the
/// service issued was queued or sent.
const NOT_KEPT_PAGE: &str = "This host could not keep the sign-in.";

/// What the browser is shown when the grant could not be kept and the revocation of what the
/// service issued reached neither the service nor the queue.
const NOT_KEPT_REVOCATION_OWED_PAGE: &str = "This host could not keep the sign-in. The host could \
     not confirm that the account service revoked what it issued. What was issued ends by itself \
     when it expires.";

/// What the browser is shown when the service refused the exchange after issuing a token, and the
/// revocation of that token was queued or sent.
const SERVICE_REFUSED_PAGE: &str = "The account service did not sign this host in.";

/// What the browser is shown when the service refused the exchange after issuing a token, and the
/// revocation of that token reached neither the service nor the queue.
const SERVICE_REFUSED_REVOCATION_OWED_PAGE: &str = "The account service did not sign this host in. \
     The host could not confirm that the account service revoked what it issued. What was issued \
     ends by itself when it expires.";

/// The words of the one paragraph in the page the daemon answered a browser with, which is the
/// whole of what the page tells the person.
fn page_words(page: &str) -> &str {
    const OPENS: &str = "padding:0 1rem\">";
    let (head, body) = page.split_once("\r\n\r\n").expect("a head and a body");
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    let (_, rest) = body.split_once(OPENS).expect("the page's one paragraph");
    rest.strip_suffix("</p></html>")
        .expect("the page ends after its paragraph")
}

/// KR-REQ-09.09: a sign-in asks whether its request still stands immediately before each try to
/// bind the address a sign-in comes back to, since the bind takes the address and the request's
/// authority can end in the waits before it. A fence this host comes to owe after the sign-in's
/// last early ask stops it before any bind is made: the sign-in is refused, no address was bound
/// and the account is not shown as waiting. The control: with no fence the same sign-in binds once
/// and waits for the browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_meets_a_fence_before_it_binds_its_address_binds_none() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let account = host.controller().host_account();
        let (arrived, go) = account.pause_before_it_binds();
        let (answered, ()) = tokio::join!(
            sign_in_as(&host, ActionId::new(kr_ipc::new_uuid())),
            async {
                tokio::time::timeout(WAIT, arrived)
                    .await
                    .expect("the sign-in reaches the place it binds its address")
                    .expect("the pause is armed");
                host.controller().hold_fence(owed);
                go.send(()).expect("the sign-in goes on");
            }
        );
        host.controller().hold_fence(false);
        if owed {
            let refused = answered.expect_err("a sign-in under a fence this host owes is refused");
            assert_eq!(
                refused.code,
                kr_protocol::error::ErrorCode::PermissionDenied,
                "{refused:?}"
            );
            assert_eq!(refused.message, FENCE_OWED_REFUSAL, "{refused:?}");
            assert_eq!(account.binds_made(), 0, "no address was bound");
            assert_eq!(
                account_report(&host).await.state,
                AccountState::SignedOut,
                "the account is not shown as waiting"
            );
        } else {
            answered.expect("the control starts");
            assert_eq!(
                account.binds_made(),
                1,
                "the control binds the address once"
            );
            assert!(
                matches!(
                    account_report(&host).await.state,
                    AccountState::WaitingForBrowser { .. }
                ),
                "the control waits for the browser"
            );
        }
        host.stop().await;
    }
}

/// KR-REQ-09.09 and 17.54: a sign-in whose person has completed it asks whether the authority it
/// was started under still stands immediately before it raises the gate that holds other changes
/// off, because the exchange with the service stands before that. A fence owed in that wait stops
/// the sign-in before any gate is raised: no gate was raised, no grant is kept, what the service
/// issued is revoked and the browser is told why. The control: with nothing owed the gate is raised
/// once and the sign-in is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_meets_a_fence_before_its_change_gate_is_raised_raises_none() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let (url, address) = start_sign_in(&host).await;
        broker.expect_sign_in(&url);
        let account = host.controller().host_account();
        let (arrived, go) = account.pause_before_the_change_gate();
        let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
            tokio::time::timeout(WAIT, arrived)
                .await
                .expect("the sign-in reaches the place it raises the gate")
                .expect("the pause is armed");
            host.controller().hold_fence(owed);
            go.send(()).expect("the sign-in goes on");
        });
        host.controller().hold_fence(false);
        let report = settled(&host).await;
        if owed {
            assert_eq!(
                page_words(&page),
                AUTHORITY_ENDED_PAGE,
                "the browser is told why"
            );
            assert_eq!(account.change_gates_raised(), 0, "no gate was raised");
            assert_eq!(report.state, AccountState::SignedOut, "no grant is kept");
            assert_eq!(
                report.last_attempt.as_ref(),
                Some(&AccountAttempt::NotKept),
                "the attempt is reported as a grant that was not kept"
            );
            assert_eq!(
                broker.revoked(),
                [broker.refresh(1)],
                "what the service issued is revoked"
            );
        } else {
            assert_eq!(
                account.change_gates_raised(),
                1,
                "the control raises the gate once"
            );
            assert!(
                matches!(report.state, AccountState::SignedIn { .. }),
                "{report:?}"
            );
            assert!(broker.revoked().is_empty());
        }
        host.stop().await;
    }
}

/// KR-REQ-17.23 and 17.54: a sign-in whose authority ended before its change gate was raised, and
/// whose revocation reaches neither the queue nor the service, is told to the person as a revocation
/// that is still owed, as the keep tells it: the queue's place is a directory and the service
/// refuses revocations, so the token that the exchange brought is held in memory alone. No gate is
/// raised, the account stays as it was, and the browser is shown the whole of the owed page. The
/// next send, with the queue and the service back, ends that token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_whose_authority_ended_before_its_change_gate_owes_a_revocation_that_neither_took()
 {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    let account = host.controller().host_account();
    let (arrived, go) = account.pause_before_the_change_gate();
    let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        tokio::time::timeout(WAIT, arrived)
            .await
            .expect("the sign-in reaches the place it raises the gate")
            .expect("the pause is armed");
        // The exchange and the recovery before it are over: from here the queue cannot be read and
        // the service refuses what it is sent, and a fence is owed.
        std::fs::create_dir(&queue).expect("a directory in the queue's place");
        broker.refuse_revocations(true);
        host.controller().hold_fence(true);
        go.send(()).expect("the sign-in goes on");
    });
    host.controller().hold_fence(false);
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        AUTHORITY_ENDED_REVOCATION_OWED_PAGE,
        "the browser is told that the revocation is owed"
    );
    assert_eq!(account.change_gates_raised(), 0, "no gate was raised");
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::NotKept),
        "the attempt is reported as a grant that was not kept"
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the account is as it was: {report:?}"
    );
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(2).as_str()),
        "the token was sent to the service at once, and refused"
    );

    // The token is in memory alone: the queue never held it. The next send ends it, with the grant
    // that sign-out ends.
    std::fs::remove_dir(&queue).expect("the queue's place is given back");
    broker.refuse_revocations(false);
    let _ = sign_out(&host).await;
    let mut revoked = broker.revoked();
    revoked.sort();
    let mut both = vec![broker.refresh(1), broker.refresh(2)];
    both.sort();
    assert_eq!(
        revoked, both,
        "the next send ended the token that only memory held"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call that opens while a sign-in's code is exchanged leaves the account
/// as it was, and where the revocation of what the exchange brought reaches neither the queue nor
/// the service, the browser is told that it is still owed, as it is where the authority ended. The
/// queue's place is a directory and the service refuses revocations; the browser is shown the whole
/// of the page, the attempt is reported as a call that was open, the token is sent once and refused,
/// and the next send, with the queue and the service back, ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_opens_while_a_sign_in_is_exchanged_owes_a_revocation_that_neither_took() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    let exchange = broker.hold("/auth/oauth2/token");

    let (page, call) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        // The code is out at the service. From here the queue cannot be read and the service
        // refuses what it is sent, and a call opens under the account signed in.
        std::fs::create_dir(&queue).expect("a directory in the queue's place");
        broker.refuse_revocations(true);
        let started = start_a_call(&host, &owner).await;
        exchange.release();
        started
    });
    let (_device, session, call) = call;
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        CALL_OPEN_REVOCATION_OWED_PAGE,
        "the browser is told that the revocation is owed"
    );
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::CallOpen)
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the account is as it was: {report:?}"
    );
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(2).as_str()),
        "the token was sent to the service at once, and refused"
    );

    // The call ends, the queue and the service are back, and the next send ends the token that only
    // memory held, with the grant that sign-out ends.
    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    std::fs::remove_dir(&queue).expect("the queue's place is given back");
    broker.refuse_revocations(false);
    let _ = sign_out(&host).await;
    let mut revoked = broker.revoked();
    revoked.sort();
    let mut both = vec![broker.refresh(1), broker.refresh(2)];
    both.sort();
    assert_eq!(
        revoked, both,
        "the next send ended the token that only memory held"
    );
    host.stop().await;
}

/// KR-REQ-17.23: a sign-in whose grant cannot be kept, and whose revocation reaches neither the
/// queue nor the service, is told to the person as a revocation that is still owed. A replacing
/// sign-in's code is exchanged; from then the account's grant cannot be read, the queue cannot be
/// read and the service refuses revocations. The attempt is reported as a grant that was not kept
/// and the browser is shown the whole of the owed page; the token was sent to the service once, and
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_whose_grant_cannot_be_kept_owes_a_revocation_that_neither_took() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    let exchange = broker.hold("/auth/oauth2/token");

    let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        // The code is out at the service. From here the grant and the queue cannot be read and the
        // service refuses what it is sent.
        std::fs::remove_file(&kept).expect("the grant's file is taken away");
        std::fs::create_dir(&kept).expect("a directory in the grant's place");
        std::fs::create_dir(&queue).expect("a directory in the queue's place");
        broker.refuse_revocations(true);
        exchange.release();
    });
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        NOT_KEPT_REVOCATION_OWED_PAGE,
        "the browser is told that the revocation is owed"
    );
    assert_eq!(report.last_attempt.as_ref(), Some(&AccountAttempt::NotKept));
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(2).as_str()),
        "the token was sent to the service at once, and refused"
    );
    std::fs::remove_dir(&queue).expect("the queue's place is given back");
    std::fs::remove_dir(&kept).expect("the grant's place is given back");
    host.stop().await;
}

/// KR-REQ-17.23: a sign-in the service refuses after issuing a token, whose revocation reaches
/// neither the queue nor the service, is told to the person as a revocation that is still owed. The
/// answer to the code carries another nonce than the sign-in asked for; the queue cannot be read and
/// the service refuses revocations from the moment the exchange is held. The attempt is reported as
/// refused by the service, and the browser is shown the whole of the owed page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_the_service_refuses_after_issuing_a_token_owes_a_revocation_that_neither_took() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    broker.answer_with_another_nonce();
    let exchange = broker.hold("/auth/oauth2/token");

    let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        std::fs::create_dir(&queue).expect("a directory in the queue's place");
        broker.refuse_revocations(true);
        exchange.release();
    });
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        SERVICE_REFUSED_REVOCATION_OWED_PAGE,
        "the browser is told that the revocation is owed"
    );
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::ServiceRefused)
    );
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(2).as_str()),
        "the token was sent to the service at once, and refused"
    );
    std::fs::remove_dir(&queue).expect("the queue's place is given back");
    host.stop().await;
}

/// KR-REQ-17.23: a sign-in the service refuses after issuing a token, whose revocation the queue
/// cannot take and the service takes by a send of the token alone, is not owed: the revocation is
/// ended. The same order as the case above with a service that takes the revocation: the queue
/// cannot be read from the moment the exchange is held. The attempt is reported as refused by the
/// service, the token was ended at the service, and the browser is shown the whole of the plain
/// page, with none of the owed sentences.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_the_service_refuses_after_issuing_a_token_the_queue_cannot_take_shows_the_plain_page()
 {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    broker.answer_with_another_nonce();
    let exchange = broker.hold("/auth/oauth2/token");

    let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        std::fs::create_dir(&queue).expect("a directory in the queue's place");
        exchange.release();
    });
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        SERVICE_REFUSED_PAGE,
        "the revocation is not owed, so the browser is told of the refusal alone"
    );
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::ServiceRefused)
    );
    assert_eq!(
        broker.revoked(),
        [broker.refresh(2)],
        "the token was ended at the service by a send of its own"
    );
    std::fs::remove_dir(&queue).expect("the queue's place is given back");
    host.stop().await;
}

/// What a refusal says beside its own words when the request had already ended the sign-in that
/// was waiting for the browser.
const EARLIER_SIGN_IN_CANCELLED: &str = "The sign-in that was waiting for the browser was cancelled \
     before this request was refused, and it stays cancelled.";

/// Which change of the account a case makes.
#[derive(Clone, Copy)]
enum Change {
    SignIn,
    SignOut,
}

impl Change {
    async fn under(
        self,
        client: &mut kr_ipc::client::LocalClient,
        host: &net_support::Host,
        action: ActionId,
    ) -> Result<(), ProtocolError> {
        match self {
            Self::SignIn => sign_in_on(client, host, action).await,
            Self::SignOut => sign_out_on(client, host, action).await.map(|_| ()),
        }
    }
}

/// Runs `change` under `action` over a sign-in that waits for the browser, owes this host a fence
/// at the change's second ask, which ends the sign-in that waits before it refuses, and returns
/// what the person is told. With `owed_when_told` the fence is still owed when the reply is told;
/// without it, it is given back before.
async fn told_of_a_change_refused_after_it_ended_a_waiting_sign_in(
    host: &net_support::Host,
    client: &mut kr_ipc::client::LocalClient,
    change: Change,
    action: ActionId,
    owed_when_told: bool,
) -> ProtocolError {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    let account = host.controller().host_account();
    let (arrived, go) = account.pause_before_it_asks_whether_it_stands();
    let (reply, go_reply) = host.controller().pause_before_a_reply_is_told();
    let (told, ()) = tokio::join!(change.under(client, host, action), async {
        tokio::time::timeout(WAIT, arrived)
            .await
            .expect("the change reaches its first ask")
            .expect("the pause is armed");
        let (again, go_again) = account.pause_before_it_asks_whether_it_stands();
        go.send(()).expect("the change goes on");
        tokio::time::timeout(WAIT, again)
            .await
            .expect("the change reaches its second ask")
            .expect("the pause is armed");
        host.controller().hold_fence(true);
        go_again.send(()).expect("the change goes on");
        tokio::time::timeout(WAIT, reply)
            .await
            .expect("the reply is about to be told")
            .expect("the pause is armed");
        if !owed_when_told {
            host.controller().hold_fence(false);
        }
        go_reply.send(()).expect("the reply is told");
    });
    host.controller().hold_fence(false);
    told.expect_err("a change under a fence this host owes is refused")
}

/// KR-REQ-09.09 and 17.54: a sign-in or a sign-out that ended the sign-in waiting for the browser
/// and is then refused at its second ask says, beside the refusal, that the earlier sign-in was
/// cancelled and stays cancelled. Where the authority still does not stand when the reply is told,
/// the person is told the outcome is not shown, which does not say that nothing was done. The
/// answer kept under the action says the same words on a repeat.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_refused_after_it_ended_a_waiting_sign_in_says_so_and_says_it_again_on_a_repeat() {
    for change in [Change::SignIn, Change::SignOut] {
        for owed_when_told in [false, true] {
            let broker = Broker::start().await;
            let owner = DeviceKeys::generate().expect("owner keys");
            let host =
                net_support::Host::start_with_document(&owner, &document_naming(&broker.origin))
                    .await;
            listen_for_sign_ins(&host);
            let _waiting = start_sign_in(&host).await;

            let action = ActionId::new(kr_ipc::new_uuid());
            let mut client = host.client().await;
            let told = told_of_a_change_refused_after_it_ended_a_waiting_sign_in(
                &host,
                &mut client,
                change,
                action,
                owed_when_told,
            )
            .await;
            assert_eq!(
                account_report(&host).await.state,
                AccountState::SignedOut,
                "the sign-in that waited is ended"
            );
            if owed_when_told {
                assert_eq!(
                    told.code,
                    kr_protocol::error::ErrorCode::OutcomeUnknown,
                    "{told:?}"
                );
            } else {
                assert_eq!(
                    told.code,
                    kr_protocol::error::ErrorCode::PermissionDenied,
                    "{told:?}"
                );
                assert!(
                    told.message.contains(EARLIER_SIGN_IN_CANCELLED),
                    "the refusal says the earlier sign-in was cancelled: {told:?}"
                );
            }

            let repeated = change
                .under(&mut client, &host, action)
                .await
                .expect_err("the repeat is answered from what the first left");
            assert_eq!(
                repeated.code,
                kr_protocol::error::ErrorCode::PermissionDenied,
                "{repeated:?}"
            );
            assert!(
                repeated.message.contains(EARLIER_SIGN_IN_CANCELLED),
                "the answer kept under the action says the same: {repeated:?}"
            );
            host.stop().await;
        }
    }
}

/// KR-REQ-09.09 and 17.54: a sign-in waits for the person for up to fifteen minutes, and keeps no
/// grant when the authority it was started under no longer stands when the person completes it: the
/// fence this host owes here, the owner's membership lease on a host that is exclusively
/// organisation-managed. What the service issued for the spent code is revoked, the queue holds the
/// revocation where the service cannot be reached, and the browser is told why. The control: with
/// nothing owed the same sign-in is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_completed_after_its_authority_ended_keeps_no_grant_and_revokes_what_was_issued()
{
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let (url, address) = start_sign_in(&host).await;
        broker.expect_sign_in(&url);

        host.controller().hold_fence(owed);
        let page = browser_answers(&address, &url, "the-code").await;
        host.controller().hold_fence(false);
        let report = settled(&host).await;
        if owed {
            assert!(
                page.contains("authority for this sign-in ended"),
                "the browser is told why: {page}"
            );
            assert_eq!(report.state, AccountState::SignedOut, "no grant is kept");
            assert_eq!(
                broker.revoked(),
                [broker.refresh(1)],
                "what the service issued is revoked"
            );
        } else {
            assert!(
                matches!(report.state, AccountState::SignedIn { .. }),
                "{report:?}"
            );
            assert!(broker.revoked().is_empty());
        }
        host.stop().await;
    }
}

/// KR-REQ-09.09 and 17.54: the ask that stands under the account's hold reads the owner's lease
/// first and the fence this host owes after it, because the reading of the lease waits for the
/// policy lock, which a policy commit holds across its storage writes. A fence owed in that wait
/// stops the sign-in: no grant is kept, what the service issued is revoked, and the browser is told
/// why. The control: with no fence owed the same sign-in is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_whose_lease_reading_waits_for_the_policy_lock_and_meets_a_fence_keeps_no_grant()
{
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let (url, address) = start_sign_in(&host).await;
        broker.expect_sign_in(&url);

        let (arrived, go) = host.controller().pause_before_the_policy_lock();
        let (page, ()) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
            tokio::task::spawn_blocking(move || {
                arrived.recv_timeout(std::time::Duration::from_secs(30))
            })
            .await
            .expect("the wait ends")
            .expect("the sign-in's ask reads the lease");
            host.controller().hold_fence(owed);
            go.send(()).expect("the reading goes on");
        });
        host.controller().hold_fence(false);
        let report = settled(&host).await;
        if owed {
            assert!(
                page.contains("authority for this sign-in ended"),
                "the browser is told why: {page}"
            );
            assert_eq!(report.state, AccountState::SignedOut, "no grant is kept");
            assert_eq!(
                broker.revoked(),
                [broker.refresh(1)],
                "what the service issued is revoked"
            );
        } else {
            assert!(
                matches!(report.state, AccountState::SignedIn { .. }),
                "{report:?}"
            );
            assert!(broker.revoked().is_empty());
        }
        host.stop().await;
    }
}

/// KR-REQ-17.54: a host that is exclusively organisation-managed answers to its owner's membership
/// lease, and a sign-in whose person completes it after that lease no longer stands keeps no grant
/// on the host: what the service issued is revoked and the browser is told why. The host is made
/// exclusively managed while the sign-in waits, with no lease presented: the owner then has nothing
/// to answer with, as when the lease the sign-in was started under runs out in the wait. The
/// control: where the host is not exclusively managed the same sign-in is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_on_an_exclusively_managed_host_whose_lease_ended_while_it_waited_keeps_no_grant()
{
    for lease_ended in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        let (url, address) = start_sign_in(&host).await;
        broker.expect_sign_in(&url);

        if lease_ended {
            host.controller()
                .update_policy(|policy| policy.set_exclusively_managed(true))
                .expect("the policy is written");
        }
        let page = browser_answers(&address, &url, "the-code").await;
        if lease_ended {
            // The host answers a status request to its lease too, so it is read once the host is
            // no longer held to one.
            host.controller()
                .update_policy(|policy| policy.set_exclusively_managed(false))
                .expect("the policy is written");
        }
        let report = settled(&host).await;
        if lease_ended {
            assert!(
                page.contains("authority for this sign-in ended"),
                "the browser is told why: {page}"
            );
            assert_eq!(report.state, AccountState::SignedOut, "no grant is kept");
            assert_eq!(
                broker.revoked(),
                [broker.refresh(1)],
                "what the service issued is revoked"
            );
        } else {
            assert!(
                matches!(report.state, AccountState::SignedIn { .. }),
                "{report:?}"
            );
            assert!(broker.revoked().is_empty());
        }
        host.stop().await;
    }
}

/// KR-REQ-09.09: a sign-in that is not kept because its authority ended is revoked at the service,
/// and where the service cannot be reached the revocation stands in the queue, which the daemon
/// sends when it next starts. The host holds no grant meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_revocation_of_a_sign_in_whose_authority_ended_stands_in_the_queue_until_the_next_start()
 {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);

    // The service cannot be reached when the unkept grant is revoked.
    broker.refuse_revocations(true);
    host.controller().hold_fence(true);
    let page = browser_answers(&address, &url, "the-code").await;
    host.controller().hold_fence(false);
    assert!(
        page.contains("authority for this sign-in ended"),
        "the browser is told why: {page}"
    );
    assert_eq!(settled(&host).await.state, AccountState::SignedOut);
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(1).as_str()),
        "the unkept grant was sent to the service at once, and refused"
    );

    // Nothing remembers it but the queue, which the daemon sends when it next starts.
    let stopped = host.shut_down().await;
    broker.refuse_revocations(false);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while broker.revoked().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon sends the revocation again");
    assert_eq!(broker.revoked(), [broker.refresh(1)]);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    host.stop().await;
}

/// KR-REQ-09.09 and 17.54: a token refresh keeps the account's lock across its request to the
/// service, and a sign-out that has passed its early asks waits for it. A fence this host comes to
/// owe while it waits stops the sign-out where the grant would go: the grant stays and no revocation
/// is queued or sent. The control: with no fence the same sign-out removes the grant it finds when
/// the lock is free and revokes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_that_waits_for_a_token_refresh_and_meets_a_fence_removes_nothing() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    // Tokens that last 20 seconds are always inside the margin the host replaces them in, so every
    // request for one is a refresh.
    sign_in_with(&host, broker.issue_grant(20)).await;
    let account = Arc::clone(host.controller().host_account());
    let mark = account
        .mark_at(&broker.origin)
        .expect("the host is signed in");

    // A refresh holds the account's lock while the service has not answered it.
    let at_the_service = broker.hold("/auth/oauth2/token");
    let refreshing = {
        let tokens = account.tokens_fixed_to(&broker.origin, mark);
        tokio::spawn(async move { tokens.token("voice").await.map(|_| ()) })
    };
    tokio::time::timeout(WAIT, at_the_service.reached())
        .await
        .expect("the refresh reaches the service");

    let (arrived, go) = account.pause_before_it_asks_whether_it_stands();
    let (answered, ()) = tokio::join!(
        sign_out_as(&host, ActionId::new(kr_ipc::new_uuid())),
        async {
            tokio::time::timeout(WAIT, arrived)
                .await
                .expect("the sign-out reaches its first ask")
                .expect("the pause is armed");
            let (again, go_again) = account.pause_before_it_asks_whether_it_stands();
            go.send(()).expect("the sign-out goes on");
            tokio::time::timeout(WAIT, again)
                .await
                .expect("the sign-out reaches its second ask")
                .expect("the pause is armed");
            go_again.send(()).expect("the sign-out goes on");
            // The change has begun once the second ask is past, and the sign-out then waits for the
            // lock the refresh keeps; the refresh is let go only after the fence is owed.
            tokio::time::timeout(WAIT, async {
                while !account.is_being_changed() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the sign-out begins its change");
            host.controller().hold_fence(true);
            at_the_service.release();
        }
    );
    host.controller().hold_fence(false);
    let refused = answered.expect_err("a sign-out whose request no longer stands is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    refreshing
        .await
        .expect("the refresh task ends")
        .expect("the refresh finishes");
    let state = account_report(&host).await.state;
    assert!(
        matches!(state, AccountState::SignedIn { .. }),
        "the grant is still held: {state:?}"
    );
    assert!(
        broker.revoked().is_empty(),
        "no revocation was queued or sent: {:?}",
        broker.revoked()
    );

    assert!(sign_out(&host).await.was_signed_in);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    assert_eq!(broker.revoked().len(), 1, "{:?}", broker.revoked());
    host.stop().await;
}

/// KR-REQ-09.09 and 17.54: a token refresh keeps the account's lock across its request to the
/// service, and a sign-in that has exchanged its code waits for it where the grant would be kept.
/// A fence this host comes to owe in that wait stops the sign-in there: the grant is not replaced
/// and what the service issued for the code is revoked. The control: with no fence the same
/// sign-in replaces the grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_waits_for_a_token_refresh_and_meets_a_fence_keeps_no_grant() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    for owed in [false, true] {
        let broker = Broker::start().await;
        let owner = DeviceKeys::generate().expect("owner keys");
        let host =
            net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
        listen_for_sign_ins(&host);
        // Tokens that last 20 seconds are always inside the margin the host replaces them in, so
        // every request for one is a refresh.
        sign_in_with(&host, broker.issue_grant(20)).await;
        let account = Arc::clone(host.controller().host_account());
        let mark = account
            .mark_at(&broker.origin)
            .expect("the host is signed in");
        let (url, address) = start_sign_in(&host).await;
        broker.expect_sign_in(&url);

        // The service holds the exchange of the code before it decides it, and then the answer to
        // a refresh that starts while the exchange waits: that answer is decided as the refresh
        // arrives and is still on its way when the exchange has been answered.
        let exchange = broker.hold_the_next("/auth/oauth2/token");
        let refresh = broker.hold_the_answer_to_the_next("/auth/oauth2/token");
        let browser =
            tokio::spawn(async move { browser_answers(&address, &url, "the-code").await });
        tokio::time::timeout(WAIT, exchange.reached())
            .await
            .expect("the exchange reaches the service");
        let refreshing = {
            let tokens = account.tokens_fixed_to(&broker.origin, mark);
            tokio::spawn(async move { tokens.token("voice").await.map(|_| ()) })
        };
        tokio::time::timeout(WAIT, refresh.reached())
            .await
            .expect("the refresh reaches the service");

        // The exchange is answered and the sign-in begins its change, then waits for the lock the
        // refresh keeps. The fence is owed after that wait began and before the refresh lets go.
        exchange.release();
        tokio::time::timeout(WAIT, async {
            while !account.is_being_changed() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the sign-in begins its change");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        host.controller().hold_fence(owed);
        refresh.release();
        let page = browser.await.expect("the browser's answer ends");
        host.controller().hold_fence(false);
        refreshing
            .await
            .expect("the refresh task ends")
            .expect("the refresh finishes");

        let report = settled(&host).await;
        assert!(
            matches!(report.state, AccountState::SignedIn { .. }),
            "the host stays signed in: {report:?}"
        );
        if owed {
            assert!(
                page.contains("authority for this sign-in ended"),
                "the browser is told why: {page}"
            );
            assert_eq!(
                broker.revoked(),
                [broker.refresh(3)],
                "what the service issued for the code is revoked and the grant held stays"
            );
        } else {
            assert!(!page.contains("authority for this sign-in ended"), "{page}");
            assert_eq!(
                broker.revoked(),
                [broker.refresh(2)],
                "the sign-in replaced the grant, whose own token is revoked"
            );
        }
        host.stop().await;
    }
}

/// KR-REQ-09.09: a sign-in asks the admission it carries again before it ends the sign-in that
/// waits. A fence this host comes to owe in the wait stops it: the earlier sign-in is not ended and
/// the new one does not start. The control: with no fence the new sign-in takes the earlier one's
/// place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_meets_a_fence_before_it_ends_a_waiting_sign_in_ends_nothing() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let (_, earlier) = start_sign_in(&host).await;

    let refused = answered_with_a_fence_owed_at_the_ask(&host, false, try_sign_in(&host))
        .await
        .expect_err("a sign-in under a fence this host owes is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    let AccountState::WaitingForBrowser {
        redirect_address, ..
    } = account_report(&host).await.state
    else {
        panic!("the earlier sign-in is still waiting");
    };
    assert_eq!(redirect_address, earlier, "and it is the earlier one");

    try_sign_in(&host).await.expect("with no fence it starts");
    let AccountState::WaitingForBrowser {
        redirect_address, ..
    } = account_report(&host).await.state
    else {
        panic!("the new sign-in waits");
    };
    assert_ne!(
        redirect_address, earlier,
        "and it took the earlier one's place"
    );
    host.stop().await;
}

/// KR-REQ-09.09: a sign-in asks the admission it carries again once it has the address the browser
/// comes back to, before it shows itself as waiting. A fence this host comes to owe in between stops
/// it: the host is not left waiting for a browser. The control: with no fence the same sign-in waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_meets_a_fence_before_it_waits_for_the_browser_does_not_wait() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);

    let refused = answered_with_a_fence_owed_at_the_ask(&host, true, try_sign_in(&host))
        .await
        .expect_err("a sign-in under a fence this host owes is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);

    try_sign_in(&host).await.expect("with no fence it starts");
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::WaitingForBrowser { .. }
    ));
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call closes under the account it started under, and a start waits on the
/// broker for seconds before it is recorded. While it waits, signing out is refused and a browser
/// answer ends its sign-in unspent, so the account the start asked under is the one that closes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_never_changes_under_a_call_whose_start_is_waiting_on_the_broker() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let held = broker.hold("/api/voice/sessions");

    let (started, ()) = tokio::join!(
        async {
            let started: VoiceStartResult = mutate(
                &session,
                host.environment_id,
                Method::VoiceStart,
                &start_params(session_id, &prepared),
            )
            .await
            .to_typed()
            .expect("a start result");
            started
        },
        async {
            held.reached().await;
            // The call is not recorded yet: the broker has not answered. A sign-out is refused.
            let refused = sign_out_as(&host, ActionId::new(kr_ipc::new_uuid()))
                .await
                .expect_err("a call is starting");
            assert_eq!(
                refused.code,
                kr_protocol::error::ErrorCode::ResourceUnavailable,
                "{refused:?}"
            );
            // And the browser coming back ends the waiting sign-in before its code is spent.
            let _ = browser_answers(&address, &url, "the-code").await;
            let report = settled(&host).await;
            assert_eq!(
                report.last_attempt.as_ref(),
                Some(&AccountAttempt::CallOpen)
            );
            assert!(
                matches!(report.state, AccountState::SignedIn { .. }),
                "the account is as it was: {report:?}"
            );
            assert!(
                broker
                    .seen()
                    .iter()
                    .all(|request| request.path != "/auth/oauth2/token"),
                "the code was not spent"
            );
            held.release();
        }
    );
    let VoiceStartOutcome::Started { session: call } = started.outcome else {
        panic!("the broker created the call: {:?}", started.outcome);
    };
    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    let closes: Vec<_> = broker
        .seen()
        .into_iter()
        .filter(|request| request.path.starts_with("/api/voice/sessions"))
        .collect();
    assert_eq!(closes.len(), 2, "the start and the close: {closes:?}");
    for request in closes {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {}", broker.access(1)).as_str()),
            "{} carried the account the call started under",
            request.path
        );
    }
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a stop removes the call's record before it tells the broker, and the
/// close asks for a token of its own. Until the broker has been told, signing out is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_never_changes_under_a_call_whose_close_is_not_finished() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, call) = start_a_call(&host, &owner).await;
    let held = broker.hold("/api/voice/sessions/call-1/close");

    let (_stopped, ()) = tokio::join!(
        async {
            mutate(
                &session,
                host.environment_id,
                Method::VoiceStop,
                &VoiceStopParams {
                    voice_session_id: call.voice_session_id,
                },
            )
            .await
        },
        async {
            held.reached().await;
            // The record is gone and the broker has not been told: the call is still open.
            let refused = sign_out_as(&host, ActionId::new(kr_ipc::new_uuid()))
                .await
                .expect_err("a close is not finished");
            assert_eq!(
                refused.code,
                kr_protocol::error::ErrorCode::ResourceUnavailable,
                "{refused:?}"
            );
            assert!(matches!(
                account_report(&host).await.state,
                AccountState::SignedIn { .. }
            ));
            held.release();
        }
    );
    let close = broker
        .seen()
        .into_iter()
        .find(|request| request.path == "/api/voice/sessions/call-1/close")
        .expect("the broker was told");
    assert_eq!(
        close.authorization.as_deref(),
        Some(format!("Bearer {}", broker.access(1)).as_str()),
        "the close carried the account the call started under"
    );
    assert!(sign_out(&host).await.was_signed_in);
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call that opens while a sign-in's code is being exchanged leaves the
/// account as it was. The grant the exchange brought is revoked, and when the service cannot be told
/// at once it is told when the daemon next starts; the call closes under the account it started
/// under.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_opens_while_a_sign_in_is_exchanged_leaves_the_account_as_it_was() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let exchange = broker.hold("/auth/oauth2/token");
    // The new grant's revocation is refused, as a service that cannot be reached refuses it.
    broker.refuse_revocations(true);

    let (page, call) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        // The code is out at the service. A call opens now, under the account signed in.
        let started = start_a_call(&host, &owner).await;
        exchange.release();
        started
    });
    assert_eq!(page_words(&page), CALL_OPEN_PAGE);
    let (_device, session, call) = call;
    let report = settled(&host).await;
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::CallOpen)
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the account is as it was: {report:?}"
    );
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation of the grant that came for the turned-away sign-in"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/auth/oauth2/revoke"
                && request.body["token"] == broker.refresh(2).as_str()),
        "the turned-away grant was sent to the service at once, and refused"
    );

    let _ = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await;
    let close = broker
        .seen()
        .into_iter()
        .find(|request| request.path == "/api/voice/sessions/call-1/close")
        .expect("the broker was told");
    assert_eq!(
        close.authorization.as_deref(),
        Some(format!("Bearer {}", broker.access(1)).as_str()),
        "the close carried the account the call started under"
    );

    // The turned-away grant is revoked when the daemon next starts, though nothing remembers it
    // but the queue.
    let stopped = host.shut_down().await;
    broker.refuse_revocations(false);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while broker.revoked().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon sends the revocation again");
    assert_eq!(broker.revoked(), [broker.refresh(2)]);
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::SignedIn { .. }
    ));
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: while an account is being changed a request for a token waits for the
/// change to end. A sign-in whose identity read names another account is undone, so a call that
/// began under the grant it was about to remove would have lost its account: the start waits, and
/// when the grant is gone it is refused and creates nothing at the broker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_meets_an_account_being_changed_waits_and_is_refused_when_the_change_leaves_none()
 {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    // The keeper's try under this sign-in is over before the account is changed, so the request for
    // a token that waits below is the start's.
    seen_after_the_scopes_were_read(&broker).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    broker.name_another_account();
    // The grant is kept and the identity read follows: the account is being changed meanwhile.
    let identity = broker.hold("/auth/oauth2/userinfo");

    let (_page, started) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        identity.reached().await;
        let params = start_params(session_id, &prepared);
        let start = try_mutate(&session, host.environment_id, Method::VoiceStart, &params);
        let release = async {
            // The start is waiting for its token while the gate is up: a condition of the daemon,
            // not a time. Nothing has reached the broker for it.
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while host.controller().host_account().token_requests_waiting() == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the start's request for a token waits for the change to end");
            assert!(
                broker
                    .seen()
                    .iter()
                    .all(|request| !request.path.starts_with("/api/voice/sessions")),
                "nothing reached the broker while the account was being changed"
            );
            assert_eq!(
                machine_publish_asks(&host),
                1,
                "a second token for the listing scope was asked before the identity was released"
            );
            identity.release();
        };
        let (started, ()) = tokio::join!(start, release);
        started
    });
    let report = settled(&host).await;
    assert_eq!(report.state, AccountState::SignedOut, "{report:?}");
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::NotForThisAttempt)
    );
    let made = started
        .ok()
        .and_then(|value| value.to_typed::<VoiceStartResult>().ok())
        .is_some_and(|result| matches!(result.outcome, VoiceStartOutcome::Started { .. }));
    assert!(!made, "no call was made under an account that was going");
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| !request.path.starts_with("/api/voice/sessions")),
        "nothing was created at the broker"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a start that meets an account being changed waits for the change to end
/// and is made under the account the change leaves. A sign-in whose identity agrees keeps the new
/// account: the start is held at the gate until the identity read ends, nothing reaches the broker
/// meanwhile, and the call is then created under the new account's token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_meets_an_account_being_changed_waits_and_is_made_under_the_account_it_leaves()
{
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    // The keeper's try under this sign-in is over before the account is changed, so the request for
    // a token that waits below is the start's.
    seen_after_the_scopes_were_read(&broker).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let identity = broker.hold("/auth/oauth2/userinfo");

    let (_page, started) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        identity.reached().await;
        let params = start_params(session_id, &prepared);
        let start = try_mutate(&session, host.environment_id, Method::VoiceStart, &params);
        let release = async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while host.controller().host_account().token_requests_waiting() == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the start's request for a token waits for the change to end");
            assert!(
                broker
                    .seen()
                    .iter()
                    .all(|request| !request.path.starts_with("/api/voice/sessions")),
                "nothing reached the broker while the account was being changed"
            );
            assert_eq!(
                machine_publish_asks(&host),
                1,
                "a second token for the listing scope was asked before the identity was released"
            );
            identity.release();
        };
        let (started, ()) = tokio::join!(start, release);
        started
    });
    let report = settled(&host).await;
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the sign-in is kept: {report:?}"
    );
    let result: VoiceStartResult = started
        .expect("the start is answered")
        .to_typed()
        .expect("a start result");
    assert!(matches!(result.outcome, VoiceStartOutcome::Started { .. }));
    let creation = broker
        .seen()
        .into_iter()
        .find(|request| request.path == "/api/voice/sessions")
        .expect("the call was created at the broker");
    assert_eq!(
        creation.authorization.as_deref(),
        Some(format!("Bearer {}", broker.access(2)).as_str()),
        "the call was made under the account the change left"
    );
    host.stop().await;
}

/// KR-REQ-17.23: a turned-away grant whose queue cannot be written is still sent to the service,
/// once: a token the host cannot remember is not dropped unsent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turned_away_grant_the_queue_cannot_hold_is_still_sent_to_the_service() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    // The preparation asks for a token, which settles what the daemon found when it started.
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    // The queue cannot be read: a directory stands where its file would be.
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    let queue = kept.with_file_name("revoke");
    std::fs::create_dir(&queue).expect("a directory in the queue's place");
    let exchange = broker.hold("/auth/oauth2/token");

    let (_page, started) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        let params = start_params(session_id, &prepared);
        let started = mutate(&session, host.environment_id, Method::VoiceStart, &params).await;
        exchange.release();
        started
    });
    let started: VoiceStartResult = started.to_typed().expect("a start result");
    assert!(matches!(started.outcome, VoiceStartOutcome::Started { .. }));
    let report = settled(&host).await;
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::CallOpen)
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the account is as it was: {report:?}"
    );
    assert_eq!(
        broker.revoked(),
        [broker.refresh(2)],
        "the grant that could not be queued was sent to the service once"
    );
    host.stop().await;
}

/// KR-REQ-17.23: a sign-in the host cannot keep (its store cannot be read where the grant goes) is
/// ended at the service: the token the exchange brought is queued or sent, and not dropped. The
/// queue's send fails at the grant's read and the token's own send is taken, so the revocation is
/// not owed and the browser is shown the whole of the plain page, with none of the owed sentences.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_the_host_cannot_keep_is_sent_to_the_service_to_be_ended() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    // The preparation asks for a token, which settles what the daemon found when it started.
    let _prepared = ready(&host, &owner).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    // The kept grant cannot be read, so the new one cannot replace it: a directory stands in its
    // place.
    let kept = account_item_in(&host.tree().environment().secrets_dir(), "session");
    std::fs::remove_file(&kept).expect("the grant is set aside");
    std::fs::create_dir(&kept).expect("a directory in its place");

    let page = browser_answers(&address, &url, "the-code").await;
    let report = settled(&host).await;
    assert_eq!(
        page_words(&page),
        NOT_KEPT_PAGE,
        "the revocation is not owed, so the browser is told of the grant alone"
    );
    assert_eq!(report.last_attempt.as_ref(), Some(&AccountAttempt::NotKept));
    assert_eq!(
        broker.revoked(),
        [broker.refresh(2)],
        "the token the exchange brought was ended"
    );
    host.stop().await;
}

/// KR-REQ-17.23: an answer the host refuses after the service issued tokens for it (here an identity
/// token that carries a nonce the sign-in did not ask for) has those tokens ended, and leaves the host
/// signed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_the_service_refuses_after_issuing_tokens_has_them_ended() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    listen_for_sign_ins(&host);
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    broker.answer_with_another_nonce();

    let _ = browser_answers(&address, &url, "the-code").await;
    let report = settled(&host).await;
    assert_eq!(report.state, AccountState::SignedOut, "{report:?}");
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::ServiceRefused)
    );
    assert_eq!(
        broker.revoked(),
        [broker.refresh(1)],
        "the tokens issued for the refused answer were ended"
    );
    host.stop().await;
}

/// KR-REQ-17.23: a host whose broker moved off the managed service still reaches the account
/// service for what it keeps. It shows the grant, presents none, and signs out: the grant is revoked
/// at the service that issued it and nothing of it reaches the new broker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_moved_off_the_managed_broker_can_still_end_the_sign_in_it_keeps() {
    let account = Broker::start().await;
    let other = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&account.origin)).await;
    sign_in_with(&host, account.issue_grant(600)).await;

    let mut stopped = host.shut_down().await;
    net_support::write_document(stopped.tree(), &document_naming(&other.origin));
    stopped.account_service_stays_at(&account.origin);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;

    let report = account_report(&host).await;
    assert_eq!(report.service.as_ref(), Some(&account.origin));
    assert_eq!(
        report.unavailable.as_ref(),
        Some(&SignInUnavailable::BrokerIsAnotherService)
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the grant it keeps is shown: {report:?}"
    );
    let (_device, _session, _session_id, prepared) = ready(&host, &owner).await;
    assert!(
        prepared.managed().is_none(),
        "no account is presented to the other broker"
    );
    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("this broker is not the account service");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::HostNotConfigured,
        "{refused:?}"
    );

    assert!(sign_out(&host).await.was_signed_in);
    assert_eq!(account.revoked(), [account.refresh(1)]);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    assert!(other.seen().is_empty(), "the other broker was sent nothing");
    host.stop().await;
}

/// KR-REQ-17.23: when the store cannot be read to settle what an earlier run left, no token is
/// presented, and the next request tries again: a grant whose revocation was queued is never used
/// because settling it failed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_the_store_could_not_settle_is_not_presented_until_it_is_settled() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    // The second sign-in replaces the first, whose revocation the service refuses: it is queued.
    sign_in_with(&host, broker.issue_grant(600)).await;
    broker.refuse_revocations(true);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let stopped = host.shut_down().await;
    broker.refuse_revocations(false);
    let queue = account_item(&stopped, "revoke");
    let moved = queue.with_extension("moved");
    // The item cannot be read: a directory stands where the file was.
    std::fs::rename(&queue, &moved).expect("the queue is set aside");
    std::fs::create_dir(&queue).expect("a directory in its place");
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;

    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    assert!(
        prepared.managed().is_none(),
        "no account is presented while the store cannot be settled"
    );
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| request.authorization.is_none()),
        "the broker was shown no account"
    );

    std::fs::remove_dir(&queue).expect("the directory goes");
    std::fs::rename(&moved, &queue).expect("the queue is back");
    let prepared: VoicePrepareResult = session
        .read(
            Method::VoicePrepare,
            &VoicePrepareParams {
                session_ids: [session_id].into_iter().collect(),
                selected: CanonicalSet::from_iter([]),
            },
        )
        .await
        .expect("the host answers what a call would be");
    assert!(
        prepared.managed().is_some(),
        "the account is presented once it is settled: {:?}",
        prepared.unavailable()
    );
    assert_eq!(broker.revoked(), [broker.refresh(1)]);
    host.stop().await;
}

/// The file the host's account keeps `item` in, found under a daemon's secret store.
fn account_item_in(secrets: &std::path::Path, item: &str) -> std::path::PathBuf {
    fn find(directory: &std::path::Path, item: &str, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                find(&path, item, found);
            } else if path.file_name().is_some_and(|name| name == item)
                && path
                    .parent()
                    .is_some_and(|parent| parent.ends_with("account"))
                && path.to_string_lossy().contains("host-account")
            {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    find(secrets, item, &mut found);
    assert_eq!(found.len(), 1, "one {item} item of the account: {found:?}");
    found.remove(0)
}

/// The file the host's account keeps `item` in, found under the stopped daemon's secret store.
fn account_item(stopped: &net_support::Stopped, item: &str) -> std::path::PathBuf {
    account_item_in(&stopped.tree().environment().secrets_dir(), item)
}

/// KR-REQ-17.23: the token the service rotates is the one the next request presents: each refresh
/// presents the refresh token the last one issued, once, so the service never sees a spent token
/// and ends the family.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_refresh_presents_the_token_the_last_one_issued() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    // Tokens that last 20 seconds are always inside the margin the host replaces them in.
    sign_in_with(&host, broker.issue_grant(20)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    let terms = prepared
        .managed()
        .unwrap_or_else(|| panic!("the service's terms: {:?}", prepared.unavailable()));
    let _: VoiceStartResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: "v=0\r\n".to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some(terms.rate.version.clone()),
        },
    )
    .await
    .to_typed()
    .expect("a start result");

    let refreshes = broker.refreshes();
    assert!(refreshes.len() >= 2, "{refreshes:?}");
    for (index, presented) in refreshes.iter().enumerate() {
        assert_eq!(
            presented,
            &broker.refresh(u32::try_from(index).expect("a small count") + 1),
            "each refresh presents the token the last one issued: {refreshes:?}"
        );
    }
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::SignedIn { .. }
        ),
        "the family is still honoured"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: when the service ends the sign-in during a call, the call's stop still
/// ends it here at once: the grant is revoked, the service is not told because no token can be
/// presented, and the host says the sign-in ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_service_ended_the_sign_in_still_revokes_the_calls_grant() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(20)).await;
    let (_device, session, session_id, prepared) = ready(&host, &owner).await;
    let terms = prepared
        .managed()
        .unwrap_or_else(|| panic!("the service's terms: {:?}", prepared.unavailable()));
    let started: VoiceStartResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: "v=0\r\n".to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some(terms.rate.version.clone()),
        },
    )
    .await
    .to_typed()
    .expect("a start result");
    let VoiceStartOutcome::Started { session: call } = started.outcome else {
        panic!("the broker created the call: {:?}", started.outcome);
    };

    broker.end_the_sign_in();
    let stopped: kr_protocol::voice::VoiceStopResult = mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await
    .to_typed()
    .expect("a stop result");
    assert!(
        !stopped.broker_notified,
        "no token could be presented, so the service was not told"
    );
    assert!(
        broker
            .seen()
            .iter()
            .all(|request| request.path != "/api/voice/sessions/call-1/close"),
        "the close never reached the service"
    );
    assert_eq!(account_report(&host).await.state, AccountState::Ended);
    host.stop().await;
}

/// A call a paired device started and then went silent on: the device never stops it.
///
/// Returns the device's session, so a test can show that a late stop from it finds nothing.
async fn a_call_whose_phone_went_silent(
    host: &net_support::Host,
    owner: &DeviceKeys,
) -> (
    net_support::Device,
    kr_client::session::Session,
    Box<kr_protocol::voice::VoiceSessionDescriptor>,
) {
    start_a_call(host, owner).await
}

/// KR-REQ-17.23 and 15.17: a phone that is lost mid-call never stops its call, and the host does
/// not keep sign-in and sign-out refused for it. While the service holds the call open the refusal
/// stands, as it does for a call whose device is there. Once the service says it ended the call,
/// the host ends the call's record as a stop would, revoking its grant and telling the service
/// under the account the call was made under, and the sign-out is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_service_ended_no_longer_holds_sign_out_refused_when_its_phone_went_silent() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, session, call) = a_call_whose_phone_went_silent(&host, &owner).await;

    // The service holds the call open: the host asks, and the refusal stands.
    let refused = sign_out_as(&host, ActionId::new(kr_ipc::new_uuid()))
        .await
        .expect_err("the service still holds the call open");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/api/voice/sessions/current"),
        "the host asked the service whether it still holds the call"
    );
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::SignedIn { .. }
    ));
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 1);

    // The service ends the call, and the device says nothing.
    broker.end_the_call();
    let signed_out = sign_out(&host).await;
    assert!(signed_out.was_signed_in);
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);

    // The call's record left as a stop's would: nothing of it is left on the host, and the
    // service was told under the account the call was made under, before that account went.
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 0);
    let closes: Vec<_> = broker
        .seen()
        .into_iter()
        .filter(|request| request.path == "/api/voice/sessions/call-1/close")
        .collect();
    assert_eq!(closes.len(), 1, "the service was told once");
    assert_eq!(
        closes[0].authorization.as_deref(),
        Some(format!("Bearer {}", broker.access(1)).as_str())
    );
    let late = try_mutate(
        &session,
        host.environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await
    .expect_err("the call's record is gone, so a late stop finds nothing");
    assert!(!late.to_string().is_empty());
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call whose own deadline has passed is over whatever its device did
/// and whatever the service can be asked. Before the deadline a service that cannot be asked
/// leaves the call open, and the sign-out is refused; at the deadline the sign-out is made, and
/// the call's record is ended as a stop would end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_past_its_deadline_no_longer_holds_sign_out_refused_when_its_phone_went_silent() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = net_support::MovedWall::new();
    let host = net_support::Host::start_with_document_clocks(
        &owner,
        &document_naming(&broker.origin),
        wall.clocks(),
    )
    .await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, _session, _call) = a_call_whose_phone_went_silent(&host, &owner).await;
    broker.fail_to_say_what_the_call_is_doing();

    let refused = sign_out_as(&host, ActionId::new(kr_ipc::new_uuid()))
        .await
        .expect_err("a call that cannot be asked about is held open until its deadline");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 1);

    // The call was asked for 600 seconds, and the clock passes them.
    wall.advance(std::time::Duration::from_secs(601));
    assert!(sign_out(&host).await.was_signed_in);
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 0);
    assert!(
        broker
            .seen()
            .iter()
            .any(|request| request.path == "/api/voice/sessions/call-1/close"),
        "the service was told the call is over"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call whose deadline passes while the service is being asked about it
/// is still open to the request that was asking. The account does not change while the call's
/// record is there to be closed under it: the request is refused, nothing is revoked, and the next
/// request ends the record, tells the service under the account the call was made under, and is
/// made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_whose_deadline_passes_while_the_service_is_asked_keeps_the_account_as_it_is() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = net_support::MovedWall::new();
    let host = net_support::Host::start_with_document_clocks(
        &owner,
        &document_naming(&broker.origin),
        wall.clocks(),
    )
    .await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (_device, _session, _call) = a_call_whose_phone_went_silent(&host, &owner).await;

    // The service is asked about the call, and the call's deadline passes before it answers that
    // the call is still open.
    let asked = broker.hold("/api/voice/sessions/current");
    let (answer, ()) = tokio::join!(
        sign_out_as(&host, ActionId::new(kr_ipc::new_uuid())),
        async {
            asked.reached().await;
            wall.advance(std::time::Duration::from_secs(601));
            asked.release();
        }
    );
    let refused = answer.expect_err("the call's record was still there when the request looked");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "{refused:?}"
    );
    assert!(matches!(
        account_report(&host).await.state,
        AccountState::SignedIn { .. }
    ));
    assert!(broker.revoked().is_empty(), "nothing was revoked");
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 1);

    assert!(sign_out(&host).await.was_signed_in);
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 0);
    let closes: Vec<_> = broker
        .seen()
        .into_iter()
        .filter(|request| request.path == "/api/voice/sessions/call-1/close")
        .collect();
    assert_eq!(closes.len(), 1, "the service was told once");
    assert_eq!(
        closes[0].authorization.as_deref(),
        Some(format!("Bearer {}", broker.access(1)).as_str()),
        "the close carried the account the call was made under"
    );
    host.stop().await;
}

/// KR-REQ-17.23 and 15.17: a call that opens while a sign-in's code is being exchanged, and whose
/// deadline passes before the exchange answers, still leaves the account as it was: the record is
/// there to be closed under the account it was made under, so the new grant is revoked and the
/// attempt ends as `call_open`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_whose_deadline_passes_while_a_sign_in_is_exchanged_keeps_the_account_as_it_is() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = net_support::MovedWall::new();
    let host = net_support::Host::start_with_document_clocks(
        &owner,
        &document_naming(&broker.origin),
        wall.clocks(),
    )
    .await;
    listen_for_sign_ins(&host);
    sign_in_with(&host, broker.issue_grant(600)).await;
    let (url, address) = start_sign_in(&host).await;
    broker.expect_sign_in(&url);
    let exchange = broker.hold("/auth/oauth2/token");

    let (page, _call) = tokio::join!(browser_answers(&address, &url, "the-code"), async {
        exchange.reached().await;
        // The code is out at the service. A call opens now, under the account signed in, and its
        // deadline passes before the service answers.
        let started = start_a_call(&host, &owner).await;
        wall.advance(std::time::Duration::from_secs(601));
        exchange.release();
        started
    });
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    let report = settled(&host).await;
    assert_eq!(
        report.last_attempt.as_ref(),
        Some(&AccountAttempt::CallOpen)
    );
    assert!(
        matches!(report.state, AccountState::SignedIn { .. }),
        "the account is as it was: {report:?}"
    );
    assert_eq!(
        broker.revoked(),
        [broker.refresh(2)],
        "the grant the exchange brought was ended"
    );
    assert_eq!(host.controller().voice().coordinator().live_sessions(), 1);
    host.stop().await;
}

/// KR-REQ-17.23: what the host keeps of a sign-in is reached only through the service that issued
/// it. A host restarted for another service finds no account, presents nothing to it and sends it
/// nothing of the first service's; the first service's account is still there when the host is
/// configured for it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_signed_in_at_one_service_is_reached_only_through_that_service() {
    let first = Broker::start().await;
    let second = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&first.origin)).await;
    sign_in_with(&host, first.issue_grant(600)).await;
    // The host's keeper of the account's list reads which scopes the first service offers, once,
    // with no token, as soon as it holds the sign-in. That read is the whole of what the service
    // is sent while the host is configured for it.
    let sent_to_the_first = seen_after_the_scopes_were_read(&first).await;
    assert!(
        sent_to_the_first.len() == 1 && is_the_public_read(&sent_to_the_first[0]),
        "the first service was sent one read of its public metadata and nothing else: {sent_to_the_first:?}"
    );

    let stopped = host.shut_down().await;
    net_support::write_document(stopped.tree(), &document_naming(&second.origin));
    let settings = stopped.settings().clone();
    let host = stopped.start(settings.clone()).await;
    assert_eq!(account_report(&host).await.state, AccountState::SignedOut);
    let (_device, _session, _session_id, prepared) = ready(&host, &owner).await;
    assert!(
        prepared.managed().is_none(),
        "no terms were read with an account that belongs to another service"
    );
    assert!(
        second.seen().is_empty(),
        "the second service was sent nothing"
    );

    // A sign-in at the second service replaces nothing of the first's, and tells the second
    // nothing of it.
    sign_in_with(&host, second.issue_grant(600)).await;
    for request in second.seen() {
        let text = request.body.to_string();
        assert!(
            !text.contains(&first.refresh(1)) && !text.contains(&first.access(1)),
            "the second service was sent the first's credentials: {text}"
        );
    }
    let sent_to_the_first_in_the_end = first.seen();
    assert!(
        sent_to_the_first_in_the_end.len() == 1
            && is_the_public_read(&sent_to_the_first_in_the_end[0]),
        "the first service was sent the one read of its public metadata and nothing after it: {sent_to_the_first_in_the_end:?}"
    );
    assert!(first.revoked().is_empty());

    let stopped = host.shut_down().await;
    net_support::write_document(stopped.tree(), &document_naming(&first.origin));
    let host = stopped.start(settings).await;
    assert!(
        matches!(
            account_report(&host).await.state,
            AccountState::SignedIn { .. }
        ),
        "the first service's account is where it was left"
    );
    host.stop().await;
}

/// KR-REQ-17.23: a revocation the service did not acknowledge is sent again when the daemon next
/// starts, before it hands out a token: the replaced grant's refresh token is not left live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_the_service_did_not_acknowledge_is_sent_again_when_the_daemon_starts() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &document_naming(&broker.origin)).await;
    sign_in_with(&host, broker.issue_grant(600)).await;
    broker.refuse_revocations(true);
    sign_in_with(&host, broker.issue_grant(600)).await;
    assert!(
        broker.revoked().is_empty(),
        "the service refused the revocation of the replaced grant"
    );

    let stopped = host.shut_down().await;
    broker.refuse_revocations(false);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while broker.revoked().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon sends the revocation again");
    assert_eq!(broker.revoked(), [broker.refresh(1)]);
    host.stop().await;
}

/// KR-REQ-17.23: a host whose voice broker is not the account service has nothing to sign in to. It
/// says so, refuses to start a sign-in, and presents no account to the broker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_broker_is_not_the_account_service_signs_in_nowhere() {
    let broker = Broker::start().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    // The account service stays at its own origin, which the stand-in is not at.
    let host = net_support::Host::start_with_document_at(
        &owner,
        &document_naming(&broker.origin),
        net_support::AccountAt::Managed,
    )
    .await;
    let report = account_report(&host).await;
    assert_eq!(
        report.unavailable.as_ref(),
        Some(&SignInUnavailable::BrokerIsAnotherService)
    );
    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("there is no account service to sign in at");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::HostNotConfigured,
        "{refused:?}"
    );
    // Signing out needs no broker: with no account kept there is nothing to end, and it says so.
    assert!(!sign_out(&host).await.was_signed_in);
    let (_device, _session, _session_id, prepared) = ready(&host, &owner).await;
    assert!(prepared.managed().is_none(), "no terms were read");
    assert!(broker.seen().is_empty(), "the broker was sent nothing");
    host.stop().await;
}

/// KR-REQ-17.23: a host that names no managed service has nowhere to sign in, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_names_no_service_refuses_to_sign_in() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &ConfigurationDocument::empty()).await;
    let refused = host
        .client()
        .await
        .mutate(
            Method::AccountSignIn,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AccountSignInParams {},
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("there is no service to sign in at");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::HostNotConfigured,
        "{refused:?}"
    );
    let report = account_report(&host).await;
    assert_eq!(report.state, AccountState::SignedOut);
    assert_eq!(
        report.unavailable.as_ref(),
        Some(&SignInUnavailable::NoManagedService)
    );
    host.stop().await;
}

/// The account token an earlier version of this host had an operator import held no refresh
/// credential, so it is removed when the daemon starts, and the operator is told to sign in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_token_an_earlier_host_imported_is_removed_when_the_daemon_starts() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host =
        net_support::Host::start_with_document(&owner, &ConfigurationDocument::empty()).await;
    let stopped = host.shut_down().await;
    let old = stopped
        .tree()
        .paths()
        .runtime_root()
        .join("account-token.json");
    std::fs::write(&old, b"{}").expect("the old file");
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;
    assert!(!old.exists(), "the old file is gone");
    host.stop().await;
}
