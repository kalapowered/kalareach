//! Signing in through the system browser: the request, the checks on its answer, the exchange, the
//! refresh, the one lock, sign-out and recovery.
//!
//! Section 17: native applications are registered public OAuth clients using the system browser,
//! the authorisation-code flow with S256 PKCE, exact registered redirects, state and issuer and
//! audience checks, rotating refresh tokens whose replay revokes the family, and native secure
//! storage. Each test names the rule it holds; where a rule is a check, the accepted answer sits
//! beside the refused one so that removing the check fails the test.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use kr_client::error::{ClientError, Result};
use kr_client::services::account::{
    ACCOUNT_ORIGIN, AUTHORIZE_PATH, AccountHttp, AccountIdentity, AccountService, AccountStatus,
    AccountToken, AccountTokenSource, AccountUsage, Answer, AnswerFault, AuthorisationGrant,
    AuthorisationRequest, Carrier, Client, Commit, Exchanged, ISSUER, IdentityRead, IssuedGrant,
    LEASE_SCOPE, ManagedAccountService, PendingAuthorisation, RELYING_PARTY_ID, REQUESTED_SCOPES,
    Redirect, RefreshToken, Refreshed, SignedInAccount, StoredGrant, TOKEN_PATH, USAGE_PATH,
    USAGE_SCOPE, Unrevoked, UsageLine, UsageResource, code_challenge, issuer_of,
};
use kr_client::services::{ServiceFuture, ServiceHeader, ServiceHttpAnswer};
use kr_crypto::store::{MemoryStore, SecretName, SecretStore};
use kr_protocol::error::{ErrorCode, ProtocolError};
use url::Url;

/* ---- The request --------------------------------------------------------------------------- */

/// RFC 7636 appendix B: this verifier gives this challenge under S256.
#[test]
fn the_s256_challenge_is_the_one_rfc_7636_gives() {
    assert_eq!(
        code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

fn parameters(url: &Url) -> BTreeMap<String, Vec<String>> {
    let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in url.query_pairs() {
        all.entry(name.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    all
}

fn base64url_43(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// KR-REQ-17.19: the hand-off goes to the fixed origin, whose host is the relying party, with
/// exactly the parameters the registered public client sends, for every client and redirect.
#[test]
fn a_request_names_the_fixed_origin_and_exactly_its_parameters() {
    for (client, redirect) in [
        (Client::Mobile, Redirect::AppLink),
        (Client::Mobile, Redirect::PrivateUse),
        (Client::Desktop, Redirect::Loopback),
        (Client::Host, Redirect::Loopback),
    ] {
        let request = AuthorisationRequest::new(client, redirect).expect("a request");
        let url = Url::parse(&request.url()).expect("an address");
        assert_eq!(url.origin().ascii_serialization(), ACCOUNT_ORIGIN);
        assert_eq!(url.host_str(), Some(RELYING_PARTY_ID));
        assert_eq!(url.path(), AUTHORIZE_PATH);
        let parameters = parameters(&url);
        let names: Vec<&str> = parameters.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "client_id",
                "code_challenge",
                "code_challenge_method",
                "nonce",
                "prompt",
                "redirect_uri",
                "response_type",
                "scope",
                "state"
            ],
            "{client:?} {redirect:?}"
        );
        assert!(parameters.values().all(|values| values.len() == 1));
        let one = |name: &str| parameters[name][0].as_str();
        assert_eq!(one("response_type"), "code");
        assert_eq!(one("client_id"), client.id());
        assert_eq!(one("redirect_uri"), redirect.uri());
        assert_eq!(one("scope"), REQUESTED_SCOPES.join(" "));
        assert_eq!(one("code_challenge_method"), "S256");
        assert_eq!(one("prompt"), "login");
        for secret in ["state", "nonce", "code_challenge"] {
            assert!(base64url_43(one(secret)), "{secret}");
        }
        assert!(!url.as_str().contains("client_secret"));
        assert!(!url.as_str().contains("resource"));
    }
    assert_eq!(
        Redirect::PrivateUse.uri(),
        "to.kala.reach:/oauth/callback",
        "the private-use form: a reverse domain, one slash, no authority"
    );
}

/// A request's state, verifier, nonce and attempt are fresh every time.
#[test]
fn two_requests_share_no_state_verifier_nonce_or_attempt() {
    let first = AuthorisationRequest::new(Client::Desktop, Redirect::Loopback).expect("a request");
    let second = AuthorisationRequest::new(Client::Desktop, Redirect::Loopback).expect("a request");
    let (a, b) = (
        parameters(&Url::parse(&first.url()).expect("an address")),
        parameters(&Url::parse(&second.url()).expect("an address")),
    );
    for secret in ["state", "nonce", "code_challenge"] {
        assert_ne!(a[secret], b[secret], "{secret}");
    }
    assert_ne!(first.attempt(), second.attempt());
}

#[test]
fn a_redirect_another_client_registered_is_refused() {
    assert!(AuthorisationRequest::new(Client::Mobile, Redirect::Loopback).is_err());
    assert!(AuthorisationRequest::new(Client::Desktop, Redirect::AppLink).is_err());
    assert!(AuthorisationRequest::new(Client::Desktop, Redirect::PrivateUse).is_err());
    assert!(AuthorisationRequest::new(Client::Host, Redirect::AppLink).is_err());
    assert!(AuthorisationRequest::new(Client::Host, Redirect::PrivateUse).is_err());
}

/// The three registered clients, each by the identifier the service registered, and no other
/// identifier names one.
#[test]
fn each_registered_client_is_named_by_its_own_identifier_alone() {
    let named = [
        (Client::Mobile, "kalareach-mobile"),
        (Client::Desktop, "kalareach-desktop"),
        (Client::Host, "kalareach-host"),
    ];
    for (client, id) in named {
        assert_eq!(client.id(), id);
        assert_eq!(Client::from_id(id), Some(client));
    }
    for other in [
        "",
        "kalareach",
        "kalareach-hosts",
        "KALAREACH-HOST",
        "kalareach-host ",
    ] {
        assert_eq!(Client::from_id(other), None, "{other:?}");
    }
    assert!(Client::Host.owns(Redirect::Loopback));
    assert!(!Client::Host.owns(Redirect::AppLink));
    assert!(!Client::Host.owns(Redirect::PrivateUse));
}

/* ---- The answer ---------------------------------------------------------------------------- */

/// A request, the pending attempt holding it, and the state and challenge it sent.
fn attempt(client: Client, redirect: Redirect) -> (PendingAuthorisation, String, String) {
    let request = AuthorisationRequest::new(client, redirect).expect("a request");
    let sent = parameters(&Url::parse(&request.url()).expect("an address"));
    let state = sent["state"][0].clone();
    let challenge = sent["code_challenge"][0].clone();
    (PendingAuthorisation::new(request), state, challenge)
}

/// The redirect with `pairs` as its query, each encoded once.
fn callback(base: &str, pairs: &[(&str, &str)]) -> String {
    let mut url = Url::parse(base).expect("an address");
    {
        let mut query = url.query_pairs_mut();
        for (name, value) in pairs {
            query.append_pair(name, value);
        }
    }
    url.into()
}

fn good(redirect: Redirect, state: &str) -> String {
    callback(
        redirect.uri(),
        &[("code", "a-code"), ("state", state), ("iss", ISSUER)],
    )
}

/// KR-REQ-17.19: an answer on the attempt's own redirect with its state and the issuer becomes a
/// grant whose verifier is the one the challenge was made from.
#[test]
fn a_matching_answer_becomes_a_grant_bound_to_the_request() {
    for (client, redirect) in [
        (Client::Mobile, Redirect::AppLink),
        (Client::Mobile, Redirect::PrivateUse),
        (Client::Desktop, Redirect::Loopback),
    ] {
        let (mut pending, state, challenge) = attempt(client, redirect);
        let attempt = pending.attempt().expect("waiting");
        let Answer::Granted(grant) = pending.answer(&good(redirect, &state), Carrier::Terminal)
        else {
            panic!("{redirect:?}: a matching answer is a grant");
        };
        assert_eq!(grant.code(), "a-code");
        assert_eq!(grant.redirect(), redirect);
        assert_eq!(grant.client(), client);
        assert_eq!(grant.attempt(), attempt);
        assert_eq!(code_challenge(grant.verifier()), challenge);
        assert!(!pending.is_waiting(), "the request is consumed");
    }
}

#[test]
fn a_wrong_state_is_dropped_by_a_continuing_carrier_which_then_takes_the_right_answer() {
    let (mut pending, state, _) = attempt(Client::Desktop, Redirect::Loopback);
    let forged = callback(
        Redirect::Loopback.uri(),
        &[
            ("code", "a-code"),
            ("state", "not-the-state"),
            ("iss", ISSUER),
        ],
    );
    assert!(matches!(
        pending.answer(&forged, Carrier::Continuing),
        Answer::Dropped(AnswerFault::WrongState)
    ));
    assert!(pending.is_waiting());
    assert!(matches!(
        pending.answer(&good(Redirect::Loopback, &state), Carrier::Continuing),
        Answer::Granted(_)
    ));
}

#[test]
fn a_wrong_state_ends_a_terminal_carriers_attempt() {
    let (mut pending, state, _) = attempt(Client::Mobile, Redirect::AppLink);
    let forged = callback(
        Redirect::AppLink.uri(),
        &[
            ("code", "a-code"),
            ("state", "not-the-state"),
            ("iss", ISSUER),
        ],
    );
    assert!(matches!(
        pending.answer(&forged, Carrier::Terminal),
        Answer::Failed(AnswerFault::WrongState)
    ));
    assert!(!pending.is_waiting(), "no other answer can arrive");
    assert!(matches!(
        pending.answer(&good(Redirect::AppLink, &state), Carrier::Terminal),
        Answer::Failed(AnswerFault::WrongState)
    ));
}

/// Section 17: issuer checks. A mix-up answer is refused and nothing is exchanged.
#[test]
fn another_issuer_or_none_fails_and_grants_nothing() {
    for carrier in [Carrier::Terminal, Carrier::Continuing] {
        for issuer in [Some("https://evil.example/auth"), None] {
            let (mut pending, state, _) = attempt(Client::Mobile, Redirect::AppLink);
            let mut pairs = vec![("code", "a-code"), ("state", state.as_str())];
            if let Some(issuer) = issuer {
                pairs.push(("iss", issuer));
            }
            assert!(
                matches!(
                    pending.answer(&callback(Redirect::AppLink.uri(), &pairs), carrier),
                    Answer::Failed(AnswerFault::OtherIssuer)
                ),
                "{carrier:?} {issuer:?}"
            );
            assert!(!pending.is_waiting());
        }
    }
}

/// Section 17: exact registered redirects. Anything else is another address.
#[test]
fn an_answer_on_another_address_is_refused() {
    let cases: [(Redirect, &[&str]); 3] = [
        (
            Redirect::AppLink,
            &[
                "https://reach.kala.to.evil.example/app/oauth/callback",
                "http://reach.kala.to/app/oauth/callback",
                "https://reach.kala.to/app/oauth/callback/x",
                "https://reach.kala.to:8443/app/oauth/callback",
                "https://someone@reach.kala.to/app/oauth/callback",
                "to.kala.reach:/oauth/callback",
            ],
        ),
        (
            Redirect::PrivateUse,
            &[
                "to.kala.reach://oauth/callback",
                "to.kala.reach:/oauth/callback/x",
                "to.kala.reachx:/oauth/callback",
                "https://reach.kala.to/app/oauth/callback",
            ],
        ),
        (
            Redirect::Loopback,
            &[
                "http://127.0.0.1:8766/oauth/callback",
                "http://localhost:8765/oauth/callback",
                "https://127.0.0.1:8765/oauth/callback",
                "http://127.0.0.1:8765/oauth/callback/x",
            ],
        ),
    ];
    for (redirect, others) in cases {
        let client = if redirect == Redirect::Loopback {
            Client::Desktop
        } else {
            Client::Mobile
        };
        for other in others {
            let (mut pending, state, _) = attempt(client, redirect);
            let answer = callback(
                other,
                &[("code", "a-code"), ("state", &state), ("iss", ISSUER)],
            );
            assert!(
                matches!(
                    pending.answer(&answer, Carrier::Continuing),
                    Answer::Dropped(AnswerFault::OtherAddress)
                ),
                "{redirect:?} accepted {other}"
            );
            assert!(matches!(
                pending.answer(&good(redirect, &state), Carrier::Continuing),
                Answer::Granted(_)
            ));
        }
        // A fragment is another address as well.
        let (mut pending, state, _) = attempt(client, redirect);
        let fragment = format!("{}#x", good(redirect, &state));
        assert!(matches!(
            pending.answer(&fragment, Carrier::Terminal),
            Answer::Failed(AnswerFault::OtherAddress)
        ));
    }
}

/// A code is used once: the same answer delivered again finds no attempt waiting.
#[test]
fn a_repeated_answer_is_refused_the_second_time() {
    for carrier in [Carrier::Terminal, Carrier::Continuing] {
        let (mut pending, state, _) = attempt(Client::Desktop, Redirect::Loopback);
        let answer = good(Redirect::Loopback, &state);
        assert!(matches!(
            pending.answer(&answer, carrier),
            Answer::Granted(_)
        ));
        let again = pending.answer(&answer, carrier);
        assert!(
            matches!(
                again,
                Answer::Failed(AnswerFault::WrongState) | Answer::Dropped(AnswerFault::WrongState)
            ),
            "{carrier:?}: {again:?}"
        );
    }
}

#[test]
fn a_duplicated_parameter_is_refused() {
    for name in ["state", "code", "iss", "error"] {
        for carrier in [Carrier::Terminal, Carrier::Continuing] {
            let (mut pending, state, _) = attempt(Client::Desktop, Redirect::Loopback);
            let mut pairs = vec![
                ("code", "a-code"),
                ("state", state.as_str()),
                ("iss", ISSUER),
            ];
            let value = match name {
                "state" => state.as_str(),
                "iss" => ISSUER,
                "error" => "access_denied",
                _ => "a-code",
            };
            pairs.push((name, value));
            if name == "error" {
                pairs.push(("error", "access_denied"));
            }
            let answer = pending.answer(&callback(Redirect::Loopback.uri(), &pairs), carrier);
            match carrier {
                Carrier::Terminal => {
                    assert!(
                        matches!(answer, Answer::Failed(AnswerFault::Repeated)),
                        "{name}"
                    );
                    assert!(!pending.is_waiting(), "{name}");
                }
                Carrier::Continuing => {
                    assert!(
                        matches!(answer, Answer::Dropped(AnswerFault::Repeated)),
                        "{name}"
                    );
                    assert!(pending.is_waiting(), "{name}");
                }
            }
        }
    }
}

#[test]
fn access_denied_is_a_refusal_and_another_error_a_failure() {
    let (mut pending, state, _) = attempt(Client::Mobile, Redirect::AppLink);
    let refused = callback(
        Redirect::AppLink.uri(),
        &[
            ("error", "access_denied"),
            ("state", &state),
            ("iss", ISSUER),
        ],
    );
    assert!(matches!(
        pending.answer(&refused, Carrier::Terminal),
        Answer::Refused
    ));
    let (mut pending, state, _) = attempt(Client::Mobile, Redirect::AppLink);
    let failed = callback(
        Redirect::AppLink.uri(),
        &[
            ("error", "invalid_scope"),
            ("state", &state),
            ("iss", ISSUER),
        ],
    );
    assert!(matches!(
        pending.answer(&failed, Carrier::Terminal),
        Answer::Failed(AnswerFault::ServiceFailure)
    ));
    let (mut pending, state, _) = attempt(Client::Mobile, Redirect::AppLink);
    let empty = callback(
        Redirect::AppLink.uri(),
        &[("state", &state), ("iss", ISSUER)],
    );
    assert!(matches!(
        pending.answer(&empty, Carrier::Terminal),
        Answer::Failed(AnswerFault::NoCode)
    ));
}

/* ---- The service ----------------------------------------------------------------------------- */

/// What a scripted exchange saw, and what it answers next.
#[derive(Debug, Default)]
struct Scripted {
    answers: Mutex<VecDeque<ServiceHttpAnswer>>,
    seen: Mutex<Vec<(String, String, Vec<u8>)>>,
}

impl Scripted {
    fn answering(answers: Vec<(u16, serde_json::Value)>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(
                answers
                    .into_iter()
                    .map(|(status, body)| ServiceHttpAnswer {
                        status,
                        body: serde_json::to_vec(&body).expect("json"),
                    })
                    .collect(),
            ),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn next(&self) -> ServiceHttpAnswer {
        self.answers
            .lock()
            .expect("the script")
            .pop_front()
            .expect("the script has an answer for every request")
    }

    fn seen(&self) -> Vec<(String, String, Vec<u8>)> {
        self.seen.lock().expect("the record").clone()
    }
}

impl AccountHttp for Scripted {
    fn post_form<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.seen.lock().expect("the record").push((
            "POST".to_owned(),
            url.to_owned(),
            body.to_vec(),
        ));
        let answer = self.next();
        Box::pin(async move { Ok(answer) })
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.seen
            .lock()
            .expect("the record")
            .push(("GET".to_owned(), url.to_owned(), Vec::new()));
        let answer = self.next();
        Box::pin(async move { Ok(answer) })
    }
}

/// The test clock: 2026-09-24 at noon, in seconds.
const NOW: u64 = 1_790_251_200;

fn now() -> u64 {
    NOW
}

/// An unsigned compact token with these claims; the signature is not what is checked.
fn id_token(claims: &serde_json::Value) -> String {
    let encode = |value: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(value).expect("json"))
    };
    format!(
        "{}.{}.signature",
        encode(&serde_json::json!({"alg": "RS256", "typ": "JWT"})),
        encode(claims)
    )
}

fn claims(client: Client, nonce: &str) -> serde_json::Value {
    serde_json::json!({
        "iss": ISSUER,
        "sub": "account-1",
        "aud": client.id(),
        "nonce": nonce,
        "iat": NOW - 5,
        "exp": NOW + 3600,
    })
}

fn token_answer(claims: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "access_token": "an-access-token",
        "token_type": "Bearer",
        "expires_in": 600,
        "refresh_token": "a-refresh-token",
        "scope": "openid profile email offline_access organisation.lease voice reasoning billing.read",
        "id_token": id_token(claims),
    })
}

/// A grant from a real answer to a real request, as the coordinator gets one.
fn granted(client: Client, redirect: Redirect) -> AuthorisationGrant {
    let (mut pending, state, _) = attempt(client, redirect);
    match pending.answer(&good(redirect, &state), Carrier::Terminal) {
        Answer::Granted(grant) => grant,
        other => panic!("a grant: {other:?}"),
    }
}

fn service(http: &Arc<Scripted>) -> ManagedAccountService {
    ManagedAccountService::new(Arc::clone(http) as Arc<dyn AccountHttp>).with_clock(now)
}

fn form_fields(body: &[u8]) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

/// KR-REQ-17.23: the exchange is the form the service redeems, with the attempt's redirect and
/// verifier, and a good answer is issued.
#[tokio::test]
async fn a_good_exchange_is_issued_and_sends_the_form_the_service_redeems() {
    for (client, redirect) in [
        (Client::Mobile, Redirect::PrivateUse),
        (Client::Desktop, Redirect::Loopback),
        (Client::Host, Redirect::Loopback),
    ] {
        let grant = granted(client, redirect);
        let http = Scripted::answering(vec![(200, token_answer(&claims(client, grant.nonce())))]);
        let Exchanged::Issued(issued) = service(&http).exchange(&grant).await.expect("an answer")
        else {
            panic!("a good answer is issued");
        };
        assert_eq!(issued.subject, "account-1");
        assert_eq!(
            issued.client, client,
            "the tokens name the request's client"
        );
        assert_eq!(issued.expires_in_seconds, 600);
        assert!(issued.scopes.iter().any(|scope| scope == USAGE_SCOPE));
        let seen = http.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "POST");
        assert_eq!(seen[0].1, format!("{ACCOUNT_ORIGIN}{TOKEN_PATH}"));
        let fields = form_fields(&seen[0].2);
        assert_eq!(fields["grant_type"], "authorization_code");
        assert_eq!(fields["code"], "a-code");
        assert_eq!(fields["redirect_uri"], redirect.uri());
        assert_eq!(fields["client_id"], client.id());
        assert_eq!(fields["code_verifier"], grant.verifier());
        assert_eq!(fields.len(), 5, "no secret and nothing else");
    }
}

/// Section 17: audience checks, and every other check on an exchange's answer. A failed answer
/// keeps nothing and hands back its refresh token to be revoked.
#[tokio::test]
async fn an_exchange_answer_failing_a_check_is_refused_and_hands_back_its_refresh_token() {
    let client = Client::Mobile;
    type Mutation = fn(&mut serde_json::Value, &mut serde_json::Value);
    let mutations: [(&str, Mutation, bool); 12] = [
        (
            "no refresh token",
            |answer, _| {
                answer
                    .as_object_mut()
                    .expect("an object")
                    .remove("refresh_token");
            },
            false,
        ),
        (
            "another token type",
            |answer, _| answer["token_type"] = serde_json::json!("mac"),
            true,
        ),
        (
            "no access token",
            |answer, _| {
                answer
                    .as_object_mut()
                    .expect("an object")
                    .remove("access_token");
            },
            true,
        ),
        (
            "no lifetime",
            |answer, _| answer["expires_in"] = serde_json::json!(0),
            true,
        ),
        (
            "no ID token",
            |answer, _| {
                answer
                    .as_object_mut()
                    .expect("an object")
                    .remove("id_token");
            },
            true,
        ),
        (
            "another issuer",
            |_, claims| claims["iss"] = serde_json::json!("https://evil.example/auth"),
            true,
        ),
        (
            "another audience",
            |_, claims| claims["aud"] = serde_json::json!("kalareach-desktop"),
            true,
        ),
        (
            "another nonce",
            |_, claims| claims["nonce"] = serde_json::json!("another"),
            true,
        ),
        (
            "no nonce",
            |_, claims| {
                claims.as_object_mut().expect("an object").remove("nonce");
            },
            true,
        ),
        (
            "another authorised party",
            |_, claims| claims["azp"] = serde_json::json!("kalareach-desktop"),
            true,
        ),
        (
            "expired",
            |_, claims| claims["exp"] = serde_json::json!(NOW - 3600),
            true,
        ),
        (
            "issued in the future",
            |_, claims| claims["iat"] = serde_json::json!(NOW + 3600),
            true,
        ),
    ];
    for (what, mutate, carries_refresh) in mutations {
        let grant = granted(client, Redirect::AppLink);
        let mut claims = claims(client, grant.nonce());
        let mut answer = token_answer(&claims);
        mutate(&mut answer, &mut claims);
        if answer.get("id_token").is_some() {
            answer["id_token"] = serde_json::json!(id_token(&claims));
        }
        let http = Scripted::answering(vec![(200, answer)]);
        let outcome = service(&http).exchange(&grant).await.expect("an answer");
        let Exchanged::Refused { leftover } = outcome else {
            panic!("{what}: refused");
        };
        assert_eq!(
            leftover.map(|token| token.expose().to_owned()),
            carries_refresh.then(|| "a-refresh-token".to_owned()),
            "{what}"
        );
    }
    // The control: an audience list naming the client, with the client as the authorised party,
    // is accepted.
    let grant = granted(client, Redirect::AppLink);
    let mut claims = claims(client, grant.nonce());
    claims["aud"] = serde_json::json!(["another-audience", client.id()]);
    claims["azp"] = serde_json::json!(client.id());
    let http = Scripted::answering(vec![(200, token_answer(&claims))]);
    assert!(matches!(
        service(&http).exchange(&grant).await.expect("an answer"),
        Exchanged::Issued(_)
    ));
}

/// A service answering with exactly this text.
fn answering_text(status: u16, text: &str) -> Arc<Scripted> {
    Arc::new(Scripted {
        answers: Mutex::new(VecDeque::from([ServiceHttpAnswer {
            status,
            body: text.as_bytes().to_vec(),
        }])),
        seen: Mutex::new(Vec::new()),
    })
}

/// KR-REQ-04.19 and section 17: a token answer that names its access token twice is refused, and
/// nothing of it is kept or handed back. Which token a reader kept would decide which one this
/// device presents, and a text that says two things has no member this client can trust, the
/// refresh token beside them included.
#[tokio::test]
async fn a_token_answer_that_names_its_access_token_twice_is_refused() {
    let client = Client::Mobile;
    let grant = granted(client, Redirect::AppLink);
    let answer = token_answer(&claims(client, grant.nonce())).to_string();
    let repeated = answer.replacen(
        r#""access_token":"an-access-token""#,
        r#""access_token":"an-access-token","access_token":"another-access-token""#,
        1,
    );
    assert_ne!(
        repeated, answer,
        "the answer names its token once to begin with"
    );

    let http = answering_text(200, &repeated);
    let outcome = service(&http).exchange(&grant).await.expect("an answer");
    assert!(
        matches!(outcome, Exchanged::Refused { leftover: None }),
        "{outcome:?}"
    );

    // The control: the same answer naming it once is issued.
    let http = answering_text(200, &answer);
    let Exchanged::Issued(issued) = service(&http).exchange(&grant).await.expect("an answer")
    else {
        panic!("the answer naming its token once is issued");
    };
    assert_eq!(issued.access_token.expose(), "an-access-token");
}

/// KR-REQ-04.19 and section 17: an ID token whose claims name the subject twice fails its checks,
/// like one naming another subject, and the answer's refresh token is handed back to be revoked.
/// Which account signed in would otherwise depend on which of the two a reader kept.
#[tokio::test]
async fn an_id_token_that_names_its_subject_twice_is_refused_and_hands_back_its_refresh_token() {
    let client = Client::Mobile;
    let grant = granted(client, Redirect::AppLink);
    let claims = claims(client, grant.nonce());
    let payload = claims.to_string();
    let repeated = payload.replacen(
        r#""sub":"account-1""#,
        r#""sub":"account-1","sub":"account-2""#,
        1,
    );
    assert_ne!(
        repeated, payload,
        "the claims name the subject once to begin with"
    );
    let token = |payload: &str| {
        let encode = |text: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
        format!(
            "{}.{}.signature",
            encode(r#"{"alg":"RS256","typ":"JWT"}"#),
            encode(payload)
        )
    };

    let mut answer = token_answer(&claims);
    answer["id_token"] = serde_json::json!(token(&repeated));
    let http = Scripted::answering(vec![(200, answer)]);
    let Exchanged::Refused { leftover } = service(&http).exchange(&grant).await.expect("an answer")
    else {
        panic!("an ID token naming its subject twice is refused");
    };
    assert_eq!(
        leftover.map(|token| token.expose().to_owned()),
        Some("a-refresh-token".to_owned())
    );

    // The control: the same token naming its subject once is issued to that subject.
    let mut answer = token_answer(&claims);
    answer["id_token"] = serde_json::json!(token(&payload));
    let http = Scripted::answering(vec![(200, answer)]);
    let Exchanged::Issued(issued) = service(&http).exchange(&grant).await.expect("an answer")
    else {
        panic!("an ID token naming its subject once is issued");
    };
    assert_eq!(issued.subject, "account-1");
}

#[tokio::test]
async fn a_refused_code_is_refused_and_a_failing_service_is_an_error() {
    let grant = granted(Client::Desktop, Redirect::Loopback);
    let http = Scripted::answering(vec![(400, serde_json::json!({"error": "invalid_grant"}))]);
    assert!(matches!(
        service(&http).exchange(&grant).await.expect("an answer"),
        Exchanged::Refused { leftover: None }
    ));
    let http = Scripted::answering(vec![(503, serde_json::json!({}))]);
    assert!(service(&http).exchange(&grant).await.is_err());
}

fn stored(client: Client) -> StoredGrant {
    StoredGrant::new(
        ISSUER,
        IssuedGrant {
            access_token: AccountToken::new("an-access-token").expect("a token"),
            expires_in_seconds: 600,
            refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
            scopes: vec!["openid".to_owned(), "voice".to_owned()],
            subject: "account-1".to_owned(),
            client,
        },
        "the-sign-in-nonce",
        NOW * 1000,
    )
    .expect("a grant")
}

fn refresh_answer(claims: Option<serde_json::Value>) -> serde_json::Value {
    let mut answer = serde_json::json!({
        "access_token": "a-new-access-token",
        "token_type": "Bearer",
        "expires_in": 600,
        "refresh_token": "a-new-refresh-token",
        "scope": "openid voice",
    });
    if let Some(claims) = claims {
        answer["id_token"] = serde_json::json!(id_token(&claims));
    }
    answer
}

/// Section 17: rotating refresh tokens. A refresh answer is checked on its own terms against what
/// is stored, and asks nothing but the token endpoint.
#[tokio::test]
async fn a_refresh_answer_is_checked_against_the_stored_grant() {
    let client = Client::Desktop;
    let base = || {
        let mut claims = claims(client, "the-sign-in-nonce");
        claims.as_object_mut().expect("an object").remove("nonce");
        claims
    };
    let good: [(&str, serde_json::Value); 3] = [
        ("an ID token without a nonce", refresh_answer(Some(base()))),
        (
            "an ID token with the stored nonce",
            refresh_answer(Some(claims(client, "the-sign-in-nonce"))),
        ),
        ("no ID token", refresh_answer(None)),
    ];
    for (what, answer) in good {
        let http = Scripted::answering(vec![(200, answer)]);
        let outcome = service(&http)
            .refresh(&stored(client))
            .await
            .expect("an answer");
        let Refreshed::Rotated(issued) = outcome else {
            panic!("{what}: rotated");
        };
        assert_eq!(issued.refresh_token.expose(), "a-new-refresh-token");
        assert_eq!(
            http.seen().len(),
            1,
            "{what}: no identity read on a refresh"
        );
    }
    let mut other_subject = base();
    other_subject["sub"] = serde_json::json!("account-2");
    let other_nonce = claims(client, "another-nonce");
    let mut wider = refresh_answer(None);
    wider["scope"] = serde_json::json!("openid voice billing.read");
    let mut no_refresh = refresh_answer(None);
    no_refresh
        .as_object_mut()
        .expect("an object")
        .remove("refresh_token");
    let refused: [(&str, serde_json::Value, bool); 4] = [
        ("another subject", refresh_answer(Some(other_subject)), true),
        ("another nonce", refresh_answer(Some(other_nonce)), true),
        ("wider scopes", wider, true),
        ("no refresh token", no_refresh, false),
    ];
    for (what, answer, carries_refresh) in refused {
        let http = Scripted::answering(vec![(200, answer)]);
        let outcome = service(&http)
            .refresh(&stored(client))
            .await
            .expect("an answer");
        let Refreshed::Refused { leftover } = outcome else {
            panic!("{what}: refused");
        };
        assert_eq!(leftover.is_some(), carries_refresh, "{what}");
    }
    let http = Scripted::answering(vec![(400, serde_json::json!({"error": "invalid_grant"}))]);
    assert!(matches!(
        service(&http)
            .refresh(&stored(client))
            .await
            .expect("an answer"),
        Refreshed::Ended
    ));
    let http = Scripted::answering(vec![(503, serde_json::json!({}))]);
    assert!(service(&http).refresh(&stored(client)).await.is_err());
    let seen = Scripted::answering(vec![(200, refresh_answer(None))]);
    let _ = service(&seen).refresh(&stored(client)).await;
    let fields = form_fields(&seen.seen()[0].2);
    assert_eq!(fields["grant_type"], "refresh_token");
    assert_eq!(fields["refresh_token"], "a-refresh-token");
    assert_eq!(fields["client_id"], client.id());
}

/* ---- The signed-in account ------------------------------------------------------------------- */

/// A service whose answers the test decides, and which records what it was asked.
#[derive(Debug, Default)]
struct Stub {
    refreshes: AtomicUsize,
    /// When set, a refresh waits for a permit before it answers.
    held: Option<tokio::sync::Semaphore>,
    refresh_answer: Mutex<Option<RefreshAnswer>>,
    identity: Mutex<Option<std::result::Result<AccountIdentity, ErrorCode>>>,
    /// When set, an identity read waits for a permit before it answers.
    identity_held: Option<tokio::sync::Semaphore>,
    identity_reads: AtomicUsize,
    /// When set, a usage read waits for a permit before it answers.
    usage_held: Option<tokio::sync::Semaphore>,
    usage_reads: AtomicUsize,
    /// When set, a usage read ends the way this class says, as a transport does that cannot tell
    /// whether the service answered.
    usage_fails: Mutex<Option<ErrorCode>>,
    revoke_works: std::sync::atomic::AtomicBool,
    /// When set, the first revocation the service takes is the last: it answers the ones after it
    /// as a service that cannot be reached.
    revoke_once: std::sync::atomic::AtomicBool,
    revoked: Mutex<Vec<String>>,
    /// Each revocation the service took with the client it was made as, in order.
    revoked_as: Mutex<Vec<(String, Client)>>,
    /// When set, the service ends a grant only for a revocation made as this client, and answers
    /// one made as another client as taken, ending nothing, as the real service does.
    ends_only_as: Mutex<Option<Client>>,
    /// When set, a revocation the service is able to take waits for a permit before it answers.
    revoke_held: Option<tokio::sync::Semaphore>,
    /// How many revocations the service has begun to take, answered or not.
    revokes_started: AtomicUsize,
}

/// What the stub's next refresh answers, given how many refreshes it has seen.
struct RefreshAnswer(Box<dyn Fn(usize) -> Result<Refreshed> + Send + Sync>);

impl std::fmt::Debug for RefreshAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RefreshAnswer")
    }
}

/// The billing summary as the service sends it: its response envelope around the summary, with
/// every figure a decimal string. Only the allowances are read.
fn billing_summary(allowances: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "data": {
            "principal": "account:acct_1",
            "currency": "usd",
            "entitlement": { "kind": "free" },
            "balance": "0",
            "allowances": allowances,
            "reservations": [],
            "grace": null,
            "notices": [],
            "catalogue": [],
            "awaitingConfirmation": false
        }
    })
}

/// KR-REQ-17.32: usage is read from the summary the service answers, inside its envelope, and
/// becomes figures with nothing about money.
#[tokio::test]
async fn usage_is_read_from_the_summary_inside_the_services_envelope() {
    let allowances = serde_json::json!([
        {
            "resource": "relay_bytes", "allowance": "10000000000", "used": "1234000000",
            "reserved": "0", "count": "0", "reservedCount": "0", "period": "2026-09",
            "exhausted": false
        },
        {
            "resource": "sync_bytes", "allowance": "100000000", "used": "12345678",
            "reserved": "0", "count": "3", "reservedCount": "0", "period": null,
            "exhausted": false
        }
    ]);
    let http = Scripted::answering(vec![(200, billing_summary(allowances.clone()))]);
    let access = AccountToken::new("an-access-token").expect("a token");
    let usage = service(&http)
        .usage(&access)
        .await
        .expect("the summary reads");
    assert_eq!(
        usage.lines,
        vec![
            UsageLine {
                resource: UsageResource::Relay,
                used_bytes: 1_234_000_000,
                allowance_bytes: 10_000_000_000,
                period: Some("2026-09".to_owned()),
            },
            UsageLine {
                resource: UsageResource::Sync,
                used_bytes: 12_345_678,
                allowance_bytes: 100_000_000,
                period: None,
            },
        ]
    );
    let seen = http.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "GET");
    assert_eq!(seen[0].1, format!("{ACCOUNT_ORIGIN}{USAGE_PATH}"));

    // The controls: the summary without its envelope, and a refusal in the envelope, are errors
    // rather than empty usage.
    for body in [
        serde_json::json!({ "allowances": allowances }),
        serde_json::json!({
            "ok": false,
            "error": { "code": "UNAUTHENTICATED", "message": "Sign in to read billing." }
        }),
    ] {
        let http = Scripted::answering(vec![(200, body.clone())]);
        assert!(service(&http).usage(&access).await.is_err(), "{body}");
    }
}

fn issued_for(subject: &str, refresh: &str, scopes: &[&str]) -> IssuedGrant {
    issued_as(Client::Desktop, subject, refresh, scopes)
}

/// Tokens issued with an access token of the text `access`, whatever the refresh token is.
fn issued_with_access(subject: &str, refresh: &str, access: &str, scopes: &[&str]) -> IssuedGrant {
    IssuedGrant {
        access_token: AccountToken::new(access).expect("a token"),
        expires_in_seconds: 600,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        subject: subject.to_owned(),
        client: Client::Desktop,
    }
}

/// Tokens issued to a request made as `client`.
fn issued_as(client: Client, subject: &str, refresh: &str, scopes: &[&str]) -> IssuedGrant {
    IssuedGrant {
        access_token: AccountToken::new(format!("{refresh}-access")).expect("a token"),
        expires_in_seconds: 600,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        subject: subject.to_owned(),
        client,
    }
}

impl Stub {
    fn new() -> Self {
        let stub = Self::default();
        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.refresh_answer.lock().expect("the answer") = Some(RefreshAnswer(Box::new(|count| {
            Ok(Refreshed::Rotated(issued_for(
                "account-1",
                &format!("rotated-{count}"),
                &["openid", "voice", LEASE_SCOPE],
            )))
        })));
        stub
    }

    fn holding() -> Self {
        Self {
            held: Some(tokio::sync::Semaphore::new(0)),
            ..Self::new()
        }
    }

    fn holding_usage() -> Self {
        Self {
            usage_held: Some(tokio::sync::Semaphore::new(0)),
            ..Self::new()
        }
    }

    fn holding_revocations() -> Self {
        Self {
            revoke_held: Some(tokio::sync::Semaphore::new(0)),
            ..Self::new()
        }
    }

    fn release_revocations(&self, permits: usize) {
        if let Some(held) = &self.revoke_held {
            held.add_permits(permits);
        }
    }

    fn holding_identity() -> Self {
        Self {
            identity_held: Some(tokio::sync::Semaphore::new(0)),
            ..Self::new()
        }
    }

    fn answer_refresh(&self, answer: impl Fn(usize) -> Result<Refreshed> + Send + Sync + 'static) {
        *self.refresh_answer.lock().expect("the answer") = Some(RefreshAnswer(Box::new(answer)));
    }

    fn release(&self) {
        if let Some(held) = &self.held {
            held.add_permits(1);
        }
    }

    fn revoked(&self) -> Vec<String> {
        self.revoked.lock().expect("the record").clone()
    }

    /// The tokens the service took, each with the client its revocation named.
    fn revoked_as(&self) -> Vec<(String, Client)> {
        self.revoked_as.lock().expect("the record").clone()
    }
}

impl AccountService for Stub {
    fn exchange<'a>(&'a self, _grant: &'a AuthorisationGrant) -> ServiceFuture<'a, Exchanged> {
        Box::pin(async { panic!("these tests commit what an exchange issued") })
    }

    fn refresh<'a>(&'a self, _stored: &'a StoredGrant) -> ServiceFuture<'a, Refreshed> {
        Box::pin(async move {
            let count = self.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(held) = &self.held {
                held.acquire().await.expect("a permit").forget();
            }
            let answer = self.refresh_answer.lock().expect("the answer");
            (answer.as_ref().expect("a refresh answer").0)(count)
        })
    }

    fn revoke<'a>(&'a self, refresh: &'a RefreshToken, client: Client) -> ServiceFuture<'a, ()> {
        Box::pin(async move {
            if !self.revoke_works.load(Ordering::SeqCst) {
                return Err(ClientError::Host(ProtocolError::new(
                    ErrorCode::UpstreamUnavailable,
                    "the service cannot be reached".to_owned(),
                )));
            }
            self.revokes_started.fetch_add(1, Ordering::SeqCst);
            if let Some(held) = &self.revoke_held {
                held.acquire().await.expect("a permit").forget();
            }
            let only = *self.ends_only_as.lock().expect("the plan");
            if only.is_some_and(|only| only != client) {
                return Ok(());
            }
            self.revoked
                .lock()
                .expect("the record")
                .push(refresh.expose().to_owned());
            self.revoked_as
                .lock()
                .expect("the record")
                .push((refresh.expose().to_owned(), client));
            if self.revoke_once.load(Ordering::SeqCst) {
                self.revoke_works.store(false, Ordering::SeqCst);
            }
            Ok(())
        })
    }

    fn identity<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountIdentity> {
        let answer = self.identity.lock().expect("the identity").clone();
        Box::pin(async move {
            self.identity_reads.fetch_add(1, Ordering::SeqCst);
            if let Some(held) = &self.identity_held {
                held.acquire().await.expect("a permit").forget();
            }
            match answer.expect("an identity answer") {
                Ok(identity) => Ok(identity),
                Err(code) => Err(ClientError::Host(ProtocolError::new(
                    code,
                    "the identity could not be read".to_owned(),
                ))),
            }
        })
    }

    fn usage<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountUsage> {
        Box::pin(async move {
            self.usage_reads.fetch_add(1, Ordering::SeqCst);
            if let Some(held) = &self.usage_held {
                held.acquire().await.expect("a permit").forget();
            }
            let failure = *self.usage_fails.lock().expect("the plan");
            match failure {
                Some(code) => Err(ClientError::Host(ProtocolError::new(
                    code,
                    "the usage could not be read".to_owned(),
                ))),
                None => Ok(AccountUsage::default()),
            }
        })
    }
}

/// The test clock for the account, in milliseconds: set per test.
static CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW * 1000);

fn clock_ms() -> u64 {
    CLOCK_MS.load(Ordering::SeqCst)
}

fn account(stub: &Arc<Stub>, store: &Arc<MemoryStore>) -> Arc<SignedInAccount> {
    account_as(Client::Desktop, stub, store)
}

/// An account whose own client, the one it signs in as by default, is `client`, and whose old
/// queue entries were made as that client too.
fn account_as(client: Client, stub: &Arc<Stub>, store: &Arc<MemoryStore>) -> Arc<SignedInAccount> {
    account_upgraded(client, client, stub, store)
}

/// An account that signs in as `default` by default and reads a queue entry that names no client
/// as `old`: the opener of a store that an earlier release kept, whose requests now go out as
/// another client than they did.
fn account_upgraded(
    default: Client,
    old: Client,
    stub: &Arc<Stub>,
    store: &Arc<MemoryStore>,
) -> Arc<SignedInAccount> {
    Arc::new(
        SignedInAccount::new(
            Arc::clone(stub) as Arc<dyn AccountService>,
            Arc::clone(store) as Arc<dyn SecretStore>,
            default,
        )
        .with_client_of_old_entries(old)
        .with_clock(clock_ms),
    )
}

/// The revocation queue's entries as the store holds them, read from the store itself.
fn queue_entries(store: &MemoryStore) -> Vec<serde_json::Value> {
    let Some(bytes) = store
        .get(&SecretName::new("account/revoke").expect("a name"))
        .expect("a read")
    else {
        return Vec::new();
    };
    let document: serde_json::Value = serde_json::from_slice(bytes.expose()).expect("json");
    document["entries"].as_array().expect("entries").clone()
}

/// The stored grant's refresh token, read from the store itself.
fn stored_refresh(store: &MemoryStore) -> Option<String> {
    let bytes = store
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")?;
    let document: serde_json::Value = serde_json::from_slice(bytes.expose()).expect("json");
    document["refreshToken"].as_str().map(str::to_owned)
}

/// Serialises the tests that move the shared clock.
static CLOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Past the stored token's life, so the next `token()` refreshes.
fn expire() {
    CLOCK_MS.store(NOW * 1000 + 600_000, Ordering::SeqCst);
}

fn rewind() {
    CLOCK_MS.store(NOW * 1000, Ordering::SeqCst);
}

/// A kept grant holds the client of the request that made it, whichever client its account signs
/// in as by default, and its first refresh names that client.
#[tokio::test]
async fn a_kept_grant_holds_the_client_of_its_request_and_refreshes_as_it() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (requested, by_default) in [
        (Client::Host, Client::Desktop),
        (Client::Desktop, Client::Host),
        (Client::Mobile, Client::Desktop),
    ] {
        let grant = granted(requested, requested.redirects()[0]);
        let http = Scripted::answering(vec![
            (200, token_answer(&claims(requested, grant.nonce()))),
            (200, refresh_answer(None)),
        ]);
        let managed = Arc::new(service(&http));
        let Exchanged::Issued(issued) = managed.exchange(&grant).await.expect("an answer") else {
            panic!("a good answer is issued");
        };
        let store = Arc::new(MemoryStore::new());
        let signed_in = SignedInAccount::new(
            managed,
            Arc::clone(&store) as Arc<dyn SecretStore>,
            by_default,
        )
        .with_clock(clock_ms);
        signed_in
            .commit(issued, grant.nonce(), || Some(()))
            .await
            .expect("a sign-in");
        let bytes = store
            .get(&SecretName::new("account/session").expect("a name"))
            .expect("a read")
            .expect("a grant");
        let document: serde_json::Value = serde_json::from_slice(bytes.expose()).expect("json");
        assert_eq!(document["clientId"], requested.id());

        expire();
        signed_in.token("voice").await.expect("a token");
        let seen = http.seen();
        assert_eq!(seen.len(), 2, "the exchange, then one refresh");
        let refresh = form_fields(&seen[1].2);
        assert_eq!(refresh["grant_type"], "refresh_token");
        assert_eq!(refresh["client_id"], requested.id());
        rewind();
    }
}

/// A revocation names the client it is given: the service object holds no client of its own.
#[tokio::test]
async fn a_revocation_names_the_client_it_is_given() {
    let token = RefreshToken::new("a-refresh-token").expect("a token");
    for given in [Client::Host, Client::Desktop, Client::Mobile] {
        let http = Scripted::answering(vec![(200, serde_json::json!({}))]);
        service(&http)
            .revoke(&token, given)
            .await
            .expect("a revocation");
        let seen = http.seen();
        assert_eq!(seen.len(), 1, "one request");
        let fields = form_fields(&seen[0].2);
        assert_eq!(fields["client_id"], given.id());
        assert_eq!(fields["token"], "a-refresh-token");
        assert_eq!(fields["token_type_hint"], "refresh_token");
    }
}

/// A sign-out revokes the grant as the client it is stored under. The service answers a revocation
/// made as another client and ends nothing, so each case runs against a service that ends the
/// grant only for the right client: the sign-out says the service was told, and the grant is ended.
#[tokio::test]
async fn a_sign_out_revokes_the_grant_as_the_client_it_is_stored_under() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (stored, by_default) in [
        (Client::Host, Client::Desktop),
        (Client::Desktop, Client::Host),
        (Client::Mobile, Client::Desktop),
        (Client::Desktop, Client::Desktop),
    ] {
        let stub = Arc::new(Stub::new());
        *stub.ends_only_as.lock().expect("the plan") = Some(stored);
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(by_default, &stub, &store);
        signed_in
            .commit(
                issued_as(stored, "account-1", "grant-a", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("a sign-in");
        let out = signed_in
            .sign_out(|| Ok::<(), ()>(()))
            .await
            .expect("a sign-out")
            .expect("nothing refuses it");
        assert!(out.was_signed_in && out.service_told, "{stored:?}");
        assert_eq!(stub.revoked(), ["grant-a"], "the grant was ended");
        assert_eq!(
            stub.revoked_as(),
            [("grant-a".to_owned(), stored)],
            "as the client it is stored under, not the account's own ({by_default:?})"
        );
    }
}

/// A revocation that waits in the queue holds its client, and is sent as that client at the next
/// start, whichever client the restarted account signs in as by default.
#[tokio::test]
async fn a_queued_revocation_holds_its_client_and_is_sent_as_it_after_a_restart() {
    let _clock = CLOCK.lock().await;
    rewind();
    for stored in [Client::Host, Client::Desktop, Client::Mobile] {
        let stub = Arc::new(Stub::new());
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(Client::Desktop, &stub, &store);
        signed_in
            .commit(
                issued_as(stored, "account-1", "grant-a", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("a sign-in");
        stub.revoke_works.store(false, Ordering::SeqCst);
        let out = signed_in
            .sign_out(|| Ok::<(), ()>(()))
            .await
            .expect("a sign-out")
            .expect("nothing refuses it");
        assert!(out.was_signed_in && !out.service_told);
        let entries = queue_entries(&store);
        assert_eq!(entries.len(), 1, "{stored:?}");
        assert_eq!(entries[0]["refreshToken"], "grant-a");
        assert_eq!(entries[0]["clientId"], stored.id());

        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.ends_only_as.lock().expect("the plan") = Some(stored);
        let restarted = account_as(Client::Host, &stub, &store);
        assert_eq!(restarted.recover().await.expect("a recovery"), 0);
        assert_eq!(stub.revoked_as(), [("grant-a".to_owned(), stored)]);
        assert!(queue_entries(&store).is_empty(), "the service took it");
    }
}

/// The revocation of a grant that a sign-in replaced is queued with the replaced grant's client,
/// not the new grant's and not the account's own.
#[tokio::test]
async fn the_entry_of_a_replaced_grant_holds_the_replaced_grants_client() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (old, new) in [
        (Client::Host, Client::Desktop),
        (Client::Desktop, Client::Host),
        (Client::Mobile, Client::Host),
    ] {
        let stub = Arc::new(Stub::new());
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(Client::Desktop, &stub, &store);
        signed_in
            .commit(
                issued_as(old, "account-1", "grant-a", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("A");
        stub.revoke_works.store(false, Ordering::SeqCst);
        signed_in
            .commit(
                issued_as(new, "account-1", "grant-b", &["openid"]),
                "b-nonce",
                || Some(()),
            )
            .await
            .expect("B");
        assert_eq!(stored_refresh(&store).as_deref(), Some("grant-b"));
        let entries = queue_entries(&store);
        assert_eq!(entries.len(), 1, "{old:?} then {new:?}");
        assert_eq!(entries[0]["refreshToken"], "grant-a");
        assert_eq!(entries[0]["clientId"], old.id());

        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.ends_only_as.lock().expect("the plan") = Some(old);
        assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
        assert_eq!(stub.revoked_as(), [("grant-a".to_owned(), old)]);
        assert_eq!(stored_refresh(&store).as_deref(), Some("grant-b"));
    }
}

/// A token that an exchange issued and nothing kept is ended as the client the exchange was made
/// as, in each of the ways it is ended: sent at once, queued, and held in memory.
#[tokio::test]
async fn an_unkept_token_is_ended_as_the_client_of_its_exchange() {
    let _clock = CLOCK.lock().await;
    rewind();
    for attempted in [Client::Host, Client::Mobile, Client::Desktop] {
        // Sent at once: the queue takes it and the service takes it in the send of the queue.
        let stub = Arc::new(Stub::new());
        *stub.ends_only_as.lock().expect("the plan") = Some(attempted);
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(Client::Desktop, &stub, &store);
        let (commit, unrevoked) = signed_in
            .end_withheld(RefreshToken::new("grant-x").expect("a token"), attempted)
            .await;
        assert_eq!(commit, Commit::Withheld);
        assert!(unrevoked.is_none(), "{unrevoked:?}");
        assert_eq!(stub.revoked_as(), [("grant-x".to_owned(), attempted)]);

        // Queued: the service cannot be reached, so the entry holds the client, and the next send
        // after a restart names it.
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(false, Ordering::SeqCst);
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(Client::Desktop, &stub, &store);
        let (_, unrevoked) = signed_in
            .end_withheld(RefreshToken::new("grant-x").expect("a token"), attempted)
            .await;
        assert!(unrevoked.is_none(), "the queue holds it: {unrevoked:?}");
        let entries = queue_entries(&store);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["clientId"], attempted.id());
        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.ends_only_as.lock().expect("the plan") = Some(attempted);
        let restarted = account_as(Client::Mobile, &stub, &store);
        assert_eq!(restarted.recover().await.expect("a recovery"), 0);
        assert_eq!(stub.revoked_as(), [("grant-x".to_owned(), attempted)]);

        // Held in memory: neither the queue nor the service took it; the next send ends it as the
        // client it was issued to.
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(false, Ordering::SeqCst);
        let store = Arc::new(FaultyStore::new());
        let signed_in = account_on(&stub, &store);
        store.queue_writes(&[true]);
        let (commit, unrevoked) = signed_in
            .end_withheld(RefreshToken::new("grant-x").expect("a token"), attempted)
            .await;
        assert_eq!(commit, Commit::WithheldOwing);
        assert!(
            matches!(unrevoked, Some(Unrevoked::Held(_))),
            "{unrevoked:?}"
        );
        assert!(stub.revoked_as().is_empty());
        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.ends_only_as.lock().expect("the plan") = Some(attempted);
        assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
        assert_eq!(stub.revoked_as(), [("grant-x".to_owned(), attempted)]);
    }
}

/// A keep whose caller's standing ended ends the tokens as the client they were issued to, which is
/// not the account's own client.
#[tokio::test]
async fn a_keep_that_is_withheld_ends_its_token_as_the_client_it_was_issued_to() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (issued_to, by_default) in [
        (Client::Host, Client::Desktop),
        (Client::Desktop, Client::Host),
    ] {
        let stub = Arc::new(Stub::new());
        *stub.ends_only_as.lock().expect("the plan") = Some(issued_to);
        let store = Arc::new(MemoryStore::new());
        let signed_in = account_as(by_default, &stub, &store);
        let outcome = signed_in
            .keep(
                issued_as(issued_to, "account-1", "grant-c", &["openid"]),
                "a-nonce",
                || None::<()>,
            )
            .await;
        assert!(matches!(outcome.answer, Ok(Commit::Withheld)));
        assert_eq!(stored_refresh(&store), None);
        assert_eq!(stub.revoked_as(), [("grant-c".to_owned(), issued_to)]);
    }
}

/* ---- Law 1 at every site of a revocation: a store that refuses its writes -------------------- */

/// A store that refuses every write of the revocation queue, for the cases below: nothing can
/// queue a token, so each of them ends in a send of the token alone.
fn refusing_the_queue() -> Arc<FaultyStore> {
    let store = Arc::new(FaultyStore::new());
    store.queue_writes(&[true; 16]);
    store
}

/// A service that ends a grant only for a revocation made as `client`, as the real service does.
fn ending_only_as(client: Client) -> Arc<Stub> {
    let stub = Arc::new(Stub::new());
    *stub.ends_only_as.lock().expect("the plan") = Some(client);
    stub
}

/// The send of a token alone, which a refused queue leaves, names the client of the exchange that
/// issued the token, not the account's own: the account signs in as the desktop's client, and the
/// service ends the grant only for the client it was issued to.
#[tokio::test]
async fn a_withheld_end_that_the_queue_refuses_is_sent_as_the_client_of_its_exchange() {
    let _clock = CLOCK.lock().await;
    rewind();
    for attempted in [Client::Host, Client::Mobile] {
        let stub = ending_only_as(attempted);
        let store = refusing_the_queue();
        let signed_in = account_on(&stub, &store);
        let (commit, unrevoked) = signed_in
            .end_withheld(RefreshToken::new("grant-x").expect("a token"), attempted)
            .await;
        assert_eq!(commit, Commit::Withheld, "{attempted:?}");
        assert!(
            matches!(unrevoked, Some(Unrevoked::Ended(_))),
            "ended at once, and the failure of the queue is reported: {unrevoked:?}"
        );
        assert_eq!(
            stub.revoked_as(),
            [("grant-x".to_owned(), attempted)],
            "the grant is ended only by a revocation made as its own client"
        );
        assert_eq!(queue_text(&store), None, "nothing was queued");
    }
}

/// A grant whose write the store could not settle has its token queued as the grant's client, and
/// the next start sends it as that client, whichever client the account signs in as.
#[tokio::test]
async fn an_unsettled_commit_queues_its_token_as_the_client_of_its_grant() {
    let _clock = CLOCK.lock().await;
    rewind();
    for issued_to in [Client::Host, Client::Mobile] {
        let stub = ending_only_as(issued_to);
        let store = Arc::new(FaultyStore::new());
        let signed_in = account_on(&stub, &store);
        // The read before the write works; the read-back fails, so the store cannot say.
        store.session_next(SessionWrite::Refused);
        store.session_reads(&[false, true]);
        let commit = signed_in
            .commit(
                issued_as(issued_to, "account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("the store could not say");
        assert_eq!(commit, Commit::Unsettled);
        assert!(
            stub.revoked().is_empty(),
            "nothing is ended behind the store's back"
        );
        let queued = queue_text(&store).expect("the token is queued");
        assert!(queued.contains(issued_to.id()), "{queued}");

        // The process stops; the next run settles from what the store holds.
        let restarted = account_on(&stub, &store);
        assert_eq!(restarted.recover().await.expect("a recovery"), 0);
        assert_eq!(stub.revoked_as(), [("grant-b".to_owned(), issued_to)]);
    }
}

/// A token that an unsettled commit could only keep in memory is sent, once the queue refuses it
/// again, as the client of the grant it came with.
#[tokio::test]
async fn an_unsettled_commit_holds_its_token_in_memory_as_the_client_of_its_grant() {
    let _clock = CLOCK.lock().await;
    rewind();
    for issued_to in [Client::Host, Client::Mobile] {
        let stub = ending_only_as(issued_to);
        let store = refusing_the_queue();
        let signed_in = account_on(&stub, &store);
        store.session_next(SessionWrite::Refused);
        store.session_reads(&[false, true]);
        let commit = signed_in
            .commit(
                issued_as(issued_to, "account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("the store could not say");
        assert_eq!(commit, Commit::Unsettled);
        assert_eq!(queue_text(&store), None, "only memory holds the token");
        assert!(stub.revoked().is_empty());

        // The queue refuses the token again, so the send is the token's alone.
        assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
        assert_eq!(stub.revoked_as(), [("grant-b".to_owned(), issued_to)]);
        assert_eq!(queue_text(&store), None);
    }
}

/// A keep whose commit fails ends the tokens it was given as the client they were issued to, and
/// sends them on their own when the queue refuses them.
#[tokio::test]
async fn a_keep_that_meets_a_commit_error_ends_its_token_as_the_client_it_was_issued_to() {
    let _clock = CLOCK.lock().await;
    rewind();
    for issued_to in [Client::Host, Client::Mobile] {
        let stub = ending_only_as(issued_to);
        let store = refusing_the_queue();
        let signed_in = account_on(&stub, &store);
        // The store refuses the grant's write and says it holds no grant: the commit fails.
        store.session_next(SessionWrite::Refused);
        let outcome = signed_in
            .keep(
                issued_as(issued_to, "account-1", "grant-c", &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await;
        assert!(outcome.answer.is_err(), "the grant was not kept");
        assert!(
            matches!(outcome.unrevoked, Some(Unrevoked::Ended(_))),
            "{:?}",
            outcome.unrevoked
        );
        assert_eq!(stored_refresh(&store.inner), None);
        assert_eq!(stub.revoked_as(), [("grant-c".to_owned(), issued_to)]);
    }
}

/// A token that only memory holds, because the queue refused it and the service could not be
/// reached, is sent on its own at the next send as the client it was issued to, and not as the
/// account's own, once the queue refuses it again.
#[tokio::test]
async fn a_token_held_in_memory_that_the_queue_refuses_again_is_sent_as_its_client() {
    let _clock = CLOCK.lock().await;
    rewind();
    for attempted in [Client::Host, Client::Mobile] {
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(false, Ordering::SeqCst);
        let store = refusing_the_queue();
        let signed_in = account_on(&stub, &store);
        let (commit, unrevoked) = signed_in
            .end_withheld(RefreshToken::new("grant-x").expect("a token"), attempted)
            .await;
        assert_eq!(commit, Commit::WithheldOwing);
        assert!(
            matches!(unrevoked, Some(Unrevoked::Held(_))),
            "{unrevoked:?}"
        );
        assert!(stub.revoked_as().is_empty());

        stub.revoke_works.store(true, Ordering::SeqCst);
        *stub.ends_only_as.lock().expect("the plan") = Some(attempted);
        assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
        assert_eq!(stub.revoked_as(), [("grant-x".to_owned(), attempted)]);
        assert_eq!(queue_text(&store), None, "the queue never took it");
    }
}

/// A keep whose caller's standing ended sends the end of its token on its own, when the queue
/// refuses it, as the client the token was issued to.
#[tokio::test]
async fn a_withheld_keep_that_the_queue_refuses_ends_its_token_as_the_client_it_was_issued_to() {
    let _clock = CLOCK.lock().await;
    rewind();
    for issued_to in [Client::Host, Client::Mobile] {
        let stub = ending_only_as(issued_to);
        let store = refusing_the_queue();
        let signed_in = account_on(&stub, &store);
        let outcome = signed_in
            .keep(
                issued_as(issued_to, "account-1", "grant-d", &["openid"]),
                "a-nonce",
                || None::<()>,
            )
            .await;
        assert!(matches!(outcome.answer, Ok(Commit::Withheld)));
        assert!(
            matches!(outcome.unrevoked, Some(Unrevoked::Ended(_))),
            "{:?}",
            outcome.unrevoked
        );
        assert_eq!(stub.revoked_as(), [("grant-d".to_owned(), issued_to)]);
        assert_eq!(queue_text(&store), None, "nothing was queued");
    }
}

/// The token a refused refresh answer carried is revoked as the client the grant is stored under.
#[tokio::test]
async fn the_token_of_a_refused_refresh_is_revoked_as_the_stored_client() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    *stub.ends_only_as.lock().expect("the plan") = Some(Client::Host);
    let store = Arc::new(MemoryStore::new());
    let signed_in = account_as(Client::Desktop, &stub, &store);
    signed_in
        .commit(
            issued_as(Client::Host, "account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    stub.answer_refresh(|_| {
        Ok(Refreshed::Refused {
            leftover: Some(RefreshToken::new("leftover").expect("a token")),
        })
    });
    assert!(signed_in.token("voice").await.is_err());
    assert_eq!(stored_refresh(&store), None);
    assert_eq!(stub.revoked_as(), [("leftover".to_owned(), Client::Host)]);
    rewind();
}

/// An entry written before the queue held a client is read as the client its embedder used then,
/// which the opener of the store says and which is not the client the account signs in as now, and
/// a recovery writes the whole queue back with the client in every entry, so none is left to be
/// read as another client when a later release changes the account's own.
#[tokio::test]
async fn an_entry_without_a_client_is_carried_forward_when_the_store_is_opened() {
    let _clock = CLOCK.lock().await;
    rewind();
    for carrier in [Client::Desktop, Client::Mobile, Client::Host] {
        // The account's default is never the carrier's earlier client here, so an old entry read
        // as the default of a request is written back as a client that is not the carrier's.
        let default = if carrier == Client::Host {
            Client::Desktop
        } else {
            Client::Host
        };
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(false, Ordering::SeqCst);
        let store = Arc::new(MemoryStore::new());
        let pending = serde_json::json!({"entries": [
            {"grantId": "old-1", "refreshToken": "grant-a", "queuedAtMs": NOW * 1000},
            {
                "grantId": "new-1", "refreshToken": "grant-b",
                "clientId": Client::Host.id(), "queuedAtMs": NOW * 1000
            },
            {"grantId": "old-2", "refreshToken": "grant-c", "queuedAtMs": NOW * 1000}
        ]});
        store
            .set(
                &SecretName::new("account/revoke").expect("a name"),
                &serde_json::to_vec(&pending).expect("json"),
            )
            .expect("a write");
        let opened = account_upgraded(default, carrier, &stub, &store);
        assert_eq!(opened.recover().await.expect("a recovery"), 3, "none sent");
        let entries = queue_entries(&store);
        let held: Vec<(&str, &str)> = entries
            .iter()
            .map(|entry| {
                (
                    entry["refreshToken"].as_str().expect("a token"),
                    entry["clientId"]
                        .as_str()
                        .expect("every entry holds its client"),
                )
            })
            .collect();
        assert_eq!(
            held,
            [
                ("grant-a", carrier.id()),
                ("grant-b", Client::Host.id()),
                ("grant-c", carrier.id()),
            ]
        );

        // Another release changes the account's own client: what was carried stays as it was.
        stub.revoke_works.store(true, Ordering::SeqCst);
        let later = account_as(Client::Mobile, &stub, &store);
        assert_eq!(later.recover().await.expect("a recovery"), 0);
        assert_eq!(
            stub.revoked_as(),
            [
                ("grant-a".to_owned(), carrier),
                ("grant-b".to_owned(), Client::Host),
                ("grant-c".to_owned(), carrier),
            ]
        );
    }
}

/// A direct upgrade: a store whose queue an earlier release kept, opened for the first time by an
/// account whose requests go out as the host's client. The service ends a grant only for a
/// revocation made as the client it was issued to, so an old entry sent as the host's client
/// would be taken and end nothing: it goes out as the client its embedder used before.
#[tokio::test]
async fn an_old_entry_goes_out_as_the_earlier_client_when_requests_go_out_as_the_hosts() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    *stub.ends_only_as.lock().expect("the plan") = Some(Client::Desktop);
    let store = Arc::new(MemoryStore::new());
    let pending = serde_json::json!({"entries": [
        {"grantId": "old-1", "refreshToken": "grant-a", "queuedAtMs": NOW * 1000},
        {"grantId": "old-2", "refreshToken": "grant-b", "queuedAtMs": NOW * 1000}
    ]});
    store
        .set(
            &SecretName::new("account/revoke").expect("a name"),
            &serde_json::to_vec(&pending).expect("json"),
        )
        .expect("a write");
    let opened = account_upgraded(Client::Host, Client::Desktop, &stub, &store);
    assert_eq!(opened.recover().await.expect("a recovery"), 0);
    // The stand-in takes a revocation made as another client and ends nothing: only a revocation
    // made as the earlier client is recorded as ending a grant.
    assert_eq!(
        stub.revoked_as(),
        [
            ("grant-a".to_owned(), Client::Desktop),
            ("grant-b".to_owned(), Client::Desktop),
        ]
    );
    assert!(queue_entries(&store).is_empty());
}

/// An account that was not told which client its old queue entries were made as refuses the read
/// of a queue that holds one, whole, and takes none from the default of a request: nothing is sent
/// and the queue is left as it was.
#[tokio::test]
async fn an_old_entry_is_refused_whole_by_an_account_not_told_its_earlier_client() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let pending = serde_json::json!({"entries": [
        {
            "grantId": "new-1", "refreshToken": "grant-a",
            "clientId": Client::Desktop.id(), "queuedAtMs": NOW * 1000
        },
        {"grantId": "old-1", "refreshToken": "grant-b", "queuedAtMs": NOW * 1000}
    ]});
    let bytes = serde_json::to_vec(&pending).expect("json");
    store
        .set(&SecretName::new("account/revoke").expect("a name"), &bytes)
        .expect("a write");
    let opened = Arc::new(
        SignedInAccount::new(
            Arc::clone(&stub) as Arc<dyn AccountService>,
            Arc::clone(&store) as Arc<dyn SecretStore>,
            Client::Host,
        )
        .with_clock(clock_ms),
    );
    let error = opened.recover().await.expect_err("refused whole");
    assert_eq!(error.code(), ErrorCode::StorageUnavailable);
    assert!(stub.revoked().is_empty(), "nothing was sent");
    let held = store
        .get(&SecretName::new("account/revoke").expect("a name"))
        .expect("a read")
        .expect("the queue stands");
    assert_eq!(held.expose(), bytes.as_slice(), "left as it was");
}

/// An entry that names a client this build does not know is refused as the stored sign-in that
/// names one is, whole: nothing is sent and the queue is left as it was.
#[tokio::test]
async fn an_entry_that_names_an_unknown_client_is_refused() {
    let _clock = CLOCK.lock().await;
    rewind();
    for unknown in [
        "kalareach-unknown",
        "Kalareach-Desktop",
        "kalareach-desktop ",
        "",
    ] {
        let stub = Arc::new(Stub::new());
        let store = Arc::new(MemoryStore::new());
        let pending = serde_json::json!({"entries": [
            {
                "grantId": "g-1", "refreshToken": "grant-a",
                "clientId": Client::Desktop.id(), "queuedAtMs": NOW * 1000
            },
            {
                "grantId": "g-2", "refreshToken": "grant-b",
                "clientId": unknown, "queuedAtMs": NOW * 1000
            }
        ]});
        let bytes = serde_json::to_vec(&pending).expect("json");
        store
            .set(&SecretName::new("account/revoke").expect("a name"), &bytes)
            .expect("a write");
        let opened = account_as(Client::Desktop, &stub, &store);
        let error = opened.recover().await.expect_err("refused whole");
        assert_eq!(error.code(), ErrorCode::StorageUnavailable, "{unknown:?}");
        assert!(stub.revoked().is_empty(), "nothing was sent: {unknown:?}");
        let held = store
            .get(&SecretName::new("account/revoke").expect("a name"))
            .expect("a read")
            .expect("the queue stands");
        assert_eq!(held.expose(), bytes.as_slice(), "left as it was");
    }
}

/// An expired token is refreshed once, and the rotation is kept before the token is handed out.
#[tokio::test]
async fn an_expired_token_is_refreshed_once_and_kept_before_it_is_handed_out() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    let token = signed_in.token("voice").await.expect("a token");
    assert_eq!(
        token.expose(),
        "first-access",
        "a live token is not refreshed"
    );
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 0);
    expire();
    let token = signed_in.token("voice").await.expect("a token");
    assert_eq!(token.expose(), "rotated-1-access");
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(stored_refresh(&store).as_deref(), Some("rotated-1"));
    rewind();
}

/// One lock: two callers at once cause one refresh.
#[tokio::test]
async fn two_callers_at_once_cause_one_refresh() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    let (a, b) = (Arc::clone(&signed_in), Arc::clone(&signed_in));
    let first = tokio::spawn(async move { a.token("voice").await });
    let second = tokio::spawn(async move { b.token("voice").await });
    until("the refresh begins at the service", || {
        stub.refreshes.load(Ordering::SeqCst) > 0
    })
    .await;
    stub.release();
    stub.release();
    let first = ends(first, "the first caller").await.expect("a token");
    let second = ends(second, "the second caller").await.expect("a token");
    assert_eq!(first, second);
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 1);
    rewind();
}

/// One lock: a sign-out that arrives during a refresh waits for it, then queues the rotated token,
/// and nothing can hand out a token afterwards.
#[tokio::test]
async fn a_sign_out_during_a_refresh_waits_and_revokes_the_rotated_token() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    let refreshing = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.token("voice").await })
    };
    until("the refresh begins at the service", || {
        stub.refreshes.load(Ordering::SeqCst) > 0
    })
    .await;
    let signing_out = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.sign_out(|| Ok::<(), ()>(())).await })
    };
    tokio::task::yield_now().await;
    assert!(
        !signing_out.is_finished(),
        "the sign-out waits for the refresh"
    );
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    let signed_out = ends(signing_out, "the sign-out")
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(signed_out.was_signed_in);
    assert!(signed_out.service_told);
    assert_eq!(
        stub.revoked(),
        ["rotated-1"],
        "the rotated token is the one revoked"
    );
    assert!(signed_in.token("voice").await.is_err());
    assert_eq!(stored_refresh(&store), None);
    rewind();
}

/// Lets the tasks of a case that can run reach the lock, one after another.
async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

/// How long a case of the leaving signal waits for a task to end before it fails.
const SIGNAL_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

/// Awaits a task that the signal under test must let end, with a bound: where the signal is wrong
/// the task never ends, and the case fails here, inside the bound, naming what it waited for.
async fn ends<T>(task: tokio::task::JoinHandle<T>, what: &str) -> T {
    match tokio::time::timeout(SIGNAL_BOUND, task).await {
        Ok(joined) => joined.expect("a task"),
        Err(_) => panic!("{what} does not end"),
    }
}

/// Polls a call once, where it stands, and says whether it waits. A call that waits for the lock
/// has then taken what it takes before the wait and has its place behind the lock's holder; a case
/// that drops it afterwards cuts a caller that is waiting, and not one that has not yet begun.
async fn waits_for_the_lock(call: &mut (impl std::future::Future + Unpin)) -> bool {
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(
            std::future::Future::poll(std::pin::Pin::new(&mut *call), context).is_pending(),
        )
    })
    .await
}

/// Lets the tasks of a case run until `reached` holds, with a bound: where the signal is wrong the
/// state never comes, and the case fails here, naming what it waited for.
async fn until(what: &str, reached: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if reached() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{what} does not happen");
}

/// An account signed in whose token has run out, and a caller whose refresh has begun at the stub
/// and waits there for `stub.release()`: the lock is held across that refresh.
async fn with_a_refresh_under_way(
    stub: &Arc<Stub>,
    store: &Arc<MemoryStore>,
) -> (
    Arc<SignedInAccount>,
    tokio::task::JoinHandle<Result<AccountToken>>,
) {
    let signed_in = account(stub, store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    let refreshing = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.token("voice").await })
    };
    until("the refresh begins at the service", || {
        stub.refreshes.load(Ordering::SeqCst) > 0
    })
    .await;
    (signed_in, refreshing)
}

/// A caller that asks for a token and is made to renew it, behind the lock's holder.
fn renewing(signed_in: &Arc<SignedInAccount>) -> tokio::task::JoinHandle<Result<()>> {
    let signed_in = Arc::clone(signed_in);
    tokio::spawn(async move { signed_in.token_of_account("voice", true).await.map(|_| ()) })
}

/// A sign-out that `stands` answers, behind the lock's holder.
fn signing_out_unless(
    signed_in: &Arc<SignedInAccount>,
    refusal: Option<&'static str>,
) -> tokio::task::JoinHandle<
    Result<std::result::Result<kr_client::services::account::SignOut, &'static str>>,
> {
    let signed_in = Arc::clone(signed_in);
    tokio::spawn(async move {
        signed_in
            .sign_out(|| match refusal {
                Some(refusal) => Err(refusal),
                None => Ok(()),
            })
            .await
    })
}

/// A caller that is waiting for the lock and would start a refresh when it has it is refused while
/// a sign-out waits behind it. The refresh that had begun is not cut: its token is stored, and the
/// sign-out ends that token.
#[tokio::test]
async fn a_caller_queued_for_a_refresh_is_refused_while_a_sign_out_waits() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let asking = renewing(&signed_in);
    settle().await;
    let signing_out = signing_out_unless(&signed_in, None);
    settle().await;
    assert!(!asking.is_finished(), "the caller waits for the lock");
    assert!(
        !signing_out.is_finished(),
        "the sign-out waits for the refresh"
    );
    stub.release();
    let token = ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh that began runs on");
    assert_eq!(token.expose(), "rotated-1-access");
    let Err(refused) = ends(asking, "the caller that would renew").await else {
        panic!("a refresh began under a sign-out");
    };
    assert_eq!(refused.code(), ErrorCode::ResourceUnavailable);
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        1,
        "no second refresh began"
    );
    let signed_out = ends(signing_out, "the sign-out")
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(signed_out.was_signed_in);
    assert_eq!(
        stub.revoked(),
        ["rotated-1"],
        "the token the refresh stored is the one that is ended"
    );
    rewind();
}

/// A control for the leaving signal: this case passes without it. A token that is still fresh is
/// handed out as before while a sign-out waits: only a refresh is held back.
#[tokio::test]
async fn a_fresh_token_is_handed_out_while_a_sign_out_waits() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let asking = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.token("voice").await })
    };
    settle().await;
    let signing_out = signing_out_unless(&signed_in, None);
    settle().await;
    assert!(!asking.is_finished(), "the caller waits for the lock");
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    let token = ends(asking, "the caller that needs no refresh")
        .await
        .expect("a token that needs no refresh is handed out");
    assert_eq!(token.expose(), "rotated-1-access");
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        1,
        "no second refresh began"
    );
    ends(signing_out, "the sign-out")
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    rewind();
}

/// A sign-out that is refused takes its signal back: the caller behind it is refused once, and the
/// next caller refreshes as before.
#[tokio::test]
async fn the_signal_of_a_sign_out_that_is_refused_is_cleared() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let asking = renewing(&signed_in);
    settle().await;
    let signing_out = signing_out_unless(&signed_in, Some("not now"));
    settle().await;
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    let Err(refused) = ends(asking, "the caller that would renew").await else {
        panic!("a refresh began under a sign-out");
    };
    assert_eq!(refused.code(), ErrorCode::ResourceUnavailable);
    let answer = ends(signing_out, "the sign-out")
        .await
        .expect("the store works");
    assert!(
        matches!(answer, Err("not now")),
        "the sign-out is refused and removes nothing"
    );
    assert!(stored_refresh(&store).is_some(), "the sign-in stays");
    // The sign-out is over: the next caller that must renew does, and its refresh runs.
    stub.release();
    ends(renewing(&signed_in), "the caller that renews after it")
        .await
        .expect("a refresh the sign-out no longer holds back");
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 2);
    assert_eq!(stored_refresh(&store).as_deref(), Some("rotated-2"));
    rewind();
}

/// Two sign-outs that overlap: the first to finish does not clear the signal of the second.
#[tokio::test]
async fn a_sign_out_that_finishes_leaves_the_signal_of_another_that_waits() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let first = signing_out_unless(&signed_in, Some("not now"));
    settle().await;
    let asking = renewing(&signed_in);
    settle().await;
    let second = signing_out_unless(&signed_in, Some("not now"));
    settle().await;
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    for refused in [first, second] {
        let answer = ends(refused, "a sign-out that is refused")
            .await
            .expect("the store works");
        assert!(matches!(answer, Err("not now")));
    }
    let Err(refused) = ends(asking, "the caller that would renew").await else {
        panic!("a refresh began while a sign-out waited");
    };
    assert_eq!(refused.code(), ErrorCode::ResourceUnavailable);
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        1,
        "the second sign-out's signal stood when the first one ended"
    );
    rewind();
}

/// A sign-out that is cut while it waits for the lock takes its signal back: the caller that
/// comes after it is not refused, and its refresh runs.
#[tokio::test]
async fn a_sign_out_that_is_cut_while_it_waits_takes_its_signal_back() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let mut signing_out = Box::pin(signed_in.sign_out(|| Ok::<(), ()>(())));
    assert!(
        waits_for_the_lock(&mut signing_out).await,
        "the sign-out waits for the lock behind the refresh"
    );
    // The caller gives up: the sign-out is dropped at its wait.
    drop(signing_out);
    let asking = renewing(&signed_in);
    settle().await;
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    // The cut sign-out is gone: the caller that must renew does, and its refresh runs.
    stub.release();
    ends(asking, "the caller that renews after it")
        .await
        .expect("a refresh that no sign-out holds back");
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 2);
    assert_eq!(stored_refresh(&store).as_deref(), Some("rotated-2"));
    rewind();
}

/// A caller that is cut while it waits for the lock to renew its token leaves the sign-out behind
/// it its turn: the sign-out ends the token that the refresh stored, and no second refresh began.
#[tokio::test]
async fn a_caller_that_is_cut_while_it_waits_to_renew_leaves_the_sign_out_its_turn() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let (signed_in, refreshing) = with_a_refresh_under_way(&stub, &store).await;
    let mut asking = signed_in.token_of_account("voice", true);
    assert!(
        waits_for_the_lock(&mut asking).await,
        "the caller that would renew waits for the lock behind the refresh"
    );
    let mut signing_out = Box::pin(signed_in.sign_out(|| Ok::<(), ()>(())));
    assert!(
        waits_for_the_lock(&mut signing_out).await,
        "the sign-out waits for the lock behind the caller"
    );
    // The caller gives up: its request is dropped at its wait.
    drop(asking);
    stub.release();
    ends(refreshing, "the refresh that began")
        .await
        .expect("the refresh finished first");
    let signed_out = tokio::time::timeout(SIGNAL_BOUND, signing_out)
        .await
        .unwrap_or_else(|_| panic!("the sign-out does not end"))
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(signed_out.was_signed_in);
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        1,
        "the caller that was cut began no refresh"
    );
    assert_eq!(stub.revoked(), ["rotated-1"]);
    assert_eq!(stored_refresh(&store), None);
    rewind();
}

/// A control for the leaving signal: this case passes without it, because the sign-out removes the
/// sign-in before the caller behind the recovery asks. A sign-out that begins while recovery is
/// sending an earlier revocation ends both grants, and the caller that comes after the recovery
/// finds no sign-in and starts no refresh. The host's own order is not shown here.
#[tokio::test]
async fn a_sign_out_during_recovery_ends_both_grants_and_leaves_nothing_to_refresh() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_revocations());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    stub.revoke_works.store(false, Ordering::SeqCst);
    signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid", "voice"]),
            "b-nonce",
            || Some(()),
        )
        .await
        .expect("B");
    stub.revoke_works.store(true, Ordering::SeqCst);
    let restarted = account(&stub, &store);
    let recovering = {
        let restarted = Arc::clone(&restarted);
        tokio::spawn(async move {
            restarted.recover().await.expect("a recovery");
            restarted.token_of_account("voice", true).await.map(|_| ())
        })
    };
    until("the recovery's first revocation begins", || {
        stub.revokes_started.load(Ordering::SeqCst) > 0
    })
    .await;
    let signing_out = signing_out_unless(&restarted, None);
    settle().await;
    stub.release_revocations(8);
    let Err(refused) = ends(recovering, "the caller behind the recovery").await else {
        panic!("a token was handed out after the sign-out");
    };
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured);
    let signed_out = ends(signing_out, "the sign-out")
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(signed_out.was_signed_in);
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        0,
        "no refresh began after the sign-out"
    );
    let revoked = stub.revoked();
    assert!(revoked.iter().any(|token| token == "grant-a"));
    assert!(revoked.iter().any(|token| token == "grant-b"));
    assert_eq!(stored_refresh(&store), None);
    rewind();
}

/// Two sends at once end a queued token once: the service holds the first revocation while the
/// second send is made, which waits for the first and then finds the queue empty. Each send ends,
/// within a bound, and the service took the token one time.
#[tokio::test]
async fn two_sends_at_once_end_a_queued_token_once() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_revocations());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    // The service cannot be reached for the sign-out, so the token is queued and stays there.
    stub.revoke_works.store(false, Ordering::SeqCst);
    signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert_eq!(queue_entries(&store).len(), 1, "the token is queued");
    stub.revoke_works.store(true, Ordering::SeqCst);

    let first = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.send_pending().await })
    };
    until("the first send's revocation begins at the service", || {
        stub.revokes_started.load(Ordering::SeqCst) > 0
    })
    .await;
    let second = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.send_pending().await })
    };
    settle().await;
    stub.release_revocations(8);
    assert_eq!(
        ends(first, "the first send").await.expect("a send"),
        0,
        "the service took the token"
    );
    assert_eq!(
        ends(second, "the second send").await.expect("a send"),
        0,
        "nothing is left to wait for"
    );
    assert_eq!(stub.revoked(), ["grant-a"], "the service took it once");
    assert_eq!(
        stub.revokes_started.load(Ordering::SeqCst),
        1,
        "the second send made no request"
    );
    assert!(queue_entries(&store).is_empty(), "the queue is empty");
    rewind();
}

/// One lock: a sign-in committed during a refresh of an older grant leaves the new grant, and the
/// older one's rotated token is revoked.
#[tokio::test]
async fn a_sign_in_during_a_refresh_of_an_older_grant_keeps_the_new_grant() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    let refreshing = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.token("voice").await })
    };
    while stub.refreshes.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let committing = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move {
            signed_in
                .commit(
                    issued_for("account-2", "second", &["openid", "voice"]),
                    "b-nonce",
                    || Some(()),
                )
                .await
        })
    };
    stub.release();
    refreshing.await.expect("a task").expect("a token");
    committing.await.expect("a task").expect("a sign-in");
    assert_eq!(stored_refresh(&store).as_deref(), Some("second"));
    assert_eq!(stub.revoked(), ["rotated-1"]);
    rewind();
}

/// Recovery: A's revocation pending and B signed in after it; at the next start B stays and A is
/// revoked.
#[tokio::test]
async fn recovery_keeps_a_later_sign_in_while_an_earlier_revocation_is_pending() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    stub.revoke_works.store(false, Ordering::SeqCst);
    let out = signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(out.was_signed_in && !out.service_told);
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || Some(()),
        )
        .await
        .expect("B");
    stub.revoke_works.store(true, Ordering::SeqCst);
    let restarted = account(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert_eq!(stored_refresh(&store).as_deref(), Some("grant-b"));
    assert_eq!(stub.revoked(), ["grant-a"]);
    assert!(matches!(
        restarted.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));
}

/// A grant is held from its sign-in until the service has acknowledged its revocation: the stored
/// sign-in names its generation, a sign-out the service has not been told of keeps naming it, and
/// a restart that tells the service lets it go.
#[tokio::test]
async fn the_generations_held_name_the_stored_sign_in_and_each_revocation_not_yet_acknowledged() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    assert!(
        signed_in
            .generations_held()
            .await
            .expect("a read")
            .is_empty(),
        "a device that never signed in holds no grant"
    );
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    let first = generation_of(&signed_in);
    assert_eq!(
        signed_in.generations_held().await.expect("a read"),
        std::slice::from_ref(&first)
    );

    stub.revoke_works.store(false, Ordering::SeqCst);
    let out = signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(out.was_signed_in && !out.service_told);
    assert_eq!(
        signed_in.generations_held().await.expect("a read"),
        std::slice::from_ref(&first),
        "the service has not acknowledged the ending, so the grant is still owed one"
    );

    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || Some(()),
        )
        .await
        .expect("B");
    let second = generation_of(&signed_in);
    let mut held = signed_in.generations_held().await.expect("a read");
    held.sort();
    let mut both = [first, second.clone()];
    both.sort();
    assert_eq!(held, both);

    stub.revoke_works.store(true, Ordering::SeqCst);
    let restarted = account(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert_eq!(
        restarted.generations_held().await.expect("a read"),
        [second]
    );
}

/// Recovery: a grant whose own revocation is pending was being signed out when the last run
/// stopped, so it is removed.
#[tokio::test]
async fn a_grant_whose_own_revocation_is_pending_is_removed_at_start() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    // The last run queued A's revocation and stopped before removing A.
    let session = store
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")
        .expect("A is stored");
    let grant_id =
        serde_json::from_slice::<serde_json::Value>(session.expose()).expect("json")["grantId"]
            .as_str()
            .expect("an identifier")
            .to_owned();
    let pending = serde_json::json!({"entries": [
        {"grantId": grant_id, "refreshToken": "grant-a", "queuedAtMs": NOW * 1000}
    ]});
    store
        .set(
            &SecretName::new("account/revoke").expect("a name"),
            &serde_json::to_vec(&pending).expect("json"),
        )
        .expect("a write");
    let restarted = account(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert_eq!(stored_refresh(&store), None);
    assert_eq!(stub.revoked(), ["grant-a"]);
    assert_eq!(
        restarted.status().expect("a status"),
        AccountStatus::SignedOut
    );
}

/// What a store does with the next write of the session item.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionWrite {
    /// Writes it.
    Works,
    /// Refuses it, as a full disk or a locked keychain does.
    Refused,
    /// Writes it and then reports a failure, as a flush that fails after the rename does.
    LandsThenFails,
}

/// A store whose writes of the session item and of the revocation queue can be made to fail.
struct FaultyStore {
    inner: MemoryStore,
    session: Mutex<SessionWrite>,
    /// For each next write of the revocation queue, whether it is refused; none left means writes work.
    queue_plan: Mutex<VecDeque<bool>>,
    /// For each next read of the session item, whether it fails; none left means reads work.
    session_reads: Mutex<VecDeque<bool>>,
    /// Whether the next write of the revocation queue lands and then reports a failure.
    queue_lands: std::sync::atomic::AtomicBool,
    /// Whether the next removal of the revocation queue lands and then reports a failure.
    queue_removal_lands: std::sync::atomic::AtomicBool,
    /// A standing that ends once the next write of the revocation queue has landed: what the
    /// caller's authority is while the store takes its time.
    ends_after_queue_write: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// A standing that ends once the next read of the session item has returned.
    ends_after_session_read: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// The reads of the revocation queue so far.
    queue_reads: std::sync::atomic::AtomicUsize,
    /// A standing that ends once the revocation queue has been read this many times in all.
    ends_after_queue_reads: Mutex<Option<(usize, Arc<std::sync::atomic::AtomicBool>)>>,
    /// The guards that the caller's standing handed out and that are still held.
    guards: Mutex<Option<Arc<std::sync::atomic::AtomicUsize>>>,
    /// Each write of the revocation queue or of the session item, in order, with the number of
    /// guards held at the moment the store was handed it.
    writes: Mutex<Vec<(&'static str, usize)>>,
}

impl FaultyStore {
    fn new() -> Self {
        Self {
            inner: MemoryStore::new(),
            session: Mutex::new(SessionWrite::Works),
            queue_plan: Mutex::new(VecDeque::new()),
            session_reads: Mutex::new(VecDeque::new()),
            queue_lands: std::sync::atomic::AtomicBool::new(false),
            queue_removal_lands: std::sync::atomic::AtomicBool::new(false),
            ends_after_queue_write: Mutex::new(None),
            ends_after_session_read: Mutex::new(None),
            queue_reads: std::sync::atomic::AtomicUsize::new(0),
            ends_after_queue_reads: Mutex::new(None),
            guards: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
        }
    }

    /// Ends `standing` once the revocation queue has been read `reads` times in all.
    fn standing_ends_after_the_queue_has_been_read(
        &self,
        reads: usize,
        standing: &Arc<std::sync::atomic::AtomicBool>,
    ) {
        *self.ends_after_queue_reads.lock().expect("the plan") =
            Some((reads, Arc::clone(standing)));
    }

    /// Counts, at each write, the guards of `standing` still held.
    fn count_the_guards_held_at_each_write(&self, held: &Arc<std::sync::atomic::AtomicUsize>) {
        *self.guards.lock().expect("the plan") = Some(Arc::clone(held));
    }

    /// Each write of the queue ("queue") or of the session item ("session"), in order, with the
    /// number of guards held when the store was handed it.
    fn writes_made(&self) -> Vec<(&'static str, usize)> {
        self.writes.lock().expect("the writes").clone()
    }

    fn note_a_write(&self, kind: &'static str) {
        let held = self
            .guards
            .lock()
            .expect("the plan")
            .as_ref()
            .map_or(0, |held| held.load(Ordering::SeqCst));
        self.writes.lock().expect("the writes").push((kind, held));
    }

    /// Ends `standing` once the next write of the revocation queue has landed.
    fn standing_ends_after_the_queue_write(&self, standing: &Arc<std::sync::atomic::AtomicBool>) {
        *self.ends_after_queue_write.lock().expect("the plan") = Some(Arc::clone(standing));
    }

    /// Ends `standing` once the next read of the session item has returned.
    fn standing_ends_after_the_session_read(&self, standing: &Arc<std::sync::atomic::AtomicBool>) {
        *self.ends_after_session_read.lock().expect("the plan") = Some(Arc::clone(standing));
    }

    /// Has the next write of the revocation queue install its contents and then report a failure.
    fn queue_write_lands_then_fails(&self) {
        self.queue_lands.store(true, Ordering::SeqCst);
    }

    /// Has the next removal of the revocation queue (how an emptied queue is written) happen and
    /// then report a failure.
    fn queue_removal_lands_then_fails(&self) {
        self.queue_removal_lands.store(true, Ordering::SeqCst);
    }

    fn session_reads(&self, failing: &[bool]) {
        *self.session_reads.lock().expect("the plan") = failing.iter().copied().collect();
    }

    fn session_next(&self, write: SessionWrite) {
        *self.session.lock().expect("the plan") = write;
    }

    /// Refuses a write of the revocation queue when the plan says the next one is refused.
    fn queue_write_allowed(&self, name: &SecretName) -> kr_crypto::Result<()> {
        if name.as_str().ends_with("account/revoke")
            && self
                .queue_plan
                .lock()
                .expect("the plan")
                .pop_front()
                .unwrap_or(false)
        {
            return Err(refused());
        }
        Ok(())
    }

    fn queue_writes(&self, refused: &[bool]) {
        *self.queue_plan.lock().expect("the plan") = refused.iter().copied().collect();
    }
}

fn refused() -> kr_crypto::CryptoError {
    kr_crypto::CryptoError::SecretStore {
        message: "the store refused the write".to_owned(),
    }
}

impl SecretStore for FaultyStore {
    fn set(&self, name: &SecretName, secret: &[u8]) -> kr_crypto::Result<()> {
        if name.as_str().ends_with("account/session") {
            self.note_a_write("session");
        }
        if name.as_str().ends_with("account/revoke") {
            self.note_a_write("queue");
        }
        if name.as_str().ends_with("account/session") {
            let write = std::mem::replace(
                &mut *self.session.lock().expect("the plan"),
                SessionWrite::Works,
            );
            match write {
                SessionWrite::Works => {}
                SessionWrite::Refused => return Err(refused()),
                SessionWrite::LandsThenFails => {
                    self.inner.set(name, secret)?;
                    return Err(refused());
                }
            }
        }
        self.queue_write_allowed(name)?;
        if name.as_str().ends_with("account/revoke")
            && self.queue_lands.swap(false, Ordering::SeqCst)
        {
            self.inner.set(name, secret)?;
            return Err(refused());
        }
        self.inner.set(name, secret)?;
        if name.as_str().ends_with("account/revoke")
            && let Some(standing) = self.ends_after_queue_write.lock().expect("the plan").take()
        {
            standing.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    fn get(&self, name: &SecretName) -> kr_crypto::Result<Option<kr_crypto::secret::SecretVec>> {
        if name.as_str().ends_with("account/session")
            && self
                .session_reads
                .lock()
                .expect("the plan")
                .pop_front()
                .unwrap_or(false)
        {
            return Err(refused());
        }
        let read = self.inner.get(name);
        if name.as_str().ends_with("account/revoke") {
            let reads = self.queue_reads.fetch_add(1, Ordering::SeqCst) + 1;
            let mut ends = self.ends_after_queue_reads.lock().expect("the plan");
            if ends.as_ref().is_some_and(|(after, _)| reads >= *after)
                && let Some((_, standing)) = ends.take()
            {
                standing.store(false, Ordering::SeqCst);
            }
        }
        if name.as_str().ends_with("account/session")
            && let Some(standing) = self
                .ends_after_session_read
                .lock()
                .expect("the plan")
                .take()
        {
            standing.store(false, Ordering::SeqCst);
        }
        read
    }

    fn delete(&self, name: &SecretName) -> kr_crypto::Result<()> {
        // An empty queue is written by removing it, which is a write of the queue all the same.
        if name.as_str().ends_with("account/revoke") {
            self.note_a_write("queue");
        }
        self.queue_write_allowed(name)?;
        if name.as_str().ends_with("account/revoke")
            && self.queue_removal_lands.swap(false, Ordering::SeqCst)
        {
            self.inner.delete(name)?;
            return Err(refused());
        }
        self.inner.delete(name)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

fn account_on(stub: &Arc<Stub>, store: &Arc<FaultyStore>) -> Arc<SignedInAccount> {
    Arc::new(
        SignedInAccount::new(
            Arc::clone(stub) as Arc<dyn AccountService>,
            Arc::clone(store) as Arc<dyn SecretStore>,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    )
}

/// The revocation queue as the store holds it, as text.
fn queue_text(store: &FaultyStore) -> Option<String> {
    store
        .inner
        .get(&SecretName::new("account/revoke").expect("a name"))
        .expect("a read")
        .map(|bytes| String::from_utf8_lossy(bytes.expose()).into_owned())
}

/// A commit asks whether the caller's standing still holds under the account's hold, immediately
/// before the grant is written: where it does not, nothing is written, queued or sent, and the
/// outcome says so. A keep ends the tokens the grant came with at the service; the grant that was
/// held stays. The control: where the standing holds, the same calls replace the grant.
#[tokio::test]
async fn a_commit_whose_standing_ended_writes_nothing_and_a_keep_ends_its_tokens() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");

    let withheld = signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || None::<()>,
        )
        .await
        .expect("a commit");
    assert_eq!(withheld, Commit::Withheld);
    assert_eq!(stored_refresh(&store).as_deref(), Some("grant-a"));
    assert!(stub.revoked().is_empty(), "nothing was sent");

    let withheld = signed_in
        .keep(
            issued_for("account-1", "grant-c", &["openid"]),
            "c-nonce",
            || None::<()>,
        )
        .await
        .answer
        .expect("a keep");
    assert_eq!(withheld, Commit::Withheld);
    assert_eq!(stored_refresh(&store).as_deref(), Some("grant-a"));
    assert_eq!(
        stub.revoked(),
        ["grant-c"],
        "the tokens the grant came with are ended"
    );

    let kept = signed_in
        .keep(
            issued_for("account-1", "grant-d", &["openid"]),
            "d-nonce",
            || Some(()),
        )
        .await
        .answer
        .expect("a keep");
    assert_eq!(kept, Commit::Kept);
    assert_eq!(stored_refresh(&store).as_deref(), Some("grant-d"));
    assert_eq!(stub.revoked(), ["grant-c", "grant-a"]);
}

/// The caller's standing is asked a second time, immediately before the grant is written and after
/// every read of the store and the queue's write for the grant it replaces: where it ended while
/// the store took its time, nothing of the new grant is written or sent, the queue is put back as it
/// was found, the grant that was held stays, and a keep ends the tokens the grant came with. The
/// control: where it holds, the same calls replace the grant.
#[tokio::test]
async fn a_keep_whose_standing_ends_while_the_store_works_writes_no_grant_and_puts_the_queue_back()
{
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    assert_eq!(queue_text(&store), None, "nothing is queued before");

    let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    store.standing_ends_after_the_queue_write(&standing);
    let withheld = signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || standing.load(Ordering::SeqCst).then_some(()),
        )
        .await
        .expect("a commit");
    assert!(
        !standing.load(Ordering::SeqCst),
        "the standing ended in the store's wait"
    );
    assert_eq!(withheld, Commit::Withheld);
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert_eq!(queue_text(&store), None, "the queue is as it was found");
    assert!(stub.revoked().is_empty(), "nothing was sent");

    standing.store(true, Ordering::SeqCst);
    store.standing_ends_after_the_queue_write(&standing);
    let withheld = signed_in
        .keep(
            issued_for("account-1", "grant-c", &["openid"]),
            "c-nonce",
            || standing.load(Ordering::SeqCst).then_some(()),
        )
        .await
        .answer
        .expect("a keep");
    assert_eq!(withheld, Commit::Withheld);
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert_eq!(
        stub.revoked(),
        ["grant-c"],
        "the tokens the grant came with are ended, and the grant that was held is not"
    );

    let kept = signed_in
        .keep(
            issued_for("account-1", "grant-d", &["openid"]),
            "d-nonce",
            || Some(()),
        )
        .await
        .answer
        .expect("a keep");
    assert_eq!(kept, Commit::Kept);
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-d"));
    assert_eq!(stub.revoked(), ["grant-c", "grant-a"]);
}

/// What a caller's standing hands out where it holds, counted while it is held.
struct StandingHeld(Arc<std::sync::atomic::AtomicUsize>);

impl StandingHeld {
    fn new(count: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for StandingHeld {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The caller's standing is asked immediately before the replaced grant's revocation is queued,
/// after the queue's reads that prepare it: where it ended while the queue was read, nothing is
/// queued and nothing is written, so the first write of the store is the proof, the grant that was
/// held stays, and a keep ends the tokens the grant came with.
#[tokio::test]
async fn a_keep_whose_standing_ends_while_the_queue_is_read_queues_nothing_and_writes_nothing() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");

    for keep in [false, true] {
        let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writes_before = store.writes_made().len();
        // The commit reads the queue to keep it whole for a put-back, and again to prepare the
        // revocation: the standing ends when the second read has returned.
        let reads = store.queue_reads.load(Ordering::SeqCst);
        store.standing_ends_after_the_queue_has_been_read(reads + 2, &standing);
        let outcome = if keep {
            signed_in
                .keep(
                    issued_for("account-1", "grant-c", &["openid"]),
                    "c-nonce",
                    || {
                        standing
                            .load(Ordering::SeqCst)
                            .then(|| StandingHeld::new(&held))
                    },
                )
                .await
                .answer
        } else {
            signed_in
                .commit(
                    issued_for("account-1", "grant-b", &["openid"]),
                    "b-nonce",
                    || {
                        standing
                            .load(Ordering::SeqCst)
                            .then(|| StandingHeld::new(&held))
                    },
                )
                .await
        }
        .expect("a commit");
        assert!(
            !standing.load(Ordering::SeqCst),
            "the standing ended while the queue was read"
        );
        assert_eq!(outcome, Commit::Withheld);
        if !keep {
            assert_eq!(
                store.writes_made().len(),
                writes_before,
                "the store was handed no write at all"
            );
        }
        assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
        assert_eq!(held.load(Ordering::SeqCst), 0, "no guard is left held");
    }
    assert_eq!(
        stub.revoked(),
        ["grant-c"],
        "a keep ends the tokens the grant came with, and the grant that was held is not ended"
    );
}

/// Where the standing holds, the guard the standing gave is held until each write has returned:
/// the store is handed the queue's write with one guard held, and the grant's write with one
/// guard held, the earlier ask's guard having been let go after the queue's write.
#[tokio::test]
async fn a_commit_holds_the_standing_it_was_given_until_each_write_has_returned() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");

    let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    store.count_the_guards_held_at_each_write(&held);
    let writes_before = store.writes_made().len();
    let kept = signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || Some(StandingHeld::new(&held)),
        )
        .await
        .expect("a commit");
    assert_eq!(kept, Commit::Kept);
    let writes = store.writes_made();
    assert_eq!(
        &writes[writes_before..writes_before + 2],
        [("queue", 1), ("session", 1)],
        "the queue's write and the grant's write are each handed to the store with the guard held"
    );
    assert_eq!(held.load(Ordering::SeqCst), 0, "no guard is left held");
}

/// Where the standing ended in the store's wait and the queue cannot be put back, the outcome is
/// the one a grant that cannot be written has: an error, no grant of the new sign-in, its tokens
/// ended, and the grant that was held with its own revocation queued, which the next recovery
/// removes.
#[tokio::test]
async fn a_keep_whose_standing_ends_while_the_store_works_and_whose_queue_cannot_be_put_back_fails()
{
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");

    let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    store.standing_ends_after_the_queue_write(&standing);
    // The queue takes the entry of the grant that is replaced and refuses to be put back.
    store.queue_writes(&[false, true]);
    signed_in
        .keep(
            issued_for("account-1", "grant-b", &["openid"]),
            "b-nonce",
            || standing.load(Ordering::SeqCst).then_some(()),
        )
        .await
        .answer
        .expect_err("the queue cannot be put back");
    assert!(
        !standing.load(Ordering::SeqCst),
        "the standing ended in the store's wait"
    );
    assert_eq!(
        stub.revoked(),
        ["grant-b"],
        "the new sign-in's tokens are ended"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert!(
        queue_text(&store).is_some_and(|queue| queue.contains("grant-a")),
        "the grant that is held has its own revocation queued"
    );

    assert_eq!(
        signed_in.recover().await.expect("a recovery"),
        0,
        "nothing is left waiting"
    );
    assert_eq!(
        stored_refresh(&store.inner),
        None,
        "the next recovery removes the grant that was held"
    );
    assert_eq!(stub.revoked(), ["grant-b", "grant-a"]);
}

/// A sign-out asks whether the caller's standing holds after it has read the grant and the queue
/// and immediately before it changes either: where it ended in the store's wait, the grant is still
/// held and nothing is queued or sent. The control: where it holds, the grant goes and its
/// revocation is sent.
#[tokio::test]
async fn a_sign_out_whose_standing_ends_while_the_store_is_read_removes_and_queues_nothing() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");

    let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    store.standing_ends_after_the_session_read(&standing);
    let refused = signed_in
        .sign_out(|| {
            if standing.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err("the standing ended")
            }
        })
        .await
        .expect("the store works");
    assert!(
        matches!(refused, Err("the standing ended")),
        "the sign-out is refused"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert_eq!(queue_text(&store), None, "no revocation was queued");
    assert!(stub.revoked().is_empty(), "nothing was sent");

    let signed_out = signed_in
        .sign_out(|| Ok::<(), &str>(()))
        .await
        .expect("the store works")
        .expect("the standing holds");
    assert!(signed_out.was_signed_in);
    assert_eq!(stored_refresh(&store.inner), None);
    assert_eq!(stub.revoked(), ["grant-a"]);
}

/// A commit that cannot write the new grant leaves the old one whole, and owes it no revocation: the
/// queue is not left holding the revocation of a grant this device goes on holding, so sending the
/// queue (as ending an unkept token does) never ends it at the service.
#[tokio::test]
async fn a_commit_that_cannot_write_the_new_grant_leaves_the_old_one_whole() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    assert_eq!(
        queue_text(&store),
        None,
        "nothing is queued before the commit"
    );
    store.session_next(SessionWrite::Refused);
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect_err("the new grant cannot be written");
    assert_eq!(
        queue_text(&store),
        None,
        "the queue is as the failed commit found it: it holds nothing of A"
    );

    // Ending a token that was never kept sends the queue too. The queue holds nothing of A.
    let (commit, unrevoked) = signed_in
        .end_withheld(
            RefreshToken::new("grant-b").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert_eq!(commit, Commit::Withheld, "nothing is left waiting");
    assert!(unrevoked.is_none(), "the token is sent: {unrevoked:?}");
    assert_eq!(stub.revoked(), ["grant-b"], "A's token was not sent");
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));
}

/// The queue is put back as it was, whole, when the new grant cannot be written: a queue that is
/// full drops its oldest entry to take the new one, and the failed commit gives that entry back.
#[tokio::test]
async fn a_failed_commit_gives_a_full_queue_back_as_it_was() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    stub.revoke_works.store(false, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // Every replacement queues a revocation the service does not take: the queue fills to its limit.
    for number in 0..20 {
        signed_in
            .commit(
                issued_for("account-1", &format!("grant-{number}"), &["openid"]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("a sign-in");
    }
    let before = queue_text(&store).expect("a queue");
    assert_eq!(
        before.matches("grantId").count(),
        16,
        "the queue is full: {before}"
    );
    store.session_next(SessionWrite::Refused);
    signed_in
        .commit(
            issued_for("account-1", "grant-new", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect_err("the new grant cannot be written");
    assert_eq!(
        queue_text(&store).as_deref(),
        Some(before.as_str()),
        "the queue is as the failed commit found it"
    );
}

/// When the write of the new grant and the putting back of the queue both fail, the old grant and
/// its own queued revocation are both there. Sending the queue does not send that entry, so the
/// grant this device holds is not ended behind its back; the next recovery removes the grant, as it
/// does for a sign-out that stopped, and sends its token then.
#[tokio::test]
async fn a_grant_whose_queue_could_not_be_put_back_is_not_ended_while_it_is_held() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(SessionWrite::Refused);
    // The entry for A is written, the new grant is refused, and putting the queue back is refused.
    store.queue_writes(&[false, true]);
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect_err("the new grant cannot be written");
    let (_, unrevoked) = signed_in
        .end_withheld(
            RefreshToken::new("grant-b").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert!(unrevoked.is_none(), "the token is sent: {unrevoked:?}");
    assert_eq!(stub.revoked(), ["grant-b"], "A is held, so A is not sent");
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));

    // The next run settles it: the grant with its own revocation queued is removed and sent.
    let restarted = account_on(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert_eq!(stub.revoked(), ["grant-b", "grant-a"]);
    assert_eq!(
        restarted.status().expect("a status"),
        AccountStatus::SignedOut
    );
}

/// A queue write that fails at its last step, after its contents are in place, does not leave the
/// replaced grant's entry behind when the grant write never starts: the queue is put back, so a full
/// queue gets its oldest entry back and the old grant is not signed out at the next start.
#[tokio::test]
async fn a_queue_write_that_lands_and_then_fails_is_given_back_whole() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    assert_eq!(queue_text(&store), None);
    // The write of A's entry installs its contents and then reports a failure; putting the queue back
    // works. (The test store applies a refused queue write after the fact when it is told to.)
    store.queue_write_lands_then_fails();
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect_err("the queue cannot be written");
    assert_eq!(
        queue_text(&store),
        None,
        "the queue is as the failed commit found it"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    let restarted = account_on(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert!(
        matches!(
            restarted.status().expect("a status"),
            AccountStatus::SignedIn { .. }
        ),
        "A is still signed in at the next start"
    );
    assert!(stub.revoked().is_empty(), "nothing was sent");
}

/// When the new grant's write fails and the store then cannot be read to say which grant it holds,
/// the commit says so rather than failing: neither grant can be said to be held. Both grants'
/// revocations are queued, each under its own grant, so no token is lost whichever the store holds,
/// and a send ends the one that is not held and leaves the one that is: it is ended when the next
/// settlement removes it.
#[tokio::test]
async fn a_commit_whose_result_cannot_be_read_queues_both_grants_and_ends_neither_while_held() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    // The write of B lands and reports a failure, and the next read of the session item fails (the
    // commit's first read, before the write, is the one that works).
    store.session_next(SessionWrite::LandsThenFails);
    store.session_reads(&[false, true]);
    assert_eq!(
        signed_in
            .commit(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .expect("the commit says it cannot tell, and does not fail"),
        Commit::Unsettled
    );
    let queued = queue_text(&store).expect("the queue holds the entries");
    assert!(
        queued.contains("grant-a") && queued.contains("grant-b"),
        "{queued}"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-b"));

    // B is what the store holds, so a send ends A and leaves B.
    signed_in.send_pending().await.expect("a send");
    assert_eq!(stub.revoked(), ["grant-a"]);
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));

    // The next settlement removes the grant whose own revocation is queued, and sends it.
    let restarted = account_on(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    assert_eq!(stub.revoked(), ["grant-a", "grant-b"]);
    assert_eq!(
        restarted.status().expect("a status"),
        AccountStatus::SignedOut
    );
}

/// What a sign-in the store cannot say it kept comes to, whichever grant the store holds: the
/// device is signed out, and the service was told to end the token it had, the token the sign-in
/// brought and nothing twice. The caller does what the host's sign-in does with the tokens it was
/// issued: it hands them to [`SignedInAccount::keep`] and does nothing else with them.
async fn an_unsettled_sign_in_ends_every_token(write: SessionWrite) {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(write);
    store.session_reads(&[false, true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say, which is not a failure"),
        Commit::Unsettled
    );
    let mut revoked = stub.revoked();
    revoked.sort();
    assert_eq!(
        revoked,
        ["grant-a", "grant-b"],
        "each token was sent once, and the token the store may hold was sent only once it was settled"
    );
    assert_eq!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedOut,
        "no grant is reported as signed in that the service has ended"
    );
    assert_eq!(stored_refresh(&store.inner), None);
    assert_eq!(queue_text(&store), None, "nothing is left waiting");
}

#[tokio::test]
async fn a_sign_in_the_store_cannot_say_it_kept_ends_every_token_when_the_new_grant_landed() {
    an_unsettled_sign_in_ends_every_token(SessionWrite::LandsThenFails).await;
}

#[tokio::test]
async fn a_sign_in_the_store_cannot_say_it_kept_ends_every_token_when_the_new_grant_did_not_land() {
    an_unsettled_sign_in_ends_every_token(SessionWrite::Refused).await;
}

/// What a sign-in comes to when the store cannot say which grant it holds and the queue cannot take
/// the new grant's revocation either: the token is held in memory and ended only if the store does
/// not hold its grant. A store that holds it keeps the sign-in, and the token the service was told
/// to end is the replaced grant's alone; a store that does not hold it ends it, once.
async fn an_unsettled_sign_in_the_queue_cannot_take(
    write: SessionWrite,
) -> (Arc<Stub>, Arc<FaultyStore>, Arc<SignedInAccount>, Commit) {
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(write);
    store.session_reads(&[false, true]);
    // The entry for A is written; the entry for B is refused.
    store.queue_writes(&[false, true]);
    let kept = signed_in
        .keep(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .answer
        .expect("the store could not say, which is not a failure");
    (stub, store, signed_in, kept)
}

#[tokio::test]
async fn a_token_the_store_holds_is_not_ended_when_the_queue_could_not_take_it() {
    let _clock = CLOCK.lock().await;
    rewind();
    let (stub, store, signed_in, kept) =
        an_unsettled_sign_in_the_queue_cannot_take(SessionWrite::LandsThenFails).await;
    assert_eq!(
        kept,
        Commit::Kept,
        "the settlement found the store holding the new grant, which is the sign-in"
    );
    assert_eq!(
        stub.revoked(),
        ["grant-a"],
        "only the replaced grant was ended"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-b"));
    assert!(
        matches!(
            signed_in.status().expect("a status"),
            AccountStatus::SignedIn { .. }
        ),
        "the grant the store holds is the sign-in"
    );
    // Nothing is left to send, and nothing is sent again.
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-a"]);
}

#[tokio::test]
async fn a_token_the_store_does_not_hold_is_ended_once_when_the_queue_could_not_take_it() {
    let _clock = CLOCK.lock().await;
    rewind();
    let (stub, store, signed_in, kept) =
        an_unsettled_sign_in_the_queue_cannot_take(SessionWrite::Refused).await;
    assert_eq!(kept, Commit::Unsettled);
    let mut revoked = stub.revoked();
    revoked.sort();
    assert_eq!(revoked, ["grant-a", "grant-b"], "each token was ended");
    assert_eq!(stored_refresh(&store.inner), None);
    assert_eq!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedOut
    );
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked().len(), 2, "nothing is sent twice");
}

/// A token that is only in memory moves into the durable queue at the first send that can read the
/// store and write the queue, so a process that stops afterwards loses nothing: here the store
/// cannot be read when the sign-in is settled, the service cannot be reached when it is later
/// sent, and a second run on the same store ends both tokens.
#[tokio::test]
async fn a_token_kept_in_memory_is_queued_by_the_first_send_that_can_and_survives_a_restart() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(SessionWrite::Refused);
    // The commit's read before the write works; its read-back fails, and so does the read of the
    // settlement that follows: the store cannot be read.
    store.session_reads(&[false, true, true]);
    store.queue_writes(&[false, true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    assert!(
        stub.revoked().is_empty(),
        "nothing was ended while the store could not say"
    );
    let queued = queue_text(&store).expect("A's entry is queued");
    assert!(!queued.contains("grant-b"), "B is only in memory: {queued}");

    // The store can be read now, and the service cannot be reached: B moves into the queue.
    stub.revoke_works.store(false, Ordering::SeqCst);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 2);
    let queued = queue_text(&store).expect("the queue");
    assert!(
        queued.contains("grant-a") && queued.contains("grant-b"),
        "B is durable now: {queued}"
    );

    // The process stops. The next run settles from what the store holds.
    stub.revoke_works.store(true, Ordering::SeqCst);
    let restarted = account_on(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    let mut revoked = stub.revoked();
    revoked.sort();
    assert_eq!(revoked, ["grant-a", "grant-b"]);
    assert_eq!(queue_text(&store), None);
    assert_eq!(
        restarted.status().expect("a status"),
        AccountStatus::SignedOut
    );
}

/// A queue write that installs its entry and then reports a failure leaves the token both in the
/// queue and in memory; one send ends it once.
#[tokio::test]
async fn a_token_in_the_queue_and_in_memory_is_ended_once() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // A first sign-in: nothing is replaced, so the first queue write is the new grant's.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true]);
    store.queue_write_lands_then_fails();
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    assert_eq!(stub.revoked(), ["grant-b"], "ended once");
    assert_eq!(queue_text(&store), None);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-b"], "and not again");
}

/// A later sign-in that is kept sends what is waiting in memory, so a token that no send has been
/// able to queue yet is not left until the next start.
#[tokio::test]
async fn a_sign_in_that_is_kept_later_ends_a_token_that_was_only_in_memory() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // A first sign-in: the store cannot say, cannot be read when it is settled, and the queue
    // refuses the token, so only memory holds it.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true, true]);
    store.queue_writes(&[true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    assert!(stub.revoked().is_empty());

    // The next sign-in replaces nothing, and is kept.
    signed_in
        .commit(
            issued_for("account-1", "grant-c", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    assert_eq!(stub.revoked(), ["grant-b"]);
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-c"));
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));
}

/// A token that waits to be ended is queued once however often it is queued, so a service that
/// takes it later is sent it once.
#[tokio::test]
async fn a_token_waiting_to_be_ended_is_queued_once() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    stub.revoke_works.store(false, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    for _ in 0..2 {
        let (commit, unrevoked) = signed_in
            .end_withheld(
                RefreshToken::new("grant-x").expect("a token"),
                Client::Desktop,
            )
            .await;
        assert_eq!(commit, Commit::Withheld, "the queue holds the token");
        assert!(unrevoked.is_none(), "the token is queued: {unrevoked:?}");
    }
    let queued = queue_text(&store).expect("a queue");
    assert_eq!(queued.matches("grantId").count(), 1, "{queued}");
    stub.revoke_works.store(true, Ordering::SeqCst);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-x"], "the service is sent it once");
}

/// A token that only memory holds, which the service has not acknowledged, is counted as waiting:
/// a sign-out does not say the service was told when it was not.
#[tokio::test]
async fn a_token_only_memory_holds_is_counted_as_waiting() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // A first sign-in: the store cannot say, and the queue refuses the token in the commit, in the
    // settlement and in each send that follows, so only memory holds it; the service cannot be
    // reached when it is sent.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true]);
    store.queue_writes(&[true, true, true, true]);
    stub.revoke_works.store(false, Ordering::SeqCst);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    assert_eq!(
        queue_text(&store),
        None,
        "the queue holds nothing of the token"
    );
    let signed_out = signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(
        !signed_out.service_told,
        "a sign-out does not say the service was told when a token is still waiting"
    );
    assert_eq!(
        queue_text(&store),
        None,
        "the token is still only in memory"
    );
    stub.revoke_works.store(true, Ordering::SeqCst);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-b"]);
}

/// A token that only memory holds and the service acknowledges is let go of: a later send neither
/// sends it again nor counts it.
#[tokio::test]
async fn a_memory_token_the_service_acknowledged_is_let_go_of() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // A first sign-in: the store cannot say, and the queue refuses the token in the commit and in
    // the send that settles it, so only memory holds it and the service is sent it from there.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true]);
    store.queue_writes(&[true, true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    assert_eq!(stub.revoked(), ["grant-b"]);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-b"], "and not sent again");
}

/// A write of the queue that installs the entry and then reports a failure, in the send that moves
/// a token out of memory: what the queue holds decides, so the token is sent once.
#[tokio::test]
async fn a_token_the_queue_took_while_reporting_a_failure_is_sent_once() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    // A first sign-in: the store cannot say, and the queue refuses the token in `commit`, so only
    // memory holds it. The next write of the queue, in the send, lands and reports a failure.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true, true]);
    store.queue_writes(&[true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    store.queue_write_lands_then_fails();
    signed_in.send_pending().await.expect("a send");
    assert_eq!(stub.revoked(), ["grant-b"], "the token was sent once");
    assert_eq!(queue_text(&store), None);
}

/// A store that refuses the clean-up of the queue does not keep a token that only memory holds from
/// the service: it is sent before the queue is worked through.
#[tokio::test]
async fn a_failing_queue_clean_up_does_not_keep_a_memory_token_from_the_service() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    // B is refused by the store, which cannot be read afterwards; A's entry is queued; B's entry is
    // refused and so is every later write of the queue, which the settlement's clean-up needs.
    store.session_next(SessionWrite::Refused);
    store.session_reads(&[false, true]);
    store.queue_writes(&[false, true, true, true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled
    );
    let mut revoked = stub.revoked();
    revoked.sort();
    assert_eq!(
        revoked,
        ["grant-a", "grant-b"],
        "B reached the service although the queue could not be cleaned up"
    );
}

/// A token that the queue refuses and the service cannot be told stays in memory, and the next send
/// ends it.
#[tokio::test]
async fn a_token_neither_the_queue_nor_the_service_took_is_kept_for_the_next_send() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    stub.revoke_works.store(false, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    store.queue_writes(&[true]);
    let _ = signed_in
        .end_withheld(
            RefreshToken::new("grant-x").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert!(stub.revoked().is_empty());
    stub.revoke_works.store(true, Ordering::SeqCst);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-x"]);
}

/// A keep whose caller's standing ended ends the tokens it came with, and says when the revocation
/// is still owed: the queue could not take it and the service was not told, so the token is only in
/// this process's memory, and the next send ends it. Where the service was told, or the queue holds
/// the revocation, nothing is owed.
#[tokio::test]
async fn a_keep_whose_standing_ended_says_when_its_revocation_reached_neither_queue_nor_service() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (queue_refuses, service_works, expected) in [
        (true, false, Commit::WithheldOwing),
        (true, true, Commit::Withheld),
        (false, false, Commit::Withheld),
    ] {
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(service_works, Ordering::SeqCst);
        let store = Arc::new(FaultyStore::new());
        let signed_in = account_on(&stub, &store);
        if queue_refuses {
            store.queue_writes(&[true]);
        }
        let outcome = signed_in
            .keep(
                issued_for("account-1", "grant-c", &["openid"]),
                "c-nonce",
                || None::<()>,
            )
            .await
            .answer
            .expect("a keep");
        assert_eq!(
            outcome, expected,
            "the queue refused: {queue_refuses}, the service works: {service_works}"
        );
        if expected == Commit::WithheldOwing {
            assert!(stub.revoked().is_empty(), "nothing reached the service");
            stub.revoke_works.store(true, Ordering::SeqCst);
            assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
            assert_eq!(stub.revoked(), ["grant-c"], "the next send ends it");
        }
    }
}

/// Ending the tokens of a sign-in that was withheld says what is owed and how the revocation
/// failed, whichever of the queue, the store and the service refused: where neither the queue nor
/// the service took the token it is held in memory and the revocation is owed; where the service
/// took it, or the queue holds it, nothing is owed, and the failure says which; where nothing
/// failed there is no failure to tell, though the service may not have been told yet.
#[tokio::test]
async fn ending_a_withheld_sign_ins_tokens_says_what_is_owed_and_how_the_revocation_failed() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (queue_refuses, send_fails, service_works, expected, failure) in [
        (
            true,
            false,
            false,
            Commit::WithheldOwing,
            Some("held in memory"),
        ),
        (
            true,
            false,
            true,
            Commit::Withheld,
            Some("ended at the service"),
        ),
        (
            false,
            true,
            false,
            Commit::Withheld,
            Some("held by the queue"),
        ),
        (
            false,
            true,
            true,
            Commit::Withheld,
            Some("ended at the service"),
        ),
        (false, false, false, Commit::Withheld, None),
        (false, false, true, Commit::Withheld, None),
    ] {
        let stub = Arc::new(Stub::new());
        stub.revoke_works.store(service_works, Ordering::SeqCst);
        let store = Arc::new(FaultyStore::new());
        let signed_in = account_on(&stub, &store);
        if queue_refuses {
            store.queue_writes(&[true]);
        }
        if send_fails {
            // The queue took the token, and the store cannot be read when the send begins.
            store.session_reads(&[true]);
        }
        let (commit, unrevoked) = signed_in
            .end_withheld(
                RefreshToken::new("grant-c").expect("a token"),
                Client::Desktop,
            )
            .await;
        let told = match unrevoked {
            None => None,
            Some(Unrevoked::Held(_)) => Some("held in memory"),
            Some(Unrevoked::Ended(_)) => Some("ended at the service"),
            Some(Unrevoked::Queued(_)) => Some("held by the queue"),
        };
        let case = format!(
            "the queue refused: {queue_refuses}, the send failed: {send_fails}, the service \
             works: {service_works}"
        );
        assert_eq!(commit, expected, "{case}");
        assert_eq!(told, failure, "{case}");
    }
}

/// The orders in which a failed revocation can leave more done than its first reading says, each
/// made through the store's own hooks, with the variant and what the queue holds. A queue write
/// can install its entry and then be reported as failed: where the service takes nothing either,
/// the token is held in memory and the queue holds its entry, and the failure says `Held`. A send
/// of the queue can reach the service and then fail to clean the queue up, the clean-up either
/// refused before it landed or landed before it failed: where a send of the token alone is then not
/// acknowledged, the failure says `Queued`, with the entry in the queue in the first order and
/// none in the second.
#[tokio::test]
async fn a_failed_revocation_says_where_the_token_stands_in_the_orders_that_leave_more_done() {
    let _clock = CLOCK.lock().await;
    rewind();
    // The queue's write lands and is reported as failed, and the service takes nothing. The
    // landing flag stands alone: the write is not refused first.
    let stub = Arc::new(Stub::new());
    stub.revoke_works.store(false, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    store.queue_write_lands_then_fails();
    let (commit, unrevoked) = signed_in
        .end_withheld(
            RefreshToken::new("grant-c").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert_eq!(commit, Commit::WithheldOwing);
    assert!(
        matches!(unrevoked, Some(Unrevoked::Held(_))),
        "neither took the token: {unrevoked:?}"
    );
    let queued = queue_text(&store).expect("the write landed: the queue holds an entry");
    assert!(queued.contains("grant-c"), "{queued}");
    assert!(stub.revoked().is_empty());

    // The send of the queue reaches the service, its clean-up is refused before it lands, and the
    // send of the token alone is not acknowledged: the queue still holds the entry.
    let stub = Arc::new(Stub::new());
    stub.revoke_once.store(true, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    store.queue_writes(&[false, true]);
    let (commit, unrevoked) = signed_in
        .end_withheld(
            RefreshToken::new("grant-d").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert_eq!(commit, Commit::Withheld);
    assert_eq!(stub.revoked(), ["grant-d"], "the service took it once");
    assert!(
        matches!(unrevoked, Some(Unrevoked::Queued(_))),
        "the send failed after the queue took the token: {unrevoked:?}"
    );
    let queued = queue_text(&store).expect("the clean-up was refused: the entry is still there");
    assert!(queued.contains("grant-d"), "{queued}");

    // The same, with the clean-up landing before it fails: the queue holds nothing, and the
    // variant is the same, so the line says only that the queue may still hold its entry.
    let stub = Arc::new(Stub::new());
    stub.revoke_once.store(true, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    store.queue_removal_lands_then_fails();
    let (commit, unrevoked) = signed_in
        .end_withheld(
            RefreshToken::new("grant-e").expect("a token"),
            Client::Desktop,
        )
        .await;
    assert_eq!(commit, Commit::Withheld);
    assert_eq!(stub.revoked(), ["grant-e"], "the service took it once");
    assert!(
        matches!(unrevoked, Some(Unrevoked::Queued(_))),
        "the send failed after the queue took the token: {unrevoked:?}"
    );
    assert_eq!(
        queue_text(&store),
        None,
        "the clean-up landed: the queue holds nothing"
    );
}

/// Makes one of the three states in which the revocation of a token that was not kept fails: the
/// queue refuses and the service takes nothing (`Held`), the queue refuses and the service takes
/// the token by a send of its own (`Ended`), and the queue takes the token, the service takes it in
/// the send of the queue, the clean-up is refused, and a send of the token alone is not
/// acknowledged (`Queued`). Returns the service and the store that make it.
fn revocation_that_fails_as(state: &str) -> (Arc<Stub>, Arc<FaultyStore>) {
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    match state {
        "Held" => {
            stub.revoke_works.store(false, Ordering::SeqCst);
            store.queue_writes(&[true]);
        }
        "Ended" => store.queue_writes(&[true]),
        "Queued" => {
            stub.revoke_once.store(true, Ordering::SeqCst);
            store.queue_writes(&[false, true]);
        }
        other => panic!("no state {other}"),
    }
    (stub, store)
}

/// What the variant of a failed revocation is called in `revocation_that_fails_as`.
fn state_of(unrevoked: &Option<Unrevoked>) -> &'static str {
    match unrevoked {
        Some(Unrevoked::Held(_)) => "Held",
        Some(Unrevoked::Ended(_)) => "Ended",
        Some(Unrevoked::Queued(_)) => "Queued",
        None => "none",
    }
}

/// A keep whose commit fails ends its token through the one function and answers the commit's own
/// failure, with how the revocation failed beside it, in each of the three states; where both the
/// queue and the service refuse, the token is held in memory and the next send ends it.
#[tokio::test]
async fn a_keep_whose_commit_fails_answers_its_failure_and_says_where_its_token_stands() {
    let _clock = CLOCK.lock().await;
    rewind();
    // The failure a commit gives when the grant's write is refused, taken from a commit alone.
    let alone = Arc::new(FaultyStore::new());
    alone.session_next(SessionWrite::Refused);
    let commit_failure = account_on(&Arc::new(Stub::new()), &alone)
        .commit(
            issued_for("account-1", "grant-k", &["openid"]),
            "k-nonce",
            || Some(()),
        )
        .await
        .expect_err("the grant's write is refused")
        .to_string();
    for (state, queue_holds, taken) in [
        ("Held", false, &[][..]),
        ("Ended", false, &["grant-k"][..]),
        ("Queued", true, &["grant-k"][..]),
    ] {
        let (stub, store) = revocation_that_fails_as(state);
        store.session_next(SessionWrite::Refused);
        let signed_in = account_on(&stub, &store);
        let kept = signed_in
            .keep(
                issued_for("account-1", "grant-k", &["openid"]),
                "k-nonce",
                || Some(()),
            )
            .await;
        assert_eq!(
            kept.answer.expect_err("the commit's failure").to_string(),
            commit_failure,
            "{state}: the answer is the commit's own failure"
        );
        assert_eq!(state_of(&kept.unrevoked), state, "{state}");
        assert_eq!(stub.revoked(), taken, "{state}");
        assert_eq!(
            queue_text(&store).is_some_and(|queued| queued.contains("grant-k")),
            queue_holds,
            "{state}: what the queue holds"
        );
        if state == "Held" {
            stub.revoke_works.store(true, Ordering::SeqCst);
            assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
            assert_eq!(stub.revoked(), ["grant-k"], "the next send ended the token");
        }
    }
}

/// A keep whose caller's standing does not hold ends its token through the one function, with the
/// outcome and how the revocation failed beside it, in each of the three states.
#[tokio::test]
async fn a_keep_that_withholds_says_where_its_token_stands() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (state, expected, queue_holds, taken) in [
        ("Held", Commit::WithheldOwing, false, &[][..]),
        ("Ended", Commit::Withheld, false, &["grant-k"][..]),
        ("Queued", Commit::Withheld, true, &["grant-k"][..]),
    ] {
        let (stub, store) = revocation_that_fails_as(state);
        let signed_in = account_on(&stub, &store);
        let kept = signed_in
            .keep(
                issued_for("account-1", "grant-k", &["openid"]),
                "k-nonce",
                || None::<()>,
            )
            .await;
        assert_eq!(kept.answer.expect("an outcome"), expected, "{state}");
        assert_eq!(state_of(&kept.unrevoked), state, "{state}");
        assert_eq!(stub.revoked(), taken, "{state}");
        assert_eq!(
            queue_text(&store).is_some_and(|queued| queued.contains("grant-k")),
            queue_holds,
            "{state}: what the queue holds"
        );
    }
}

/// A token that neither the queue nor the service takes is held in memory once however often it is
/// refused, so a service that answers later is sent it once, and a service that does not is not
/// counted as owed it twice.
#[tokio::test]
async fn a_token_refused_twice_is_held_in_memory_once() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    stub.revoke_works.store(false, Ordering::SeqCst);
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    store.queue_writes(&[true, true, true, true]);
    for _ in 0..2 {
        let _ = signed_in
            .end_withheld(
                RefreshToken::new("grant-x").expect("a token"),
                Client::Desktop,
            )
            .await;
    }
    assert_eq!(
        signed_in.send_pending().await.expect("a send"),
        1,
        "one token is owed, not two"
    );
    stub.revoke_works.store(true, Ordering::SeqCst);
    assert_eq!(signed_in.send_pending().await.expect("a send"), 0);
    assert_eq!(stub.revoked(), ["grant-x"], "sent once");
}

/// A sign-in the settlement does not leave kept is not reported as kept: the store holds the new
/// grant and the queue still names it, because the settlement could not run, so the next recovery
/// would remove it. The outcome is unsettled, and a second run ends both tokens.
#[tokio::test]
async fn a_sign_in_the_next_recovery_would_remove_is_not_reported_as_kept() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    // B's write lands and reports a failure; the read-back fails and so does the settlement's
    // first read; the queue takes both entries.
    store.session_next(SessionWrite::LandsThenFails);
    store.session_reads(&[false, true, true]);
    assert_eq!(
        signed_in
            .keep(
                issued_for("account-1", "grant-b", &["openid"]),
                "a-nonce",
                || Some(())
            )
            .await
            .answer
            .expect("the store could not say"),
        Commit::Unsettled,
        "the store holds B and the queue names it: not a sign-in that is kept"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-b"));
    let restarted = account_on(&stub, &store);
    assert_eq!(restarted.recover().await.expect("a recovery"), 0);
    let mut revoked = stub.revoked();
    revoked.sort();
    assert_eq!(revoked, ["grant-a", "grant-b"]);
    assert_eq!(
        restarted.status().expect("a status"),
        AccountStatus::SignedOut
    );
}

/// A sign-in the store is known not to have kept is ended at the service, once, and the grant the
/// device holds is left alone.
#[tokio::test]
async fn a_sign_in_the_store_is_known_not_to_have_kept_ends_its_token_and_leaves_the_old_grant() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(SessionWrite::Refused);
    signed_in
        .keep(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .answer
        .expect_err("the store refused the new grant");
    assert_eq!(
        stub.revoked(),
        ["grant-b"],
        "only the token that was not kept"
    );
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-a"));
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));
}

/// A write that fails at its last step, after the new grant is in place, is the commit: the queue
/// keeps the old grant's revocation and sends it, and the new grant is the one kept.
#[tokio::test]
async fn a_write_that_lands_and_then_fails_is_the_commit() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("A");
    store.session_next(SessionWrite::LandsThenFails);
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the grant is in place, so the commit stands");
    assert_eq!(stored_refresh(&store.inner).as_deref(), Some("grant-b"));
    assert_eq!(stub.revoked(), ["grant-a"], "the replaced grant is ended");
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { .. }
    ));
}

/// A grant the service no longer honours ends; an unknown outcome keeps it for the next ask.
#[tokio::test]
async fn invalid_grant_ends_the_sign_in_and_an_unknown_outcome_keeps_it() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    stub.answer_refresh(|_| {
        Err(ClientError::Host(ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            "the answer did not arrive".to_owned(),
        )))
    });
    let error = signed_in
        .token("voice")
        .await
        .expect_err("an unknown outcome");
    assert_eq!(error.code(), ErrorCode::OutcomeUnknown);
    assert_eq!(stored_refresh(&store).as_deref(), Some("first"));
    stub.answer_refresh(|_| Ok(Refreshed::Ended));
    let error = signed_in.token("voice").await.expect_err("ended");
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(stored_refresh(&store), None);
    assert_eq!(signed_in.status().expect("a status"), AccountStatus::Ended);
    assert!(
        stub.revoked().is_empty(),
        "an ended grant has nothing to revoke"
    );
    rewind();
}

/// A refresh answer that failed a check ends the grant and revokes the token it carried.
#[tokio::test]
async fn a_refused_refresh_answer_ends_the_grant_and_revokes_its_token() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();
    stub.answer_refresh(|_| {
        Ok(Refreshed::Refused {
            leftover: Some(RefreshToken::new("leftover").expect("a token")),
        })
    });
    assert!(signed_in.token("voice").await.is_err());
    assert_eq!(stored_refresh(&store), None);
    assert_eq!(stub.revoked(), ["leftover"]);
    rewind();
}

/// A sign-out with the service out of reach signs this device out at once, and tells the service
/// at the next start.
#[tokio::test]
async fn a_sign_out_with_the_service_unreachable_signs_out_here_and_sends_later() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    stub.revoke_works.store(false, Ordering::SeqCst);
    let out = signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(out.was_signed_in);
    assert!(!out.service_told);
    assert_eq!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedOut
    );
    stub.revoke_works.store(true, Ordering::SeqCst);
    assert_eq!(
        account(&stub, &store).recover().await.expect("a recovery"),
        0
    );
    assert_eq!(stub.revoked(), ["grant-a"]);
}

/// A send whose removal of the queue's entry lands and reports a failure returns that error, and
/// the queue then holds nothing: the service took the ending.
#[tokio::test]
async fn a_send_whose_removal_lands_and_reports_a_failure_returns_the_error() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    stub.revoke_works.store(false, Ordering::SeqCst);
    let out = signed_in
        .sign_out(|| Ok::<(), ()>(()))
        .await
        .expect("a sign-out")
        .expect("nothing refuses it");
    assert!(!out.service_told);

    // The service takes the ending, and the removal of its entry lands and reports a failure.
    stub.revoke_works.store(true, Ordering::SeqCst);
    store.queue_removal_lands_then_fails();
    signed_in
        .send_pending()
        .await
        .expect_err("the removal reported a failure");
    assert_eq!(stub.revoked(), ["grant-a"], "the service took it once");
    assert_eq!(
        queue_text(&store),
        None,
        "the removal landed: the queue holds nothing"
    );
}

/// The scoped source: a grant without a scope is never presented for it.
#[tokio::test]
async fn a_token_for_a_scope_the_grant_lacks_is_refused() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    assert_eq!(
        signed_in
            .token("openid")
            .await
            .expect_err("signed out")
            .code(),
        ErrorCode::HostNotConfigured
    );
    signed_in
        .commit(
            issued_for("account-1", "first", &["openid", "voice"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    let refused = signed_in
        .token(LEASE_SCOPE)
        .await
        .expect_err("no lease scope");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    assert!(signed_in.token("voice").await.is_ok());
    assert!(
        signed_in.usage().await.expect("usage").is_none(),
        "no usage scope"
    );
}

/// After an exchange, userinfo naming another account undoes the sign-in; a userinfo failure keeps
/// it with the address unread; a good answer keeps the address.
#[tokio::test]
async fn the_identity_read_after_a_sign_in_is_held_to_the_sign_ins_subject() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    let sign_in = || issued_for("account-1", "grant", &["openid", "email", USAGE_SCOPE]);

    signed_in
        .commit(sign_in(), "a-nonce", || Some(()))
        .await
        .expect("a sign-in");
    *stub.identity.lock().expect("the identity") = Some(Err(ErrorCode::UpstreamUnavailable));
    assert_eq!(
        signed_in
            .complete_identity(|| Some(()))
            .await
            .expect("a read"),
        IdentityRead::Unread
    );
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { email: None, .. }
    ));

    *stub.identity.lock().expect("the identity") = Some(Ok(AccountIdentity {
        subject: "account-1".to_owned(),
        email: Some("sam@example.com".to_owned()),
        name: None,
    }));
    assert_eq!(
        signed_in
            .complete_identity(|| Some(()))
            .await
            .expect("a read"),
        IdentityRead::Read
    );
    assert!(matches!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedIn { email: Some(ref email), .. } if email == "sam@example.com"
    ));

    *stub.identity.lock().expect("the identity") = Some(Ok(AccountIdentity {
        subject: "account-2".to_owned(),
        email: Some("someone@example.com".to_owned()),
        name: None,
    }));
    assert_eq!(
        signed_in
            .complete_identity(|| Some(()))
            .await
            .expect("a read"),
        IdentityRead::Disagreed
    );
    assert_eq!(
        signed_in.status().expect("a status"),
        AccountStatus::SignedOut
    );
    assert_eq!(stub.revoked(), ["grant"]);
}

/// The identity's write is asked immediately before it, after the grant is read again under the
/// account's hold: where the standing ended while that read was made, nothing is written, so the
/// store is handed no write at all, and the outcome is [`IdentityRead::Unread`]. The control:
/// where the standing holds, the one write the store is handed is made with the guard held.
#[tokio::test]
async fn an_identity_read_whose_standing_ends_while_the_grant_is_read_writes_nothing() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_identity());
    *stub.identity.lock().expect("the identity") = Some(Ok(AccountIdentity {
        subject: "account-1".to_owned(),
        email: Some("sam@example.com".to_owned()),
        name: Some("Sam".to_owned()),
    }));
    let store = Arc::new(FaultyStore::new());
    let signed_in = account_on(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the sign-in");

    for standing_holds in [false, true] {
        let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        store.count_the_guards_held_at_each_write(&held);
        let writes_before = store.writes_made().len();
        let reads_before = stub.identity_reads.load(Ordering::SeqCst);
        let reading = {
            let signed_in = Arc::clone(&signed_in);
            let standing = Arc::clone(&standing);
            let held = Arc::clone(&held);
            tokio::spawn(async move {
                signed_in
                    .complete_identity(|| {
                        standing
                            .load(Ordering::SeqCst)
                            .then(|| StandingHeld::new(&held))
                    })
                    .await
            })
        };
        while stub.identity_reads.load(Ordering::SeqCst) == reads_before {
            tokio::task::yield_now().await;
        }
        if !standing_holds {
            // The next read of the session item is the one the identity's write is prepared by.
            store.standing_ends_after_the_session_read(&standing);
        }
        stub.identity_held
            .as_ref()
            .expect("a held read")
            .add_permits(1);
        let read = reading.await.expect("the read runs").expect("a read");
        if standing_holds {
            assert_eq!(read, IdentityRead::Read, "the control");
            assert_eq!(
                store.writes_made()[writes_before..],
                [("session", 1)],
                "the one write is made with the guard held"
            );
        } else {
            assert!(
                !standing.load(Ordering::SeqCst),
                "the standing ended while the grant was read"
            );
            assert_eq!(read, IdentityRead::Unread);
            assert_eq!(
                store.writes_made().len(),
                writes_before,
                "the store was handed no write at all"
            );
        }
        assert_eq!(held.load(Ordering::SeqCst), 0, "no guard is left held");
    }
}

/// The address and name are written under the caller's standing, asked after the service has
/// answered and the grant is read, immediately before the write: where the authority ended while the
/// service took its time, nothing is written and the read is left as one that could not be made,
/// the grant the sign-in kept stays. The control: where the standing holds, the same read keeps
/// the address.
#[tokio::test]
async fn an_identity_read_whose_standing_ended_while_the_service_answered_writes_nothing() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_identity());
    *stub.identity.lock().expect("the identity") = Some(Ok(AccountIdentity {
        subject: "account-1".to_owned(),
        email: Some("sam@example.com".to_owned()),
        name: Some("Sam".to_owned()),
    }));
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the sign-in");

    for standing_holds in [false, true] {
        let standing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let reads_before = stub.identity_reads.load(Ordering::SeqCst);
        let reading = {
            let signed_in = Arc::clone(&signed_in);
            let standing = Arc::clone(&standing);
            tokio::spawn(async move {
                signed_in
                    .complete_identity(|| standing.load(Ordering::SeqCst).then_some(()))
                    .await
            })
        };
        while stub.identity_reads.load(Ordering::SeqCst) == reads_before {
            tokio::task::yield_now().await;
        }
        standing.store(standing_holds, Ordering::SeqCst);
        stub.identity_held
            .as_ref()
            .expect("a held read")
            .add_permits(1);
        let read = reading.await.expect("the read runs").expect("a read");
        if standing_holds {
            assert_eq!(read, IdentityRead::Read, "the control");
            assert!(matches!(
                signed_in.status().expect("a status"),
                AccountStatus::SignedIn { email: Some(ref email), .. } if email == "sam@example.com"
            ));
        } else {
            assert_eq!(read, IdentityRead::Unread);
            assert!(
                matches!(
                    signed_in.status().expect("a status"),
                    AccountStatus::SignedIn { email: None, .. }
                ),
                "the grant stays and no address was written"
            );
        }
    }
}

/// An identity read that disagrees ends only the grant it was read for: a sign-in that replaced
/// that grant while the read was out stays, with nothing of it revoked.
#[tokio::test]
async fn a_disagreeing_identity_ends_only_the_grant_it_was_read_for() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_identity());
    *stub.identity.lock().expect("the identity") = Some(Ok(AccountIdentity {
        subject: "someone-else".to_owned(),
        email: None,
        name: None,
    }));
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the first sign-in");

    let reading = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.complete_identity(|| Some(())).await })
    };
    while stub.identity_reads.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    signed_in
        .commit(
            issued_for("account-2", "grant-b", &["openid"]),
            "b-nonce",
            || Some(()),
        )
        .await
        .expect("the second sign-in");
    stub.identity_held
        .as_ref()
        .expect("a held read")
        .add_permits(1);

    let read = reading.await.expect("the read runs").expect("a read");
    assert_eq!(
        read,
        IdentityRead::Unread,
        "the read was for a grant no longer here"
    );
    assert_eq!(stored_refresh(&store).as_deref(), Some("grant-b"));
    assert!(
        !stub.revoked().contains(&"grant-b".to_owned()),
        "{:?}",
        stub.revoked()
    );
}

/// A refresh that narrows the grant is kept, and the token is refused for the scope the grant no
/// longer carries.
#[tokio::test]
async fn a_refresh_that_drops_the_asked_for_scope_is_kept_and_the_token_refused() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    stub.answer_refresh(|count| {
        Ok(Refreshed::Rotated(issued_for(
            "account-1",
            &format!("narrowed-{count}"),
            &["openid", "voice"],
        )))
    });
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant", &["openid", "voice", LEASE_SCOPE]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    expire();

    let refused = signed_in
        .token(LEASE_SCOPE)
        .await
        .expect_err("the narrowed grant has no lease scope");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    assert_eq!(stored_refresh(&store).as_deref(), Some("narrowed-1"));
    let voice = signed_in
        .token("voice")
        .await
        .expect("the narrowed grant still serves voice");
    assert_eq!(voice.expose(), "narrowed-1-access");
    assert_eq!(stub.refreshes.load(Ordering::SeqCst), 1);
    rewind();
}

/// Usage names the grant it was read with, as the status does: a sign-in that replaced the grant
/// while the read was out, even for the same address, is another generation, so the page can tell
/// the figures are not the current sign-in's.
#[tokio::test]
async fn usage_names_the_grant_it_was_read_with() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding_usage());
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid", USAGE_SCOPE]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the first sign-in");
    let first = generation_of(&signed_in);

    let reading = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.usage().await })
    };
    while stub.usage_reads.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    signed_in
        .commit(
            issued_for("account-1", "grant-b", &["openid", USAGE_SCOPE]),
            "b-nonce",
            || Some(()),
        )
        .await
        .expect("the second sign-in, the same account");
    let second = generation_of(&signed_in);
    assert_ne!(first, second, "each grant is its own generation");
    stub.usage_held
        .as_ref()
        .expect("a held read")
        .add_permits(1);

    let read = reading
        .await
        .expect("the read runs")
        .expect("a read")
        .expect("the grant carries the usage scope");
    assert_eq!(read.generation, first, "the figures are the first grant's");
    assert_ne!(read.generation, generation_of(&signed_in));
}

/// The generation the status names for the grant signed in now.
fn generation_of(signed_in: &SignedInAccount) -> String {
    match signed_in.status().expect("a status") {
        AccountStatus::SignedIn { generation, .. } => generation,
        other => panic!("not signed in: {other:?}"),
    }
}

/// The usage read takes its token and its generation from one hold of the account, as the list's
/// read does. The first grant's token is being made by a refresh, which holds the account across
/// its request, and a sign-in that replaces the grant waits for it; the replacing grant's access
/// token has the same text as the one the refresh gives. The figures are the first grant's, and
/// the generation is the first grant's, not the replacing one's that a later read by the token's
/// text would find.
#[tokio::test]
async fn usage_takes_its_token_and_its_generation_from_one_hold_of_the_account() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::holding());
    stub.answer_refresh(|_| {
        Ok(Refreshed::Rotated(issued_with_access(
            "account-1",
            "rotated-a",
            "shared-access",
            &["openid", USAGE_SCOPE],
        )))
    });
    let store = Arc::new(MemoryStore::new());
    let signed_in = account(&stub, &store);
    signed_in
        .commit(
            issued_for("account-1", "grant-a", &["openid", USAGE_SCOPE]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the first sign-in");
    let first = generation_of(&signed_in);
    expire();

    let reading = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move { signed_in.usage().await })
    };
    for _ in 0..10_000 {
        if stub.refreshes.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        1,
        "the read is making its token, with the account held"
    );
    let replacing = {
        let signed_in = Arc::clone(&signed_in);
        tokio::spawn(async move {
            signed_in
                .commit(
                    issued_with_access(
                        "account-1",
                        "grant-b",
                        "shared-access",
                        &["openid", USAGE_SCOPE],
                    ),
                    "b-nonce",
                    || Some(()),
                )
                .await
        })
    };
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(
        !replacing.is_finished(),
        "the replacing sign-in waits for the account"
    );
    stub.release();

    // Each wait has a bound of its own, so that a hold that is never given back fails the case.
    let bound = std::time::Duration::from_secs(60);
    let read = tokio::time::timeout(bound, reading)
        .await
        .expect("the read ends")
        .expect("the read runs")
        .expect("a read")
        .expect("the grant carries the usage scope");
    tokio::time::timeout(bound, replacing)
        .await
        .expect("the sign-in ends")
        .expect("the sign-in runs")
        .expect("the second sign-in, the same account");
    let second = generation_of(&signed_in);
    assert_ne!(first, second, "each grant is its own generation");
    assert_eq!(read.generation, first, "the figures are the first grant's");
    rewind();
}

/// A usage read that fails is a failure of a read: the class of a service that is not available
/// now when the transport could not tell whether the service answered, never an unknown outcome,
/// since a read changes nothing. Any other class stays what it was.
#[tokio::test]
async fn a_usage_read_that_fails_is_a_service_not_available_now_and_never_unknown() {
    let _clock = CLOCK.lock().await;
    rewind();
    for (failure, expected) in [
        (ErrorCode::OutcomeUnknown, ErrorCode::UpstreamUnavailable),
        (
            ErrorCode::UpstreamUnavailable,
            ErrorCode::UpstreamUnavailable,
        ),
        (ErrorCode::InvalidArgument, ErrorCode::InvalidArgument),
    ] {
        let stub = Arc::new(Stub::new());
        *stub.usage_fails.lock().expect("the plan") = Some(failure);
        let store = Arc::new(MemoryStore::new());
        let signed_in = account(&stub, &store);
        signed_in
            .commit(
                issued_for("account-1", "grant-a", &["openid", USAGE_SCOPE]),
                "a-nonce",
                || Some(()),
            )
            .await
            .expect("a sign-in");
        let Err(error) = signed_in.usage().await else {
            panic!("{failure:?}: a read that failed gave figures");
        };
        assert_eq!(error.code(), expected, "{failure:?}");
        assert_eq!(stub.usage_reads.load(Ordering::SeqCst), 1, "{failure:?}");
    }
}

/* ---- An account service at another origin ----------------------------------------------------- */

/// The origin of a service the owner runs, and of another service: the issuer of each is its own
/// origin and `/auth`, and no answer, document or mark of one is taken for the other's.
const OWNER: &str = "https://owner.example";
const ELSEWHERE: &str = "https://elsewhere.example";

/// A request at `origin` for the application's own identity, answered on the loopback redirect,
/// and the grant that answer carries: the answer names `origin`'s issuer.
fn granted_at(origin: &str) -> AuthorisationGrant {
    let request =
        AuthorisationRequest::asking_at_origin(origin, Client::Desktop, Redirect::Loopback, &[])
            .expect("a request");
    let state = parameters(&Url::parse(&request.url()).expect("an address"))["state"][0].clone();
    let mut pending = PendingAuthorisation::new(request);
    let answer = callback(
        Redirect::Loopback.uri(),
        &[
            ("code", "a-code"),
            ("state", &state),
            ("iss", &issuer_of(origin)),
        ],
    );
    match pending.answer(&answer, Carrier::Terminal) {
        Answer::Granted(grant) => grant,
        other => panic!("a grant: {other:?}"),
    }
}

/// The account service at `origin`, over the scripted exchange.
fn service_at(http: &Arc<Scripted>, origin: &str) -> ManagedAccountService {
    ManagedAccountService::at_origin(origin, Arc::clone(http) as Arc<dyn AccountHttp>)
        .with_clock(now)
}

/// KR-REQ-20.19: a request at a service the owner runs goes to that service's own authorisation
/// endpoint with exactly the parameters the managed one sends, each once; an origin that is not an
/// account service's is refused before an address is built.
#[test]
fn a_request_at_an_origin_names_that_origin_and_exactly_its_parameters() {
    let managed =
        AuthorisationRequest::new(Client::Desktop, Redirect::Loopback).expect("a request");
    let managed_names: Vec<String> = parameters(&Url::parse(&managed.url()).expect("an address"))
        .into_keys()
        .collect();
    let owner = AuthorisationRequest::asking_at_origin(
        OWNER,
        Client::Desktop,
        Redirect::Loopback,
        &["backup.write"],
    )
    .expect("a request");
    let url = Url::parse(&owner.url()).expect("an address");
    assert_eq!(url.origin().ascii_serialization(), OWNER);
    assert_eq!(url.host_str(), Some("owner.example"));
    assert_eq!(url.path(), AUTHORIZE_PATH);
    let parameters = parameters(&url);
    assert_eq!(
        parameters.keys().cloned().collect::<Vec<_>>(),
        managed_names,
        "the parameters the managed service is sent, and no others"
    );
    assert!(parameters.values().all(|values| values.len() == 1));
    let one = |name: &str| parameters[name][0].as_str();
    assert_eq!(one("client_id"), Client::Desktop.id());
    assert_eq!(one("redirect_uri"), Redirect::Loopback.uri());
    assert_eq!(
        one("scope"),
        "openid profile email offline_access backup.write"
    );
    assert_eq!(one("prompt"), "login");
    for secret in ["state", "nonce", "code_challenge"] {
        assert!(base64url_43(one(secret)), "{secret}");
    }

    // A loopback origin over plain http is the one a local deployment stands at.
    let local = AuthorisationRequest::asking_at_origin(
        "http://127.0.0.1:8805",
        Client::Desktop,
        Redirect::Loopback,
        &[],
    )
    .expect("a request");
    assert!(
        local
            .url()
            .starts_with("http://127.0.0.1:8805/auth/oauth2/authorize?")
    );
    for refused in [
        "",
        "owner.example",
        "http://owner.example",
        "https://owner.example/auth",
        "ftp://owner.example",
        // Another spelling of an origin that is accepted, and so another signing input for it: a
        // trailing slash, an upper-case host, the default port written out, and a query.
        "https://owner.example/",
        "https://OWNER.example",
        "https://owner.example:443",
        "https://owner.example?next=1",
        // Spelled as an origin is, and not an address: its punycode label does not decode.
        "https://a.b.c.xn--pokxncvks",
    ] {
        let error = AuthorisationRequest::asking_at_origin(
            refused,
            Client::Desktop,
            Redirect::Loopback,
            &[],
        )
        .expect_err("not an account service's origin");
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{refused:?}");
    }
}

/// Section 17: issuer checks, at every origin. An answer to a request at an origin names that
/// origin's issuer: another service's issuer, the managed one among them, grants nothing, and the
/// origin's own beside it is accepted.
#[test]
fn an_answer_naming_another_origins_issuer_fails_and_grants_nothing_at_every_origin() {
    for (origin, other) in [
        (OWNER, ISSUER.to_owned()),
        (OWNER, issuer_of(ELSEWHERE)),
        (ACCOUNT_ORIGIN, issuer_of(OWNER)),
    ] {
        for carrier in [Carrier::Terminal, Carrier::Continuing] {
            let request = AuthorisationRequest::asking_at_origin(
                origin,
                Client::Desktop,
                Redirect::Loopback,
                &[],
            )
            .expect("a request");
            let state =
                parameters(&Url::parse(&request.url()).expect("an address"))["state"][0].clone();
            let mut pending = PendingAuthorisation::new(request);
            let named = |issuer: &str| {
                callback(
                    Redirect::Loopback.uri(),
                    &[("code", "a-code"), ("state", &state), ("iss", issuer)],
                )
            };
            assert!(
                matches!(
                    pending.answer(&named(&other), carrier),
                    Answer::Failed(AnswerFault::OtherIssuer)
                ),
                "{origin} {carrier:?} {other}"
            );
            assert!(!pending.is_waiting());
        }
        let request = AuthorisationRequest::asking_at_origin(
            origin,
            Client::Desktop,
            Redirect::Loopback,
            &[],
        )
        .expect("a request");
        let state =
            parameters(&Url::parse(&request.url()).expect("an address"))["state"][0].clone();
        let mut pending = PendingAuthorisation::new(request);
        let own = callback(
            Redirect::Loopback.uri(),
            &[
                ("code", "a-code"),
                ("state", &state),
                ("iss", &issuer_of(origin)),
            ],
        );
        assert!(
            matches!(pending.answer(&own, Carrier::Terminal), Answer::Granted(_)),
            "{origin}: its own issuer is accepted"
        );
    }
}

/// KR-REQ-20.19: an exchange and a refresh at a service the owner runs are issued for that
/// service's issuer and refused for any other, the managed one included; the managed service is
/// held to the managed issuer the same way. A refused answer hands back its refresh token.
#[tokio::test]
async fn an_id_token_is_accepted_for_its_own_origins_issuer_and_for_no_other() {
    let client = Client::Desktop;
    for (origin, issuer, accepted) in [
        (OWNER, issuer_of(OWNER), true),
        (OWNER, ISSUER.to_owned(), false),
        (OWNER, issuer_of(ELSEWHERE), false),
        (ACCOUNT_ORIGIN, ISSUER.to_owned(), true),
        (ACCOUNT_ORIGIN, issuer_of(OWNER), false),
    ] {
        let grant = granted_at(origin);
        let mut claims = claims(client, grant.nonce());
        claims["iss"] = serde_json::json!(issuer);
        let http = Scripted::answering(vec![(200, token_answer(&claims))]);
        let outcome = service_at(&http, origin)
            .exchange(&grant)
            .await
            .expect("an answer");
        match (outcome, accepted) {
            (Exchanged::Issued(issued), true) => assert_eq!(issued.subject, "account-1"),
            (Exchanged::Refused { leftover }, false) => assert_eq!(
                leftover.map(|token| token.expose().to_owned()),
                Some("a-refresh-token".to_owned()),
                "{origin} {issuer}"
            ),
            (other, _) => panic!("{origin} {issuer}: {other:?}"),
        }
        assert_eq!(
            http.seen()[0].1,
            format!("{origin}{TOKEN_PATH}"),
            "the exchange goes to the service the client was made for"
        );

        // The refresh of a grant kept for this origin is checked against the same issuer.
        let mut refresh_claims = claims.clone();
        refresh_claims
            .as_object_mut()
            .expect("an object")
            .remove("nonce");
        let http = Scripted::answering(vec![(200, refresh_answer(Some(refresh_claims)))]);
        let kept = StoredGrant::new(
            &issuer_of(origin),
            issued_as(client, "account-1", "a-refresh-token", &["openid", "voice"]),
            "the-sign-in-nonce",
            NOW * 1000,
        )
        .expect("a grant");
        let refreshed = service_at(&http, origin)
            .refresh(&kept)
            .await
            .expect("an answer");
        match (refreshed, accepted) {
            (Refreshed::Rotated(_), true) | (Refreshed::Refused { leftover: Some(_) }, false) => {}
            (other, _) => panic!("{origin} {issuer}: {other:?}"),
        }
    }
}

/// A code and its verifier are exchanged only at the service the request was made for, and a stored
/// grant is refreshed only at the service that issued it: at another, the call is refused and nothing
/// is sent.
#[tokio::test]
async fn a_code_is_not_exchanged_and_a_grant_is_not_refreshed_at_another_services_issuer() {
    let client = Client::Desktop;
    let managed_code = granted(client, Redirect::Loopback);
    let owner_code = granted_at(OWNER);
    for (what, origin, code) in [
        (
            "a managed code at the owner's service",
            OWNER,
            &managed_code,
        ),
        (
            "the owner's code at the managed service",
            ACCOUNT_ORIGIN,
            &owner_code,
        ),
    ] {
        let http = Scripted::answering(vec![(200, serde_json::json!({}))]);
        let error = service_at(&http, origin)
            .exchange(code)
            .await
            .expect_err(what);
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{what}");
        assert!(http.seen().is_empty(), "{what}: nothing was sent");
    }

    let grant_of = |origin: &str| {
        StoredGrant::new(
            &issuer_of(origin),
            issued_as(client, "account-1", "a-refresh-token", &["openid", "voice"]),
            "the-sign-in-nonce",
            NOW * 1000,
        )
        .expect("a grant")
    };
    for (what, origin, kept) in [
        (
            "a managed grant at the owner's service",
            OWNER,
            grant_of(ACCOUNT_ORIGIN),
        ),
        (
            "the owner's grant at the managed service",
            ACCOUNT_ORIGIN,
            grant_of(OWNER),
        ),
    ] {
        let http = Scripted::answering(vec![(200, serde_json::json!({}))]);
        let error = service_at(&http, origin)
            .refresh(&kept)
            .await
            .expect_err(what);
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{what}");
        assert!(http.seen().is_empty(), "{what}: nothing was sent");
    }
}

/// The account of the service at `origin`, over a store of its own or a shared one.
fn account_at(origin: &str, stub: &Arc<Stub>, store: &Arc<MemoryStore>) -> Arc<SignedInAccount> {
    Arc::new(
        SignedInAccount::at_origin(
            origin,
            Arc::clone(stub) as Arc<dyn AccountService>,
            Arc::clone(store) as Arc<dyn SecretStore>,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    )
}

/// KR-REQ-20.19: a grant kept for one service is not read back as another's, whatever a store
/// holds: the document names the issuer it was kept for, and an account of another issuer refuses
/// it, and asks its service for nothing. A document whose issuer was edited is refused the same way.
#[tokio::test]
async fn a_grant_kept_for_one_origin_is_not_read_back_for_another() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let owner = account_at(OWNER, &stub, &store);
    owner
        .commit(
            issued_for("account-1", "owner-grant", &["openid", "backup.write"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the owner's sign-in");
    assert!(matches!(
        owner.status().expect("its own grant reads"),
        AccountStatus::SignedIn { .. }
    ));
    for (what, other) in [
        ("the managed account", account(&stub, &store)),
        (
            "another service's account",
            account_at(ELSEWHERE, &stub, &store),
        ),
    ] {
        let refused = other.status().expect_err(what);
        assert_eq!(refused.code(), ErrorCode::StorageUnavailable, "{what}");
        let refused = other.token("backup.write").await.expect_err(what);
        assert_eq!(refused.code(), ErrorCode::StorageUnavailable, "{what}");
    }

    // The other way: the managed account's grant is not the owner's.
    let managed_store = Arc::new(MemoryStore::new());
    account(&stub, &managed_store)
        .commit(
            issued_for("account-1", "managed-grant", &["openid", "backup.write"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("the managed sign-in");
    let refused = account_at(OWNER, &stub, &managed_store)
        .status()
        .expect_err("the managed grant is not the owner's");
    assert_eq!(refused.code(), ErrorCode::StorageUnavailable);

    // A document whose issuer was edited to another's is refused where it was kept.
    let name = SecretName::new("account/session").expect("a name");
    let bytes = store.get(&name).expect("a read").expect("a grant");
    let mut document: serde_json::Value = serde_json::from_slice(bytes.expose()).expect("json");
    document["issuer"] = serde_json::json!(issuer_of(ELSEWHERE));
    store
        .set(&name, &serde_json::to_vec(&document).expect("bytes"))
        .expect("written");
    assert_eq!(
        owner.status().expect_err("an edited document").code(),
        ErrorCode::StorageUnavailable
    );
    assert_eq!(
        stub.refreshes.load(Ordering::SeqCst),
        0,
        "no refresh was asked of a service for a grant that was not its own"
    );
}

/// The marks the digest of {domain, issuer, subject, origin} gives, worked out apart from this
/// crate (SHA-256 over each part's length as eight bytes big-endian and then the part).
const MANAGED_MARK: &str = "496fdd6d0a0a59eaeca53e35060c67882995ae95b181eac6a546832f34eb5da6";
const OWNER_MARK_AT_OWNER: &str =
    "47b4487171402ddb609663c6f64b2f9294d5a22284115cef7b4184fa98e982ad";
const OWNER_MARK_AT_ELSEWHERE: &str =
    "0323044dcd748ac8975b100da2d3827c55179a749a245543570ba8616de75668";

/// KR-REQ-20.19: the mark of an account at a service the owner runs is never the mark of the same
/// subject at the managed service, and is taken from the issuer the grant itself names, not from
/// the origin the token is presented at.
#[tokio::test]
async fn the_mark_of_an_account_at_another_origin_is_taken_from_its_own_issuer() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let managed = account(&stub, &Arc::new(MemoryStore::new()));
    let owner = account_at(OWNER, &stub, &Arc::new(MemoryStore::new()));
    for kept in [&managed, &owner] {
        kept.commit(
            issued_for("account-1", "a-grant", &["openid", "backup.write"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");
    }
    let mark = |kept: &SignedInAccount, origin: &str| {
        kept.mark(origin)
            .expect("a read")
            .expect("signed in")
            .to_hex()
    };
    assert_ne!(
        mark(&managed, OWNER),
        mark(&owner, OWNER),
        "the same subject, presented to the same service, under two issuers"
    );
    assert_eq!(mark(&owner, OWNER), OWNER_MARK_AT_OWNER);
    assert_eq!(
        mark(&owner, ELSEWHERE),
        OWNER_MARK_AT_ELSEWHERE,
        "the owner's issuer, whatever origin it is presented at"
    );
    let (_, marked) = owner
        .token_marked("backup.write", ELSEWHERE, false)
        .await
        .expect("a token");
    assert_eq!(marked.to_hex(), OWNER_MARK_AT_ELSEWHERE);
}

/// What the managed account keeps and what it is marked by do not move: the stored document is
/// these bytes for a fixed grant, with its identifier (drawn fresh for each grant) read out of it,
/// and the mark of a fixed subject at the managed origin is this digest. The backup binding record
/// compares the mark, so a mark that moved would read every managed host's backup as another
/// account's.
#[tokio::test]
async fn the_managed_stored_grant_document_and_account_mark_keep_their_bytes() {
    let _clock = CLOCK.lock().await;
    rewind();
    let stub = Arc::new(Stub::new());
    let store = Arc::new(MemoryStore::new());
    let managed = account(&stub, &store);
    managed
        .commit(
            issued_for("account-1", "a-refresh", &["openid", "backup.write"]),
            "a-nonce",
            || Some(()),
        )
        .await
        .expect("a sign-in");

    let bytes = store
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")
        .expect("a grant");
    let text = String::from_utf8(bytes.expose().to_vec()).expect("text");
    let document: serde_json::Value = serde_json::from_str(&text).expect("json");
    let grant_id = document["grantId"].as_str().expect("an identifier");
    assert_eq!(
        text.replacen(grant_id, "a-grant-id", 1),
        concat!(
            r#"{"grantId":"a-grant-id","revision":0,"issuer":"https://reach.kala.to/auth","#,
            r#""clientId":"kalareach-desktop","subject":"account-1","email":null,"name":null,"#,
            r#""nonce":"a-nonce","refreshToken":"a-refresh","accessToken":"a-refresh-access","#,
            r#""accessExpiresAtMs":1790251800000,"scopes":["openid","backup.write"]}"#
        )
    );
    assert_eq!(
        managed
            .mark(ACCOUNT_ORIGIN)
            .expect("a read")
            .expect("signed in")
            .to_hex(),
        MANAGED_MARK
    );
}
