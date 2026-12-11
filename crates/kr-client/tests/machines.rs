//! The account's list of computers: what the reader makes of the answers of a service that is not
//! trusted, and what it sends.
//!
//! The service's answers are read whole or refused whole: each case that reads a good answer sits
//! beside the refused answers that differ from it by one fault, so that removing a check fails a
//! case. The answers and the forms of the requests are the vector file's, which is the one place
//! where the contract's own vectors are brought to this suite.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kr_client::Shown;
use kr_client::error::{ClientError, Result};
use kr_client::services::account::{
    ACCOUNT_ORIGIN, AccountHttp, AccountIdentity, AccountService, AccountStatus, AccountToken,
    AccountUsage, AuthorisationGrant, Client, Exchanged, IssuedGrant, MACHINE_LIST_SCOPE,
    MACHINE_PUBLISH_SCOPE, MachineRemoval, ManagedAccountService, RECOVERY_BACKUP_SCOPES,
    REQUESTED_SCOPES, RefreshToken, Refreshed, SignedInAccount, StoredGrant,
};
use kr_client::services::machines::{
    ListingId, MAX_MACHINES, MachineList, MachineService, MachinesRead, ManagedMachineService,
    OfferedScopes, PUBLISH_DOMAIN, PUBLISH_METHOD, PublishRequest, PublishState,
};
use kr_client::services::relay::{ManagedRelayLeaseService, RelayRequestPayload};
use kr_client::services::{
    NullService, ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer, ServiceSigner,
};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::sign::{SigningTranscript, sign, verify};
use kr_crypto::store::{MemoryStore, SecretName, SecretStore};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::scalars::{
    AuthorisationKey, Digest256, EndpointKey, Nonce256, Signature64, TimestampMs, from_base64url,
    to_base64url,
};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};

/// The contract's vectors: the answers of each route as the service writes them, and the forms of
/// its requests.
const VECTORS: &str = include_str!("vectors/machines.json");

/// The test clock, in milliseconds.
const NOW_MS: u64 = 1_790_251_200_000;

fn clock_ms() -> u64 {
    NOW_MS
}

fn vectors() -> serde_json::Value {
    serde_json::from_str(VECTORS).expect("the vector file")
}

/// The text of a vector member.
fn text_of<'a>(value: &'a serde_json::Value, member: &str) -> &'a str {
    value[member]
        .as_str()
        .unwrap_or_else(|| panic!("the vector names {member}"))
}

/// The service's envelope around the text of a `data` member.
fn envelope(data: &str) -> String {
    format!(r#"{{"ok":true,"data":{data}}}"#)
}

/// The 32 bytes the vector file names by a word.
fn key_bytes(name: &str) -> [u8; 32] {
    match name {
        "one" => [1; 32],
        "two" => [2; 32],
        "three" => [3; 32],
        other => panic!("a key of the vector file: {other}"),
    }
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

fn token() -> AccountToken {
    AccountToken::new("the-access-token").expect("a token")
}

/// The authorisation header of a request that carries the token above.
fn bearer() -> Vec<(String, String)> {
    vec![(
        "authorization".to_owned(),
        "Bearer the-access-token".to_owned(),
    )]
}

/* ---- The stand-in service -------------------------------------------------------------------- */

/// One request as it was sent.
#[derive(Clone, Debug)]
struct Sent {
    method: &'static str,
    url: String,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

/// A service that records what it is sent and answers each request with the next answer it was
/// given, over both of the transports the library has for it.
#[derive(Debug, Default)]
struct Standin {
    answers: Mutex<VecDeque<ServiceHttpAnswer>>,
    sent: Mutex<Vec<Sent>>,
}

impl Standin {
    fn answering(answers: &[(u16, &str)]) -> Arc<Self> {
        let standin = Arc::new(Self::default());
        for (status, body) in answers {
            standin.push(*status, body);
        }
        standin
    }

    fn push(&self, status: u16, body: &str) {
        self.answers
            .lock()
            .expect("the answers")
            .push_back(ServiceHttpAnswer {
                status,
                body: body.as_bytes().to_vec(),
            });
    }

    fn take(
        &self,
        method: &'static str,
        url: &str,
        body: &[u8],
        headers: &[ServiceHeader<'_>],
    ) -> ServiceHttpAnswer {
        self.sent.lock().expect("the record").push(Sent {
            method,
            url: url.to_owned(),
            body: body.to_vec(),
            headers: headers
                .iter()
                .map(|header| (header.name.to_owned(), header.value.to_owned()))
                .collect(),
        });
        self.answers
            .lock()
            .expect("the answers")
            .pop_front()
            .expect("the stand-in has an answer for every request")
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().expect("the record").clone()
    }
}

impl ServiceHttp for Standin {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        let answer = self.take("POST", url, body, headers);
        Box::pin(async move { Ok(answer) })
    }

    fn get_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        let answer = self.take("GET", url, &[], headers);
        Box::pin(async move { Ok(answer) })
    }
}

impl AccountHttp for Standin {
    fn post_form<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        let answer = self.take("POST", url, body, &[]);
        Box::pin(async move { Ok(answer) })
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        let answer = self.take("GET", url, &[], headers);
        Box::pin(async move { Ok(answer) })
    }
}

/// A host's authorisation key, held the way a host holds it.
#[derive(Debug)]
struct Host {
    pair: AuthorisationKeyPair,
}

impl ServiceSigner for Host {
    fn signer(&self) -> ServiceRequestSigner {
        ServiceRequestSigner::Host
    }

    fn public_key(&self) -> AuthorisationKey {
        *self.pair.public()
    }

    fn sign(&self, message: &[u8]) -> Result<Signature64> {
        let transcript = SigningTranscript::from_canonical_bytes(
            ServiceRequestSigner::Host.domain(),
            message.to_vec(),
        )
        .expect("a domain-tagged transcript");
        Ok(sign(&self.pair, &transcript).expect("a signature"))
    }
}

fn service_over(standin: &Arc<Standin>) -> ManagedMachineService {
    let host = Arc::new(Host {
        pair: AuthorisationKeyPair::generate().expect("a key pair"),
    });
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    let relay = ManagedRelayLeaseService::new(
        origin,
        Arc::clone(standin) as Arc<dyn ServiceHttp>,
        host as Arc<dyn ServiceSigner>,
    );
    ManagedMachineService::new(Arc::new(relay))
}

/* ---- The list -------------------------------------------------------------------------------- */

/// Every list the vectors accept is read as the vector says, and every list they refuse is refused
/// whole: no row of it is read, and the refusal says the rule and none of what the answer held.
#[tokio::test]
async fn each_list_in_the_vectors_is_read_whole_or_refused_whole() {
    let vectors = vectors();
    for case in vectors["list"]["accepted"].as_array().expect("accepted") {
        let name = text_of(case, "name");
        let standin = Standin::answering(&[(200, &envelope(text_of(case, "data")))]);
        let list = service_over(&standin)
            .list(&token())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            list.read_at_ms,
            case["read_at_ms"].as_u64().expect("a time"),
            "{name}"
        );
        let rows = case["rows"].as_array().expect("rows");
        assert_eq!(list.machines.len(), rows.len(), "{name}");
        for (machine, row) in list.machines.iter().zip(rows) {
            assert_eq!(machine.listing_id.as_str(), text_of(row, "listing_id"));
            assert_eq!(
                machine.host_key.as_bytes(),
                &key_bytes(text_of(row, "host_key")),
                "{name}"
            );
            assert_eq!(
                machine.endpoint_id.as_bytes(),
                &key_bytes(text_of(row, "endpoint_id")),
                "{name}"
            );
            assert_eq!(machine.os, text_of(row, "os"), "{name}");
            assert_eq!(
                machine.listed_at_ms,
                row["listed_at_ms"].as_u64().expect("a time"),
                "{name}"
            );
        }
    }
    let held = [
        "AQEBAQEB",
        "AgICAgIC",
        "AwMDAwMD",
        "3f0c9f6e",
        "a1b2c3d4",
        "abcdefghijklmnopq",
        "linux",
        "macos",
    ];
    for case in vectors["list"]["refused"].as_array().expect("refused") {
        let name = text_of(case, "name");
        let standin = Standin::answering(&[(200, &envelope(text_of(case, "data")))]);
        let error = service_over(&standin).list(&token()).await.expect_err(name);
        let said = error.to_string();
        for text in held {
            assert!(!said.contains(text), "{name}: the refusal repeats {text}");
        }
    }
}

/// One row of a list, distinct from every other by its index.
fn row_text(index: usize) -> String {
    let key = to_base64url(&[u8::try_from(index).expect("a small index"); 32]);
    format!(
        r#"{{"listing_id":"{index:08x}-0000-4000-8000-000000000000","host_key":"{key}","endpoint_id":"{key}","os":"linux","listed_at_ms":{index}}}"#
    )
}

fn list_of(count: usize) -> String {
    let rows: Vec<String> = (1..=count).map(row_text).collect();
    format!(r#"{{"machines":[{}],"read_at_ms":1}}"#, rows.join(","))
}

/// The most entries an account keeps are read, and one more is not: the count is the bound, and
/// the answer that exceeds it gives no row.
#[tokio::test]
async fn a_list_of_the_most_entries_is_read_and_one_more_is_refused_whole() {
    assert_eq!(MAX_MACHINES, 32);
    let standin = Standin::answering(&[(200, &envelope(&list_of(MAX_MACHINES)))]);
    let list = service_over(&standin)
        .list(&token())
        .await
        .expect("the most entries");
    assert_eq!(list.machines.len(), MAX_MACHINES);

    let standin = Standin::answering(&[(200, &envelope(&list_of(MAX_MACHINES + 1)))]);
    service_over(&standin)
        .list(&token())
        .await
        .expect_err("one entry over the bound");
}

/// A list is a read of the service's route with the account's token as its one credential: no body,
/// no signature, no other header.
#[tokio::test]
async fn a_list_is_a_read_with_the_account_token_and_nothing_else() {
    let standin = Standin::answering(&[(200, &envelope(&list_of(0)))]);
    service_over(&standin).list(&token()).await.expect("a list");
    let sent = standin.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(sent[0].url, "https://reach.kala.to/api/machines");
    assert!(sent[0].body.is_empty());
    assert_eq!(sent[0].headers, bearer());
}

/// The service's own failure (its code `INTERNAL`) on any route is a transient fault that the caller
/// may repeat: a list is a read, a remove finishes whatever it began, and a publish writes the same
/// entry again. An answer that cannot be read is not this fault on a change: its outcome is unknown.
#[tokio::test]
async fn a_failure_of_the_service_on_a_route_is_a_fault_to_try_again() {
    let failure = r#"{"ok":false,"error":{"code":"INTERNAL","message":"It failed."}}"#;
    let one = Standin::answering(&[(200, &envelope(&list_of(1)))]);
    let listing = service_over(&one)
        .list(&token())
        .await
        .expect("a list")
        .machines[0]
        .listing_id
        .clone();
    let request = PublishRequest::new("acct-1", EndpointKey::from_bytes([2; 32]), "linux")
        .expect("a request");

    let standin = Standin::answering(&[(500, failure), (500, failure), (500, failure)]);
    let service = service_over(&standin);
    for error in [
        service.list(&token()).await.expect_err("a list"),
        service
            .remove(&token(), &listing)
            .await
            .expect_err("a remove"),
        service
            .publish(&token(), &request)
            .await
            .expect_err("a publish"),
    ] {
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable, "{error}");
    }
}

/* ---- The remove ------------------------------------------------------------------------------ */

/// A remove names the listing it was given and carries the account's token: no signature, no other
/// header. Its answer is an empty object, and one that says anything else is refused.
#[tokio::test]
async fn a_remove_names_the_listing_and_its_answer_is_an_empty_object() {
    let vectors = vectors();
    let two = vectors["list"]["accepted"]
        .as_array()
        .expect("accepted")
        .iter()
        .find(|case| text_of(case, "name") == "two computers")
        .expect("the vector of two computers");
    let standin = Standin::answering(&[(200, &envelope(text_of(two, "data")))]);
    let service = service_over(&standin);
    let listing = service.list(&token()).await.expect("a list").machines[0]
        .listing_id
        .clone();

    let remove = &vectors["remove_request"];
    for case in vectors["remove"]["accepted"].as_array().expect("accepted") {
        standin.push(200, &envelope(text_of(case, "data")));
        service
            .remove(&token(), &listing)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", text_of(case, "name")));
    }
    let sent = standin.sent();
    let request = sent.last().expect("a request");
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.url,
        format!("https://reach.kala.to{}", text_of(remove, "path"))
    );
    let body: serde_json::Value = serde_json::from_slice(&request.body).expect("a JSON body");
    assert_eq!(
        body, remove["body"],
        "the listing's identifier, and nothing"
    );
    assert_eq!(request.headers, bearer());

    for case in vectors["remove"]["refused"].as_array().expect("refused") {
        standin.push(200, &envelope(text_of(case, "data")));
        service
            .remove(&token(), &listing)
            .await
            .expect_err(text_of(case, "name"));
    }
}

/* ---- The envelope ---------------------------------------------------------------------------- */

/// A listing the service named, for a route that needs one.
async fn a_listing() -> ListingId {
    let standin = Standin::answering(&[(200, &envelope(&list_of(1)))]);
    service_over(&standin)
        .list(&token())
        .await
        .expect("a list")
        .machines[0]
        .listing_id
        .clone()
}

/// One call of the named route against `standin`, whatever its answer is.
async fn ask(route: &str, standin: &Arc<Standin>) -> Result<()> {
    let service = service_over(standin);
    match route {
        "list" => service.list(&token()).await.map(|_| ()),
        "publish" => {
            let request = PublishRequest::new("acct-1", EndpointKey::from_bytes([2; 32]), "linux")
                .expect("a request");
            service.publish(&token(), &request).await.map(|_| ())
        }
        "remove" => service.remove(&token(), &a_listing().await).await,
        other => panic!("a route of the vector file: {other}"),
    }
}

/// The frame of an envelope vector with the route's own good data in it.
fn framed(vector: &serde_json::Value, frame: &serde_json::Value, route: &str) -> String {
    text_of(frame, "frame").replace("%DATA%", text_of(&vector["data"], route))
}

/// The texts of the vectors' hostile words that an error never repeats.
fn held_words(vector: &serde_json::Value) -> Vec<String> {
    vector["held"]
        .as_array()
        .expect("held words")
        .iter()
        .map(|word| word.as_str().expect("a word").to_owned())
        .collect()
}

/// Every whole envelope the vectors accept is read, and every one they refuse is refused whole, on
/// each of the three routes: an unknown member, both outcomes or neither, a repeated member, a
/// success under another status and an envelope that is not one all give no data, and none of them
/// shows a word the service wrote.
#[tokio::test]
async fn each_envelope_in_the_vectors_is_read_whole_or_refused_whole_on_every_route() {
    let vectors = vectors();
    let envelopes = &vectors["envelopes"];
    let held = held_words(envelopes);
    let accepted = envelopes["accepted"].as_array().expect("accepted");
    let refused = envelopes["refused"].as_array().expect("refused");
    assert!(!accepted.is_empty() && refused.len() > 20, "the vectors");
    for route in ["list", "publish", "remove"] {
        for case in accepted {
            let name = text_of(case, "name");
            let status = u16::try_from(case["status"].as_u64().expect("a status")).expect("status");
            let standin = Standin::answering(&[(status, &framed(envelopes, case, route))]);
            ask(route, &standin)
                .await
                .unwrap_or_else(|error| panic!("{route}, {name}: {error}"));
        }
        for case in refused {
            let name = text_of(case, "name");
            let status = u16::try_from(case["status"].as_u64().expect("a status")).expect("status");
            let standin = Standin::answering(&[(status, &framed(envelopes, case, route))]);
            let error = ask(route, &standin)
                .await
                .expect_err(&format!("{route}, {name}"));
            let said = format!("{error} {error:?}");
            for word in &held {
                assert!(
                    !said.contains(word.as_str()),
                    "{route}, {name}: the error repeats {word}"
                );
            }
        }
    }
}

/// A refusal the service makes is an error of the class its code names, with the delay it named and
/// this library's own words: the service's message, and a code that the contract does not name,
/// reach no one.
#[tokio::test]
async fn a_refusal_the_service_makes_shows_none_of_its_words_and_keeps_its_codes_class() {
    let vectors = vectors();
    let envelopes = &vectors["envelopes"];
    let held = held_words(envelopes);
    let refusals = envelopes["refusals"].as_array().expect("refusals");
    // The frames the file holds are these and no others, so that none can leave the file unseen.
    let names: Vec<&str> = refusals.iter().map(|case| text_of(case, "name")).collect();
    assert_eq!(
        names,
        [
            "a sign-in that has to be renewed",
            "an account that may not do this",
            "a rate limit that names its delay",
            "a rate limit that names the largest delay",
            "a service that is not configured",
            "a service that cannot tell whether it did the request",
            "a service that cannot tell whether it did the request, under a client status",
            "a failure of the service",
            "a request the service does not read",
            "a code the contract does not name, under a failure status",
            "a code the contract does not name, under a client status",
        ],
        "the refusal frames of the vectors"
    );
    for route in ["list", "publish", "remove"] {
        // A frame may name another class and action for a publish and a remove than for a read.
        let on_a_change = route != "list";
        for case in refusals {
            let name = text_of(case, "name");
            let status = u16::try_from(case["status"].as_u64().expect("a status")).expect("status");
            let standin = Standin::answering(&[(status, &framed(envelopes, case, route))]);
            let error = ask(route, &standin)
                .await
                .expect_err(&format!("{route}, {name}"));
            let class = case["class_of_a_change"]
                .as_str()
                .filter(|_| on_a_change)
                .unwrap_or_else(|| text_of(case, "class"));
            assert_eq!(error.code().as_str(), class, "{route}, {name}");
            let action = case["action_of_a_change"]
                .as_str()
                .filter(|_| on_a_change)
                .or_else(|| case["action"].as_str());
            if let Some(action) = action {
                assert_eq!(
                    format!("{:?}", error.user_action()),
                    action,
                    "{route}, {name}: what a person does about it"
                );
            }
            assert_eq!(
                error.service_code(),
                case["service_code"].as_str(),
                "{route}, {name}: the code the contract names"
            );
            let delay = match &error {
                ClientError::Refused {
                    retry_after_seconds,
                    ..
                } => *retry_after_seconds,
                other => panic!("{route}, {name}: not a refusal of the service: {other}"),
            };
            assert_eq!(
                delay,
                case["retry_after_seconds"].as_u64(),
                "{route}, {name}"
            );
            let said = format!("{error} {error:?}");
            for word in &held {
                assert!(
                    !said.contains(word.as_str()),
                    "{route}, {name}: the error repeats {word}"
                );
            }
        }
    }
}

/* ---- What a refused answer is ---------------------------------------------------------------- */

/// A transport whose every exchange ends the way `code` says, as a real one does when it cannot
/// tell whether the service answered.
#[derive(Debug)]
struct Failing(ErrorCode);

impl Failing {
    fn failure<'a>(&self) -> ServiceFuture<'a, ServiceHttpAnswer> {
        let code = self.0;
        Box::pin(async move {
            Err(ClientError::refusal(
                code,
                Shown::said("the exchange ended with no answer"),
            ))
        })
    }
}

impl ServiceHttp for Failing {
    fn post_json<'a>(
        &'a self,
        _url: &'a str,
        _body: &'a [u8],
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.failure()
    }

    fn get_json<'a>(
        &'a self,
        _url: &'a str,
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.failure()
    }
}

impl AccountHttp for Failing {
    fn post_form<'a>(
        &'a self,
        _url: &'a str,
        _body: &'a [u8],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.failure()
    }

    fn get<'a>(
        &'a self,
        _url: &'a str,
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.failure()
    }
}

/// The routes over a transport that fails as `code` says.
fn service_over_failing(code: ErrorCode) -> ManagedMachineService {
    let host = Arc::new(Host {
        pair: AuthorisationKeyPair::generate().expect("a key pair"),
    });
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    ManagedMachineService::new(Arc::new(ManagedRelayLeaseService::new(
        origin,
        Arc::new(Failing(code)) as Arc<dyn ServiceHttp>,
        host as Arc<dyn ServiceSigner>,
    )))
}

/// A list the reader refuses, an envelope it refuses on the list, and a metadata document it
/// refuses are each the class of a service that is not available now: the read changed nothing, so
/// nothing is unknown. An answer to a publish or a remove that it refuses is an unknown outcome,
/// whatever status carried it: the service may have done the change and then answered with a status
/// of its own choosing.
#[tokio::test]
async fn a_refused_read_is_a_service_not_available_now_and_a_refused_change_is_unknown() {
    let vectors = vectors();
    let unavailable = ErrorCode::UpstreamUnavailable.as_str();
    let refused_lists = vectors["list"]["refused"].as_array().expect("refused");
    assert!(refused_lists.len() > 20, "the vectors");
    for case in refused_lists {
        let name = text_of(case, "name");
        let standin = Standin::answering(&[(200, &envelope(text_of(case, "data")))]);
        let error = ask_the_list(&standin).await.expect_err(name);
        assert_eq!(error.code().as_str(), unavailable, "{name}");
    }

    let envelopes = &vectors["envelopes"];
    for case in envelopes["refused"].as_array().expect("refused") {
        let name = text_of(case, "name");
        let status = u16::try_from(case["status"].as_u64().expect("a status")).expect("status");
        for route in ["list", "publish", "remove"] {
            let standin = Standin::answering(&[(status, &framed(envelopes, case, route))]);
            let error = ask(route, &standin).await.expect_err(name);
            let expected = if route == "list" {
                unavailable
            } else {
                ErrorCode::OutcomeUnknown.as_str()
            };
            assert_eq!(error.code().as_str(), expected, "{route}, {name}");
        }
    }

    for route in ["publish", "remove"] {
        for case in vectors[route]["refused"].as_array().expect("refused") {
            let name = text_of(case, "name");
            let standin = Standin::answering(&[(200, &envelope(text_of(case, "data")))]);
            let error = ask(route, &standin).await.expect_err(name);
            assert_eq!(
                error.code().as_str(),
                ErrorCode::OutcomeUnknown.as_str(),
                "{route}, {name}"
            );
        }
    }

    for case in vectors["scopes"]["refused"].as_array().expect("refused") {
        let name = text_of(case, "name");
        let error = OfferedScopes::from_metadata(text_of(case, "text").as_bytes()).expect_err(name);
        assert_eq!(error.code().as_str(), unavailable, "{name}");
    }
}

/// One read of the list against `standin`.
async fn ask_the_list(standin: &Arc<Standin>) -> Result<MachineList> {
    service_over(standin).list(&token()).await
}

/// A transport that ends a read with no answer leaves nothing undone: the list reports the service
/// as not available now, however the transport classed it, unless the transport sent nothing for
/// another reason. A publish and a remove keep the transport's unknown outcome, because the service
/// may have acted before the exchange ended.
#[tokio::test]
async fn a_transport_that_fails_on_the_list_is_a_service_not_available_now() {
    let request = PublishRequest::new("acct-1", EndpointKey::from_bytes([2; 32]), "linux")
        .expect("a request");
    let listing = a_listing().await;
    for (failure, list_class) in [
        (ErrorCode::OutcomeUnknown, ErrorCode::UpstreamUnavailable),
        (
            ErrorCode::UpstreamUnavailable,
            ErrorCode::UpstreamUnavailable,
        ),
        (ErrorCode::InvalidArgument, ErrorCode::InvalidArgument),
    ] {
        let service = service_over_failing(failure);
        let error = service.list(&token()).await.expect_err("a list");
        assert_eq!(error.code(), list_class, "the list over {failure}");
        let error = service
            .publish(&token(), &request)
            .await
            .expect_err("a publish");
        assert_eq!(error.code(), failure, "the publish over {failure}");
        let error = service
            .remove(&token(), &listing)
            .await
            .expect_err("a remove");
        assert_eq!(error.code(), failure, "the remove over {failure}");
    }
}

/// The faults that a count of members, a length or a set of characters alone does not catch are in
/// the vectors, and each is refused whole by the rule that is its own: a member renamed with the
/// count right (an index by the missing name would stop the program), an identifier of the right
/// length with its hyphens in the wrong places, and a key of the right length that ends in padding.
#[tokio::test]
async fn a_renamed_member_a_misplaced_hyphen_and_padding_at_the_right_length_are_refused() {
    let vectors = vectors();
    let refused = vectors["list"]["refused"].as_array().expect("refused");
    for (needle, least) in [
        ("with the right count of members", 4),
        ("a listing identifier of 36 ", 4),
        ("characters that ends in padding", 2),
    ] {
        let found: Vec<&serde_json::Value> = refused
            .iter()
            .filter(|case| text_of(case, "name").contains(needle))
            .collect();
        assert!(
            found.len() >= least,
            "{needle}: the vectors hold {} of them",
            found.len()
        );
        for case in found {
            let name = text_of(case, "name");
            let standin = Standin::answering(&[(200, &envelope(text_of(case, "data")))]);
            ask_the_list(&standin).await.expect_err(name);
        }
    }
    let renamed = vectors["publish"]["refused"]
        .as_array()
        .expect("refused")
        .iter()
        .find(|case| text_of(case, "name").contains("the right count of members"))
        .expect("a publish answer with a renamed member");
    let standin = Standin::answering(&[(200, &envelope(text_of(renamed, "data")))]);
    ask("publish", &standin)
        .await
        .expect_err("a publish answer with a renamed member");
}

/// A list of one row, whose `os` and `endpoint_id` are the ones a publish body names.
fn row_of_a_publish_body(body: &serde_json::Value) -> String {
    let row = serde_json::json!({
        "listing_id": "3f0c9f6e-4b1d-4c3a-9a57-0d2e8a6b7c11",
        "host_key": to_base64url(&[1; 32]),
        "endpoint_id": body["endpoint_id"],
        "os": body["os"],
        "listed_at_ms": 1,
    });
    serde_json::json!({ "machines": [row], "read_at_ms": 1 }).to_string()
}

/// What the reader refuses in a list, a publish body must be refused for as well, so that the
/// service never stores a row that makes the list unreadable: each refused publish body of the
/// vectors, put in a row of a list, is a list the reader refuses whole, and each accepted body is
/// one it reads. The client makes no request of a refused `os` either.
#[tokio::test]
async fn each_publish_body_the_service_must_refuse_is_a_row_the_reader_refuses() {
    let vectors = vectors();
    let section = &vectors["publish_request"];
    for (members, readable) in [("accepted_bodies", true), ("refused_bodies", false)] {
        let bodies = section[members].as_array().expect("bodies");
        assert!(bodies.len() >= 2, "{members}: the vectors");
        for case in bodies {
            let name = text_of(case, "name");
            let body = &case["json"];
            let standin = Standin::answering(&[(200, &envelope(&row_of_a_publish_body(body)))]);
            let read = ask_the_list(&standin).await;
            assert_eq!(
                read.is_ok(),
                readable,
                "{members}, {name}: as a row of a list"
            );
            let built = body["os"].as_str().is_some_and(|os| {
                PublishRequest::new(
                    text_of(body, "account_id"),
                    EndpointKey::from_bytes([2; 32]),
                    os,
                )
                .is_ok()
            });
            let os_is_read = body["os"].as_str().is_some()
                && ask_the_list(&Standin::answering(&[(
                    200,
                    &envelope(&row_of_a_publish_body(&serde_json::json!({
                        "endpoint_id": to_base64url(&[2; 32]),
                        "os": body["os"],
                    }))),
                )]))
                .await
                .is_ok();
            assert_eq!(
                built, os_is_read,
                "{members}, {name}: the client and the reader agree on the os"
            );
        }
    }
    assert!(
        text_of(section, "remedy").contains("end that sign-in on the account page"),
        "the vectors name the remedy"
    );
    assert!(
        text_of(section, "rule")
            .starts_with("What the reader refuses in a list, the service refuses"),
        "the vectors state the rule"
    );
}

/* ---- The publish ----------------------------------------------------------------------------- */

/// The request that one of the publish vectors holds the body of.
fn publish_request(case: &serde_json::Value) -> PublishRequest {
    let body = &case["json"];
    let endpoint: [u8; 32] = from_base64url(text_of(body, "endpoint_id"))
        .expect("a key text")
        .try_into()
        .expect("32 bytes");
    PublishRequest::new(
        text_of(body, "account_id"),
        EndpointKey::from_bytes(endpoint),
        text_of(body, "os"),
    )
    .expect("a request")
}

/// A publish is a signed relay request of the method the vectors name, whose body is the vector's
/// and whose digest is the service's for that body, and it carries the account's token beside
/// the credential. Each state the vectors accept is read, and every other answer is refused.
#[tokio::test]
async fn a_publish_is_signed_over_the_vectors_bytes_and_its_answer_is_one_of_three_states() {
    let vectors = vectors();
    let section = &vectors["publish_request"];
    assert_eq!(text_of(section, "method"), PUBLISH_METHOD);
    let cases = section["cases"].as_array().expect("the publish vectors");
    assert_eq!(cases.len(), 2, "the service's two vectors");

    let standin = Standin::answering(&[]);
    let service = service_over(&standin);
    for case in cases {
        assert_eq!(text_of(case, "domain"), PUBLISH_DOMAIN);
        standin.push(200, &envelope(r#"{"state":"listed"}"#));
        service
            .publish(&token(), &publish_request(case))
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", text_of(case, "id")));
    }
    let sent = standin.sent();
    assert_eq!(sent.len(), cases.len());
    for (case, request) in cases.iter().zip(&sent) {
        let id = text_of(case, "id");
        assert_eq!(request.method, "POST", "{id}");
        assert_eq!(
            request.url,
            format!("https://reach.kala.to{}", text_of(section, "path")),
            "{id}"
        );
        assert_eq!(request.headers, bearer(), "{id}");
        let signed: serde_json::Value = serde_json::from_slice(&request.body).expect("a JSON body");
        assert_eq!(
            signed["body"], case["json"],
            "{id}: the body, member for member"
        );
        assert_eq!(signed["signature"]["signer"], "host", "{id}");
        assert_eq!(
            signed["signature"]["payload"]["method"], PUBLISH_METHOD,
            "{id}"
        );
        assert_eq!(
            signed["signature"]["payload"]["body_digest"],
            to_base64url(&unhex(text_of(case, "sha256"))),
            "{id}: the service's digest for the body"
        );
    }

    let request = publish_request(&cases[0]);
    for answer in vectors["publish"]["accepted"].as_array().expect("accepted") {
        standin.push(200, &envelope(text_of(answer, "data")));
        let state = service
            .publish(&token(), &request)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", text_of(answer, "name")));
        let expected = match text_of(answer, "state") {
            "listed" => PublishState::Listed,
            "full" => PublishState::Full,
            "removed" => PublishState::Removed,
            other => panic!("a state of the vector file: {other}"),
        };
        assert_eq!(state, expected, "{}", text_of(answer, "name"));
    }

    for answer in vectors["publish"]["refused"].as_array().expect("refused") {
        let name = text_of(answer, "name");
        standin.push(200, &envelope(text_of(answer, "data")));
        let error = service.publish(&token(), &request).await.expect_err(name);
        assert_eq!(
            error.code(),
            ErrorCode::OutcomeUnknown,
            "{name}: the service may have carried the request out"
        );
    }
}

/// An entry names an account and a platform word, or it is not made.
#[test]
fn an_entry_to_publish_names_an_account_and_a_platform_word() {
    let endpoint = EndpointKey::from_bytes([2; 32]);
    assert!(PublishRequest::new("acct-1", endpoint, "linux").is_ok());
    assert!(PublishRequest::new("acct-1", endpoint, "a-z_0-9-abcdefgh").is_ok());
    for (account, os) in [
        ("", "linux"),
        ("acct-1", ""),
        ("acct-1", "Linux"),
        ("acct-1", "mac os"),
        ("acct-1", "abcdefghijklmnopq"),
        ("acct-1", "linux\n"),
    ] {
        assert!(
            PublishRequest::new(account, endpoint, os).is_err(),
            "{account:?} {os:?}"
        );
    }
}

/// The routes over a stand-in, and the key the host that signs for them holds.
fn service_with_its_host(standin: &Arc<Standin>) -> (ManagedMachineService, AuthorisationKey) {
    let pair = AuthorisationKeyPair::generate().expect("a key pair");
    let key = *pair.public();
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    let relay = ManagedRelayLeaseService::new(
        origin,
        Arc::clone(standin) as Arc<dyn ServiceHttp>,
        Arc::new(Host { pair }) as Arc<dyn ServiceSigner>,
    );
    (ManagedMachineService::new(Arc::new(relay)), key)
}

/// The signature that goes out with a publish verifies under the host's key over a credential that
/// holds the digest of the vector's own bytes: the bytes the service rebuilds are the bytes that
/// were signed, not only the digest member that names them. A credential rebuilt with any other
/// digest, method or origin does not verify.
#[tokio::test]
async fn the_signature_of_a_publish_verifies_over_the_digest_of_the_vectors_bytes() {
    let vectors = vectors();
    let cases = vectors["publish_request"]["cases"]
        .as_array()
        .expect("the publish vectors");
    assert_eq!(cases.len(), 2, "the service's two vectors");
    let origin = GatewayOrigin::new("https://reach.kala.to").expect("an origin");
    for case in cases {
        let id = text_of(case, "id");
        let standin = Standin::answering(&[(200, &envelope(r#"{"state":"listed"}"#))]);
        let (service, key) = service_with_its_host(&standin);
        service
            .publish(&token(), &publish_request(case))
            .await
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        let sent = standin.sent();
        let request = sent.last().expect("a request");
        let signed: serde_json::Value = serde_json::from_slice(&request.body).expect("a JSON body");
        let credential = &signed["signature"];
        assert_eq!(
            credential["public_key"],
            to_base64url(key.as_bytes()),
            "{id}: the credential names the host's key"
        );

        let digest = kr_cbor::sha256(&unhex(text_of(case, "signing_input_hex")));
        assert_eq!(
            credential["payload"]["body_digest"],
            to_base64url(&digest),
            "{id}: the digest member names the vector's bytes"
        );
        let nonce = from_base64url(credential["payload"]["nonce"].as_str().expect("a nonce"))
            .expect("base64url");
        let signed_at_ms: u64 = credential["payload"]["signed_at_ms"]
            .as_str()
            .expect("a time")
            .parse()
            .expect("a counter");
        let signature = from_base64url(credential["signature"].as_str().expect("a signature"))
            .expect("base64url");
        let signature =
            Signature64::from_bytes(<[u8; 64]>::try_from(signature.as_slice()).expect("64 bytes"));
        let covered = |digest: [u8; 32], method: &str, origin: GatewayOrigin| {
            let payload = RelayRequestPayload {
                body_digest: Digest256::from_bytes(digest),
                gateway_origin: origin,
                method: method.to_owned(),
                nonce: Nonce256::from_bytes(
                    <[u8; 32]>::try_from(nonce.as_slice()).expect("32 bytes"),
                ),
                signed_at_ms: TimestampMs::new(signed_at_ms),
            };
            SigningTranscript::from_canonical_bytes(
                ServiceRequestSigner::Host.domain(),
                payload
                    .signing_input(ServiceRequestSigner::Host)
                    .expect("canonical bytes"),
            )
            .expect("a domain-tagged transcript")
        };
        verify(
            &key,
            &covered(digest, PUBLISH_METHOD, origin.clone()),
            &signature,
        )
        .unwrap_or_else(|_| panic!("{id}: the credential verifies over the vector's digest"));
        assert!(
            verify(
                &key,
                &covered([0; 32], PUBLISH_METHOD, origin.clone()),
                &signature
            )
            .is_err(),
            "{id}: another digest does not verify"
        );
        assert!(
            verify(
                &key,
                &covered(digest, "machine.list", origin.clone()),
                &signature
            )
            .is_err(),
            "{id}: another method does not verify"
        );
        assert!(
            verify(
                &key,
                &covered(
                    digest,
                    PUBLISH_METHOD,
                    GatewayOrigin::new("https://other.example").expect("an origin")
                ),
                &signature
            )
            .is_err(),
            "{id}: another origin does not verify"
        );
    }
}

/* ---- The scopes a service offers ------------------------------------------------------------- */

/// Every metadata document the vectors accept offers the scopes the vector says, and every one
/// they refuse is refused whole.
#[test]
fn each_metadata_document_in_the_vectors_is_read_whole_or_refused_whole() {
    let vectors = vectors();
    for case in vectors["scopes"]["accepted"].as_array().expect("accepted") {
        let name = text_of(case, "name");
        let offered = OfferedScopes::from_metadata(text_of(case, "text").as_bytes())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        for scope in case["scopes"].as_array().expect("scopes") {
            assert!(offered.offers(scope.as_str().expect("a scope")), "{name}");
        }
        assert!(!offered.offers("machine.remove"), "{name}");
    }
    for case in vectors["scopes"]["refused"].as_array().expect("refused") {
        assert!(
            OfferedScopes::from_metadata(text_of(case, "text").as_bytes()).is_err(),
            "{}",
            text_of(case, "name")
        );
    }
}

fn metadata_naming(scopes: &[String]) -> String {
    serde_json::json!({ "scopes_supported": scopes }).to_string()
}

/// The list of offered scopes and each scope in it have a bound, and the bound is the largest
/// count and length that is read.
#[test]
fn the_scopes_a_service_offers_are_bounded() {
    let scopes: Vec<String> = (0..64).map(|number| format!("scope.{number}")).collect();
    assert!(OfferedScopes::from_metadata(metadata_naming(&scopes).as_bytes()).is_ok());
    let scopes: Vec<String> = (0..65).map(|number| format!("scope.{number}")).collect();
    assert!(OfferedScopes::from_metadata(metadata_naming(&scopes).as_bytes()).is_err());

    let longest = "s".repeat(64);
    assert!(OfferedScopes::from_metadata(metadata_naming(&[longest]).as_bytes()).is_ok());
    let over = "s".repeat(65);
    assert!(OfferedScopes::from_metadata(metadata_naming(&[over]).as_bytes()).is_err());
    for edge in ["!", "~"] {
        let one = edge.to_owned();
        assert!(OfferedScopes::from_metadata(metadata_naming(&[one]).as_bytes()).is_ok());
    }
    for outside in ["\u{7f}", " ", "\u{20ac}"] {
        let one = outside.to_owned();
        assert!(OfferedScopes::from_metadata(metadata_naming(&[one]).as_bytes()).is_err());
    }
}

/// The offered list is read by a plain GET of the service's own metadata address, with no header
/// and no credential, and only an answer of 200 is read.
#[tokio::test]
async fn the_offered_scopes_are_read_by_a_get_with_no_header() {
    let vectors = vectors();
    let accepted = &vectors["scopes"]["accepted"][0];
    let standin = Standin::answering(&[(200, text_of(accepted, "text"))]);
    let service = ManagedAccountService::new(Arc::clone(&standin) as Arc<dyn AccountHttp>);
    let offered = service.offered_scopes().await.expect("the offered scopes");
    assert!(offered.offers(MACHINE_LIST_SCOPE));
    assert!(offered.offers(MACHINE_PUBLISH_SCOPE));
    let sent = standin.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(
        sent[0].url,
        format!("{ACCOUNT_ORIGIN}/auth/.well-known/oauth-authorization-server")
    );
    assert!(sent[0].headers.is_empty());

    for (status, body) in [
        (404, text_of(accepted, "text")),
        (503, text_of(accepted, "text")),
        (200, "{}"),
        (200, "not json"),
    ] {
        let standin = Standin::answering(&[(status, body)]);
        let service = ManagedAccountService::new(Arc::clone(&standin) as Arc<dyn AccountHttp>);
        service
            .offered_scopes()
            .await
            .expect_err("an answer that is not the document");
    }
}

/* ---- The reader of a sign-in ----------------------------------------------------------------- */

/// A sign-in that holds `scopes`, as the account of a device that asked for them.
async fn signed_in(scopes: &[&str], refresh: &str) -> Arc<SignedInAccount> {
    let account = Arc::new(
        SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    );
    keep(&account, scopes, refresh).await;
    account
}

async fn keep(account: &SignedInAccount, scopes: &[&str], refresh: &str) {
    let issued = IssuedGrant {
        access_token: AccountToken::new(format!("{refresh}-access")).expect("a token"),
        expires_in_seconds: 600,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        subject: "account-1".to_owned(),
        client: Client::Desktop,
    };
    account
        .commit(issued, "a-nonce", || Some(()))
        .await
        .expect("a sign-in");
}

/// What a read of the service's metadata gave when the service offers `scopes`.
fn offering(scopes: &[&str]) -> Result<OfferedScopes> {
    let scopes: Vec<String> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    Ok(OfferedScopes::from_metadata(metadata_naming(&scopes).as_bytes()).expect("a document"))
}

fn generation_of(account: &SignedInAccount) -> String {
    match account.status().expect("a status") {
        AccountStatus::SignedIn { generation, .. } => generation,
        other => panic!("signed in: {other:?}"),
    }
}

/// The reader gives the rows of a sign-in that may list, read with the token the sign-in holds for
/// the list scope, and the generation of that sign-in.
#[tokio::test]
async fn the_reader_gives_the_rows_with_the_generation_of_the_sign_in() {
    let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let standin = Standin::answering(&[(200, &envelope(&list_of(2)))]);
    let read = account
        .machines(&service_over(&standin), offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    let MachinesRead::Listed(listed) = read else {
        panic!("a list: {read:?}");
    };
    assert_eq!(listed.list.machines.len(), 2);
    assert_eq!(listed.generation, generation_of(&account));
    let sent = standin.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].headers,
        [(
            "authorization".to_owned(),
            "Bearer grant-a-access".to_owned()
        )]
    );

    keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
    assert_ne!(
        generation_of(&account),
        listed.generation,
        "a later sign-in is another generation"
    );
}

/// A sign-in that was not granted the scope, and a service that does not offer it, each answer by
/// name and send nothing; a signed-out device is an error; and a list that is refused is an error
/// with no row.
#[tokio::test]
async fn the_reader_names_a_missing_scope_and_an_unoffered_one_and_sends_nothing() {
    let standin = Standin::answering(&[]);
    let service = service_over(&standin);

    let without = signed_in(&["openid"], "grant-a").await;
    let read = without
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    assert_eq!(read, MachinesRead::NoScope);

    let with = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let read = with
        .machines(&service, offering(&["openid"]))
        .await
        .expect("a read");
    assert_eq!(read, MachinesRead::NotOffered);
    let read = without
        .machines(&service, offering(&["openid"]))
        .await
        .expect("a read");
    assert_eq!(
        read,
        MachinesRead::NotOffered,
        "a service that does not offer the scope is answered before a sign-in that lacks it"
    );
    assert!(standin.sent().is_empty(), "no request went out");

    let account = Arc::new(
        SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    );
    account
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect_err("no account is signed in");

    standin.push(200, &envelope(r#"{"machines":[],"read_at_ms":1,"more":1}"#));
    with.machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect_err("a refused list");
}

/// A read of the service's metadata that failed is a failure of the call, for a sign-in that may
/// list and for one that may not, and it is never answered as a service that does not offer the
/// scope: the person is told to try again, and the next call with a good read lists.
#[tokio::test]
async fn a_failed_read_of_the_offered_scopes_is_a_failure_and_not_an_unoffered_scope() {
    let standin = Standin::answering(&[]);
    let service = service_over(&standin);
    let with = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let without = signed_in(&["openid"], "grant-a").await;
    for account in [&with, &without] {
        for (status, body) in [(503, ""), (404, ""), (200, "not json")] {
            let metadata = Standin::answering(&[(status, body)]);
            let failed = ManagedAccountService::new(Arc::clone(&metadata) as Arc<dyn AccountHttp>)
                .offered_scopes()
                .await;
            let read = account.machines(&service, failed).await;
            assert!(
                read.is_err(),
                "{status}: a failed read is no answer about the scope: {read:?}"
            );
        }
    }
    assert!(standin.sent().is_empty(), "no request went out");

    standin.push(200, &envelope(&list_of(1)));
    let read = with
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    assert!(matches!(read, MachinesRead::Listed(_)), "{read:?}");
}

/// A transport that fails on the read of the service's metadata is the class of a service that is
/// not available now when it could not tell whether the service answered, as it is for the list:
/// a read changes nothing, so nothing of it is unknown. Any other class stays what it was.
#[tokio::test]
async fn a_transport_that_fails_on_the_metadata_read_is_a_service_not_available_now() {
    for (failure, expected) in [
        (ErrorCode::OutcomeUnknown, ErrorCode::UpstreamUnavailable),
        (
            ErrorCode::UpstreamUnavailable,
            ErrorCode::UpstreamUnavailable,
        ),
        (ErrorCode::InvalidArgument, ErrorCode::InvalidArgument),
    ] {
        let service =
            ManagedAccountService::new(Arc::new(Failing(failure)) as Arc<dyn AccountHttp>);
        let error = service
            .offered_scopes()
            .await
            .expect_err("a transport that failed");
        assert_eq!(error.code(), expected, "{failure:?}");
    }
}

/// A service that replaces the sign-in while its list is out.
#[derive(Debug)]
struct Replacing {
    account: Arc<SignedInAccount>,
}

impl MachineService for Replacing {
    fn list<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, MachineList> {
        Box::pin(async move {
            keep(&self.account, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
            Ok(MachineList {
                machines: Vec::new(),
                read_at_ms: 1,
            })
        })
    }

    fn publish<'a>(
        &'a self,
        _access: &'a AccountToken,
        _request: &'a PublishRequest,
    ) -> ServiceFuture<'a, PublishState> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a publish")) })
    }

    fn remove<'a>(
        &'a self,
        _access: &'a AccountToken,
        _listing: &'a ListingId,
    ) -> ServiceFuture<'a, ()> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a remove")) })
    }
}

/// The generation a list carries is the one of the sign-in whose token read it, taken with the
/// token: a sign-in that replaces it while the list is out leaves the list tagged with the sign-in
/// that asked, so that a caller that gives this generation with an act on a row can refuse the act
/// when the sign-in is no longer the one that read the list.
#[tokio::test]
async fn the_generation_is_the_one_of_the_sign_in_that_asked() {
    let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let before = generation_of(&account);
    let service = Replacing {
        account: Arc::clone(&account),
    };
    let read = account
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    let MachinesRead::Listed(listed) = read else {
        panic!("a list: {read:?}");
    };
    assert_eq!(listed.generation, before);
    assert_ne!(generation_of(&account), before, "the sign-in was replaced");
}

/// A store that, once armed, puts another sign-in in the place of the stored one right after a
/// number of reads of the session item.
struct SwappingStore {
    inner: MemoryStore,
    swap: Mutex<Option<(usize, Vec<u8>)>>,
}

impl SwappingStore {
    fn new() -> Self {
        Self {
            inner: MemoryStore::new(),
            swap: Mutex::new(None),
        }
    }

    /// Puts `replacement` in the session item once it has been read `reads` more times (1 or more).
    fn arm(&self, reads: usize, replacement: Vec<u8>) {
        *self.swap.lock().expect("the swap") = Some((reads, replacement));
    }
}

impl SecretStore for SwappingStore {
    fn set(&self, name: &SecretName, secret: &[u8]) -> kr_crypto::Result<()> {
        self.inner.set(name, secret)
    }

    fn get(&self, name: &SecretName) -> kr_crypto::Result<Option<kr_crypto::secret::SecretVec>> {
        let read = self.inner.get(name);
        if name.as_str().ends_with("account/session") {
            let mut swap = self.swap.lock().expect("the swap");
            if let Some((left, bytes)) = swap.as_mut() {
                *left -= 1;
                if *left == 0 {
                    let bytes = std::mem::take(bytes);
                    *swap = None;
                    self.inner.set(name, &bytes)?;
                }
            }
        }
        read
    }

    fn delete(&self, name: &SecretName) -> kr_crypto::Result<()> {
        self.inner.delete(name)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

fn account_over(store: Arc<dyn SecretStore>) -> Arc<SignedInAccount> {
    Arc::new(
        SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            store,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    )
}

/// A sign-in whose access token has the text `access`, whatever its refresh token.
async fn keep_as(account: &SignedInAccount, scopes: &[&str], refresh: &str, access: &str) {
    let issued = IssuedGrant {
        access_token: AccountToken::new(access).expect("a token"),
        expires_in_seconds: 600,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        subject: "account-1".to_owned(),
        client: Client::Desktop,
    };
    account
        .commit(issued, "a-nonce", || Some(()))
        .await
        .expect("a sign-in");
}

/// The generation of a list is the one of the grant that the token came from, whatever sign-in the
/// store holds a moment later, and also when that sign-in's access token has the same text: the
/// token and the generation are one read of the grant. The store here hands over the replacement
/// right after the two reads that the call itself makes, so a third read of the grant, which
/// knows the grant by its token's text, would find the replacement and take its generation.
#[tokio::test]
async fn the_generation_is_taken_with_the_token_and_not_found_by_the_tokens_text() {
    let other = Arc::new(MemoryStore::new());
    let replacing = account_over(Arc::clone(&other) as Arc<dyn SecretStore>);
    keep_as(
        &replacing,
        &["openid", MACHINE_LIST_SCOPE],
        "grant-b",
        "grant-a-access",
    )
    .await;
    let replacement = other
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")
        .expect("a stored sign-in")
        .expose()
        .to_vec();

    let store = Arc::new(SwappingStore::new());
    let account = account_over(Arc::clone(&store) as Arc<dyn SecretStore>);
    keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let before = generation_of(&account);

    store.arm(2, replacement);
    let standin = Standin::answering(&[(200, &envelope(&list_of(1)))]);
    let read = account
        .machines(&service_over(&standin), offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    let MachinesRead::Listed(listed) = read else {
        panic!("a list: {read:?}");
    };
    assert_eq!(
        standin.sent()[0].headers,
        [(
            "authorization".to_owned(),
            "Bearer grant-a-access".to_owned()
        )],
        "the token of the sign-in that asked"
    );
    assert_eq!(
        listed.generation, before,
        "the generation of the grant the token came from"
    );
    assert_ne!(
        generation_of(&account),
        before,
        "the store held the other sign-in by then"
    );
}

/// The stored form of a sign-in whose access token has the text `access`, as the store of another
/// device holds it, to be put in the place of the stored sign-in.
async fn stored_sign_in(scopes: &[&str], refresh: &str, access: &str) -> Vec<u8> {
    let other = Arc::new(MemoryStore::new());
    let account = account_over(Arc::clone(&other) as Arc<dyn SecretStore>);
    keep_as(&account, scopes, refresh, access).await;
    other
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")
        .expect("a stored sign-in")
        .expose()
        .to_vec()
}

/// The token and the generation of a list are of the one grant that the hold of the account found,
/// when another sign-in has replaced the stored one after the call looked at it first and before
/// it took the token, whether or not the other sign-in's access token has the same text. The list
/// is read with the token of the grant that was found, and it is tagged with that grant's
/// generation and not the generation of the grant that was looked at first.
#[tokio::test]
async fn the_token_and_the_generation_are_of_the_grant_found_when_the_token_is_taken() {
    for access in ["grant-b-access", "grant-a-access"] {
        let replacement = stored_sign_in(&["openid", MACHINE_LIST_SCOPE], "grant-b", access).await;
        let store = Arc::new(SwappingStore::new());
        let account = account_over(Arc::clone(&store) as Arc<dyn SecretStore>);
        keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let before = generation_of(&account);

        // The call reads the grant once to see that it carries the scope: the other sign-in is in
        // the store from the next read, which is the one that the hold makes.
        store.arm(1, replacement);
        let standin = Standin::answering(&[(200, &envelope(&list_of(1)))]);
        let read = account
            .machines(&service_over(&standin), offering(&[MACHINE_LIST_SCOPE]))
            .await
            .expect("a read");
        let MachinesRead::Listed(listed) = read else {
            panic!("{access}: a list: {read:?}");
        };
        let sent = standin.sent();
        assert_eq!(sent.len(), 1, "{access}");
        assert_eq!(
            sent[0].headers,
            [("authorization".to_owned(), format!("Bearer {access}"))],
            "{access}: the token of the grant that the hold found"
        );
        let now = generation_of(&account);
        assert_ne!(now, before, "{access}: the store held the other sign-in");
        assert_eq!(
            listed.generation, now,
            "{access}: the generation of the grant that the token came from"
        );
    }
}

/// What the refresh of an account service answers in a case.
#[derive(Debug)]
enum Refresh {
    /// New tokens that carry exactly these scopes.
    Rotates(&'static [&'static str]),
    /// The service says the grant is gone.
    Ends,
    /// The service cannot be asked.
    Fails,
}

/// An account service that answers each refresh the same way and counts the refreshes. Nothing
/// else of an account service is asked in the cases that use it.
#[derive(Debug)]
struct Refreshing {
    answer: Refresh,
    refreshes: AtomicUsize,
}

impl Refreshing {
    fn new(answer: Refresh) -> Arc<Self> {
        Arc::new(Self {
            answer,
            refreshes: AtomicUsize::new(0),
        })
    }

    fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }
}

impl AccountService for Refreshing {
    fn exchange<'a>(&'a self, _grant: &'a AuthorisationGrant) -> ServiceFuture<'a, Exchanged> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("an exchange")) })
    }

    fn refresh<'a>(&'a self, _stored: &'a StoredGrant) -> ServiceFuture<'a, Refreshed> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            match &self.answer {
                Refresh::Rotates(scopes) => Ok(Refreshed::Rotated(IssuedGrant {
                    access_token: AccountToken::new("rotated-access").expect("a token"),
                    expires_in_seconds: 600,
                    refresh_token: RefreshToken::new("rotated-refresh").expect("a token"),
                    scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
                    subject: "account-1".to_owned(),
                    client: Client::Desktop,
                })),
                Refresh::Ends => Ok(Refreshed::Ended),
                Refresh::Fails => Err(ClientError::Host(ProtocolError::new(
                    ErrorCode::UpstreamUnavailable,
                    "the service cannot be reached".to_owned(),
                ))),
            }
        })
    }

    fn revoke<'a>(&'a self, _refresh: &'a RefreshToken, _client: Client) -> ServiceFuture<'a, ()> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a revocation")) })
    }

    fn identity<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountIdentity> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("an identity")) })
    }

    fn usage<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountUsage> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a usage read")) })
    }
}

/// An account whose refreshes go to `service`, and whose store is empty.
fn account_refreshed_by(service: &Arc<Refreshing>) -> Arc<SignedInAccount> {
    Arc::new(
        SignedInAccount::new(
            Arc::clone(service) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        )
        .with_clock(clock_ms),
    )
}

/// A sign-in whose access token is at its end, so that the next token it gives is a refresh's.
async fn keep_expired(account: &SignedInAccount, scopes: &[&str], refresh: &str) {
    let issued = IssuedGrant {
        access_token: AccountToken::new(format!("{refresh}-access")).expect("a token"),
        expires_in_seconds: 0,
        refresh_token: RefreshToken::new(refresh).expect("a token"),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        subject: "account-1".to_owned(),
        client: Client::Desktop,
    };
    account
        .commit(issued, "a-nonce", || Some(()))
        .await
        .expect("a sign-in");
}

/// A refresh that takes the list scope away from the grant is answered as the sign-in lacking the
/// scope, the answer that a sign-in without it gets at once, and no request goes out with the token
/// of a grant that lacks it. The grant stays as the service issued it, so the next read answers
/// the same without asking the service again. A refresh that ends the grant and one that cannot be
/// made are errors of their own and are never that answer.
#[tokio::test]
async fn a_refresh_that_takes_the_list_scope_away_is_no_scope_and_sends_nothing() {
    let standin = Standin::answering(&[(200, &envelope(&list_of(1)))]);
    let service = service_over(&standin);

    let narrowing = Refreshing::new(Refresh::Rotates(&["openid"]));
    let account = account_refreshed_by(&narrowing);
    keep_expired(&account, &["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let read = account
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    assert_eq!(read, MachinesRead::NoScope);
    assert_eq!(narrowing.refreshes(), 1, "the token was at its end");
    assert!(
        standin.sent().is_empty(),
        "no request went out with a token that lacks the scope"
    );

    match account.status().expect("a status") {
        AccountStatus::SignedIn { scopes, .. } => {
            assert_eq!(scopes, ["openid"], "the grant is kept as it was issued");
        }
        other => panic!("signed in: {other:?}"),
    }
    let read = account
        .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
        .await
        .expect("a read");
    assert_eq!(read, MachinesRead::NoScope);
    assert_eq!(narrowing.refreshes(), 1, "the kept grant answers by itself");
    assert!(
        standin.sent().is_empty(),
        "nothing went out for the second read"
    );

    for (answer, code) in [
        (Refresh::Ends, ErrorCode::PermissionDenied),
        (Refresh::Fails, ErrorCode::UpstreamUnavailable),
    ] {
        let refusing = Refreshing::new(answer);
        let account = account_refreshed_by(&refusing);
        keep_expired(&account, &["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let error = account
            .machines(&service, offering(&[MACHINE_LIST_SCOPE]))
            .await
            .expect_err("a refresh that gave no grant is an error");
        assert_eq!(error.code(), code, "{:?}", refusing.answer);
        assert_eq!(refusing.refreshes(), 1, "{:?}", refusing.answer);
    }
    assert!(standin.sent().is_empty(), "no request went out at all");
}

/* ---- The remove of a listed computer --------------------------------------------------------- */

/// A remove for the generation of a sign-in that is no longer the one that holds the account sends
/// nothing and says the account changed: neither the generation of the sign-in that was replaced
/// nor a text that names no sign-in reaches the service.
#[tokio::test]
async fn a_remove_for_another_generation_sends_nothing_and_says_the_account_changed() {
    let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let before = generation_of(&account);
    let listing = a_listing().await;
    let standin = Standin::answering(&[]);
    let service = service_over(&standin);

    keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
    assert_ne!(generation_of(&account), before, "the sign-in was replaced");
    for listed_with in [before.as_str(), ""] {
        let answer = account
            .remove_machine(&service, &listing, listed_with)
            .await
            .expect("an answer");
        assert_eq!(answer, MachineRemoval::AccountChanged, "{listed_with:?}");
    }
    assert!(
        standin.sent().is_empty(),
        "no request left for a generation that is not the sign-in's"
    );
}

/// A remove for the generation of the sign-in that holds the account sends one request, with that
/// sign-in's own token and the listing it was given, and nothing else.
#[tokio::test]
async fn a_remove_for_the_sign_ins_generation_sends_one_request_with_its_token() {
    let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let generation = generation_of(&account);
    let listing = a_listing().await;
    let standin = Standin::answering(&[(200, &envelope("{}"))]);
    let answer = account
        .remove_machine(&service_over(&standin), &listing, &generation)
        .await
        .expect("an answer");
    assert_eq!(answer, MachineRemoval::Removed);
    let sent = standin.sent();
    assert_eq!(sent.len(), 1, "one request");
    assert_eq!(sent[0].method, "POST");
    assert!(
        sent[0].url.ends_with("/api/machines/remove"),
        "{}",
        sent[0].url
    );
    assert_eq!(
        sent[0].headers,
        [(
            "authorization".to_owned(),
            "Bearer grant-a-access".to_owned()
        )]
    );
    let body = String::from_utf8(sent[0].body.clone()).expect("a text body");
    assert!(body.contains(listing.as_str()), "the listing's identifier");
}

/// A sign-in that has no scope for the list, and a remove the service could not take, are errors
/// and not answers: nothing says the entry is gone.
#[tokio::test]
async fn a_remove_without_the_scope_or_that_fails_is_an_error() {
    let listing = a_listing().await;
    let without = signed_in(&["openid"], "grant-a").await;
    let standin = Standin::answering(&[]);
    let generation = generation_of(&without);
    without
        .remove_machine(&service_over(&standin), &listing, &generation)
        .await
        .expect_err("a sign-in without the scope");
    assert!(standin.sent().is_empty(), "nothing sent without the scope");

    let with = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let generation = generation_of(&with);
    let failure = r#"{"ok":false,"error":{"code":"INTERNAL","message":"It failed."}}"#;
    let standin = Standin::answering(&[(500, failure)]);
    let error = with
        .remove_machine(&service_over(&standin), &listing, &generation)
        .await
        .expect_err("a remove the service could not take");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable, "{error}");
    assert_eq!(standin.sent().len(), 1);
}

/// A service that replaces the sign-in while its remove is out, and keeps the token it was sent.
#[derive(Debug)]
struct ReplacingOnRemove {
    account: Arc<SignedInAccount>,
    tokens: Mutex<Vec<String>>,
}

impl MachineService for ReplacingOnRemove {
    fn list<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, MachineList> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a list")) })
    }

    fn publish<'a>(
        &'a self,
        _access: &'a AccountToken,
        _request: &'a PublishRequest,
    ) -> ServiceFuture<'a, PublishState> {
        Box::pin(async { Err(ClientError::ServiceNotConfigured("a publish")) })
    }

    fn remove<'a>(
        &'a self,
        access: &'a AccountToken,
        _listing: &'a ListingId,
    ) -> ServiceFuture<'a, ()> {
        Box::pin(async move {
            self.tokens
                .lock()
                .expect("the tokens")
                .push(access.expose().to_owned());
            keep(&self.account, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
            Ok(())
        })
    }
}

/// A sign-in that replaces this one while the remove is out, after the token was given and the
/// remove went to the service, changes nothing of what the service was sent: the token of the
/// sign-in whose generation was checked. (The next case replaces the sign-in at the hold.)
#[tokio::test]
async fn a_sign_in_replaced_while_the_remove_is_out_leaves_the_token_it_was_sent_with() {
    let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let before = generation_of(&account);
    let listing = a_listing().await;
    let service = ReplacingOnRemove {
        account: Arc::clone(&account),
        tokens: Mutex::new(Vec::new()),
    };
    let answer = account
        .remove_machine(&service, &listing, &before)
        .await
        .expect("an answer");
    assert_eq!(answer, MachineRemoval::Removed);
    assert_eq!(
        *service.tokens.lock().expect("the tokens"),
        ["grant-a-access"],
        "the token of the sign-in that was checked"
    );
    assert_ne!(generation_of(&account), before, "the sign-in was replaced");
}

/// A sign-in that replaces this one at the hold, right after the one read of the grant that gave
/// the token and the generation, is not the one the remove goes out as: the generation that was
/// checked is the first sign-in's, so the remove is sent, and it is sent with the first sign-in's
/// token. The store here hands over the replacement right after that read, so a second read of the
/// grant after the hold, for the token or for the generation, would find the replacement: it would
/// send the new token, or answer that the account changed.
#[tokio::test]
async fn a_sign_in_replaced_at_the_hold_is_not_the_one_the_remove_goes_out_as() {
    let other = Arc::new(MemoryStore::new());
    let replacing = account_over(Arc::clone(&other) as Arc<dyn SecretStore>);
    keep(&replacing, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
    let replacement = other
        .get(&SecretName::new("account/session").expect("a name"))
        .expect("a read")
        .expect("a stored sign-in")
        .expose()
        .to_vec();

    let store = Arc::new(SwappingStore::new());
    let account = account_over(Arc::clone(&store) as Arc<dyn SecretStore>);
    keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-a").await;
    let before = generation_of(&account);
    let listing = a_listing().await;

    store.arm(1, replacement);
    let standin = Standin::answering(&[(200, &envelope("{}"))]);
    let answer = account
        .remove_machine(&service_over(&standin), &listing, &before)
        .await
        .expect("an answer");
    assert_eq!(
        answer,
        MachineRemoval::Removed,
        "the generation that was checked is the first sign-in's"
    );
    let sent = standin.sent();
    assert_eq!(sent.len(), 1, "one request");
    assert_eq!(
        sent[0].headers,
        [(
            "authorization".to_owned(),
            "Bearer grant-a-access".to_owned()
        )],
        "the token of the sign-in that was checked, not the replacement's"
    );
    assert_ne!(
        generation_of(&account),
        before,
        "the store held the other sign-in by then"
    );
}

/* ---- The scopes ------------------------------------------------------------------------------ */

/// No sign-in of the applications or of recovery asks for a machine scope: they join a request only
/// where a caller names them and the service offers them, and no list in this library holds one.
#[test]
fn no_request_list_holds_a_machine_scope() {
    assert_eq!(MACHINE_PUBLISH_SCOPE, "machine.publish");
    assert_eq!(MACHINE_LIST_SCOPE, "machine.list");
    for scope in [MACHINE_PUBLISH_SCOPE, MACHINE_LIST_SCOPE] {
        assert!(!REQUESTED_SCOPES.contains(&scope), "{scope}");
        assert!(!RECOVERY_BACKUP_SCOPES.contains(&scope), "{scope}");
    }
}
