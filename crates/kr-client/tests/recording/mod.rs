//! What a recording of a local Worker's answers is made of, shared by the suites that hold a
//! stand-in to one: the transport that keeps every answer, the one that gives them back, the
//! journal of what the clients decoded, and the shapes the stand-in is compared by.
//!
//! The keys the scripts sign with are public test keys. The helper makes each from the SHA-256 of a
//! string that is written out below, `kr-service-script/<script>/<label>/<purpose>`, so anyone can
//! derive every seed; the purpose in the string keeps the four purposes apart and gives no secrecy.
//! They are for disposable local test deployments only, and may stand in the tree because they
//! protect nothing. A recording needs a deployment whose state is fresh, which nothing here
//! ensures. The authority and settings requests need no account; the other recorders read the
//! tokens they are given and make none. That the tree holds no seed bytes is not the reason.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use kr_client::error::ClientError;
use kr_client::services::{
    ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer, ServiceSigner,
};
use kr_crypto::keys::{AuthorisationKeyPair, DeviceKeys};
use kr_crypto::sign::{SigningTranscript, sign};
use kr_crypto::store::{MemoryStore, SecretName, SecretStore, load_device_keys};
use kr_protocol::pairing::KeyPurpose;
use kr_protocol::scalars::{AuthorisationKey, Signature64};
use kr_protocol::service::ServiceRequestSigner;
use sha2::{Digest, Sha256};

/// The words of an answer that decide what a caller does with it, which a shape keeps verbatim.
pub const DECISIVE: [&str; 7] = [
    "code", "state", "backup", "reason", "ok", "removed", "mailbox",
];

/* -------------------------------------------------------------------------- */
/* What a run keeps                                                            */
/* -------------------------------------------------------------------------- */

/// One answer, as it came back.
#[derive(Clone, Debug)]
pub struct Exchange {
    step: String,
    path: String,
    status: u16,
    body: Vec<u8>,
}

/// What the script did, step by step.
#[derive(Debug, Default)]
pub struct Journal {
    pub step: Mutex<String>,
    pub exchanges: Mutex<Vec<Exchange>>,
    pub outcomes: Mutex<Vec<(String, String)>>,
    /// What this run made afresh that an answer repeats, in the order it was made: the identifiers
    /// of the keys it signed with, and the hash of each manifest it sealed, as an answer writes
    /// them.
    pub names: Mutex<Vec<String>>,
}

impl Journal {
    /// Keeps something this run made afresh that an answer may repeat.
    pub fn name(&self, text: String) {
        self.names.lock().expect("the names").push(text);
    }

    /// Names what the requests that follow are for.
    pub fn step(&self, name: &str) {
        *self.step.lock().expect("the step") = name.to_owned();
    }

    /// Keeps what the client made of the answers to the step in hand.
    pub fn decoded(&self, outcome: String) {
        let step = self.step.lock().expect("the step").clone();
        self.outcomes
            .lock()
            .expect("the outcomes")
            .push((step, outcome));
    }

    pub fn exchanges(&self) -> Vec<Exchange> {
        self.exchanges.lock().expect("the exchanges").clone()
    }

    pub fn outcomes(&self) -> Vec<(String, String)> {
        self.outcomes.lock().expect("the outcomes").clone()
    }
}

/// A transport that passes every request on and keeps every answer.
#[derive(Debug)]
pub struct Recording {
    pub inner: Arc<dyn ServiceHttp>,
    pub origin: String,
    pub journal: Arc<Journal>,
}

impl Recording {
    fn keep(&self, url: &str, answer: &ServiceHttpAnswer) {
        self.journal
            .exchanges
            .lock()
            .expect("the exchanges")
            .push(Exchange {
                step: self.journal.step.lock().expect("the step").clone(),
                path: url.strip_prefix(&self.origin).unwrap_or(url).to_owned(),
                status: answer.status,
                body: answer.body.clone(),
            });
    }
}

impl ServiceHttp for Recording {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move {
            let answer = self.inner.post_json(url, body, headers).await?;
            self.keep(url, &answer);
            Ok(answer)
        })
    }

    fn post_bytes<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move {
            let answer = self.inner.post_bytes(url, body, headers).await?;
            self.keep(url, &answer);
            Ok(answer)
        })
    }
}

/// A transport that answers each request with the next answer the recording holds, whatever the
/// request said, once it has checked that the request is to the path the recording expects.
///
/// A recording names what its own run made, such as a locator, a manifest or a key identifier, and
/// this run need not make the same, so an answer that names what the recording made is given back
/// naming what this run made in its place, and nothing else of it is changed.
#[derive(Debug)]
pub struct Replaying {
    pub answers: Mutex<VecDeque<Exchange>>,
    pub recorded_names: Vec<String>,
    pub journal: Arc<Journal>,
}

impl Replaying {
    fn answer(&self, url: &str) -> ServiceHttpAnswer {
        let next = self
            .answers
            .lock()
            .expect("the answers")
            .pop_front()
            .unwrap_or_else(|| panic!("the client made a request to {url} the recording lacks"));
        assert!(
            url.ends_with(&next.path),
            "the client asked {url} where the recording expects {} for {}",
            next.path,
            next.step
        );
        let mut body = String::from_utf8_lossy(&next.body).into_owned();
        for (recorded, now) in self
            .recorded_names
            .iter()
            .zip(self.journal.names.lock().expect("the names").iter())
        {
            body = body.replace(recorded, now);
        }
        ServiceHttpAnswer {
            status: next.status,
            body: if next.body.is_ascii() {
                body.into_bytes()
            } else {
                next.body
            },
        }
    }
}

impl ServiceHttp for Replaying {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        _body: &'a [u8],
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move { Ok(self.answer(url)) })
    }

    fn post_bytes<'a>(
        &'a self,
        url: &'a str,
        _body: &'a [u8],
        _headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move { Ok(self.answer(url)) })
    }
}

/* -------------------------------------------------------------------------- */
/* The keys, and the account                                                   */
/* -------------------------------------------------------------------------- */

/// An installation's key, or a host's, signing as it is.
#[derive(Debug)]
pub struct Keyed {
    pub key: AuthorisationKeyPair,
    pub signer: ServiceRequestSigner,
}

impl ServiceSigner for Keyed {
    fn signer(&self) -> ServiceRequestSigner {
        self.signer
    }

    fn public_key(&self) -> AuthorisationKey {
        *self.key.public()
    }

    fn sign(&self, message: &[u8]) -> kr_client::Result<Signature64> {
        let transcript =
            SigningTranscript::from_canonical_bytes(self.signer.domain(), message.to_vec())
                .expect("a transcript");
        Ok(sign(&self.key, &transcript).expect("a signature"))
    }
}

/// One key a script signs with: the script that holds it, its label there, and the one signer kind
/// it signs as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub script: &'static str,
    pub label: &'static str,
    pub signer: ServiceRequestSigner,
}

const fn key(script: &'static str, label: &'static str, signer: ServiceRequestSigner) -> Declared {
    Declared {
        script,
        label,
        signer,
    }
}

/// Every key the five scripts sign with, by script and label. A label stands for one actor of its
/// script, so each call that names it gets that actor's key, and it signs as one signer kind only.
/// A label is one segment of a secret name: lower-case letters, digits, `.`, `-` and `_`, not empty
/// and not starting with `.`. A name joins its segments with `/`, so a label holds none.
///
/// The scripts are `authority` (`authority_answers.rs`), `bundle` (`bundle_answers.rs`),
/// `bundle-write` (`bundle_writes.rs`), `settings` (`settings_answers.rs`) and `storage`
/// (`service_answers.rs`).
pub const KEYS: &[Declared] = &[
    key("authority", "owner", ServiceRequestSigner::Installation),
    key("authority", "stranger", ServiceRequestSigner::Installation),
    key("authority", "host", ServiceRequestSigner::Host),
    key("bundle", "owner", ServiceRequestSigner::Installation),
    key("bundle", "restoring", ServiceRequestSigner::Installation),
    key("bundle", "unissued", ServiceRequestSigner::Installation),
    key("bundle", "host", ServiceRequestSigner::Host),
    key("bundle", "device", ServiceRequestSigner::Installation),
    key("bundle", "stranger", ServiceRequestSigner::Installation),
    key("bundle", "other-scope", ServiceRequestSigner::Installation),
    key("bundle-write", "owner", ServiceRequestSigner::Installation),
    key(
        "bundle-write",
        "restoring",
        ServiceRequestSigner::Installation,
    ),
    key("bundle-write", "host", ServiceRequestSigner::Host),
    key("bundle-write", "other", ServiceRequestSigner::Installation),
    key("settings", "device-a", ServiceRequestSigner::Installation),
    key("settings", "device-b", ServiceRequestSigner::Installation),
    key("storage", "owner", ServiceRequestSigner::Installation),
    key("storage", "writer", ServiceRequestSigner::Host),
];

/// The four purposes a device holds a key for, as the secret store names them.
pub const PURPOSES: [KeyPurpose; 4] = [
    KeyPurpose::Transport,
    KeyPurpose::Authorisation,
    KeyPurpose::StoredEnvelope,
    KeyPurpose::NotificationPreview,
];

/// The scope of a script's key items in a secret store.
pub fn scope(script: &str, label: &str) -> String {
    format!("kr-service-script/{script}/{label}")
}

/// The string a key item is derived from.
pub fn derivation(script: &str, label: &str, purpose: KeyPurpose) -> String {
    format!("{}/{}", scope(script, label), purpose.as_str())
}

/// The 32 bytes of a key item: the SHA-256 of its string.
pub fn seed(script: &str, label: &str, purpose: KeyPurpose) -> [u8; 32] {
    Sha256::digest(derivation(script, label, purpose).as_bytes()).into()
}

/// A store that holds the four key items of a script's label, under the names `load_device_keys`
/// reads.
pub fn script_store(script: &str, label: &str) -> MemoryStore {
    let store = MemoryStore::new();
    for purpose in PURPOSES {
        let name = SecretName::device_key(&scope(script, label), purpose).expect("a secret name");
        store
            .set(&name, &seed(script, label, purpose))
            .expect("a seed is stored");
    }
    store
}

/// The device keys that a store holds under `scope`, or why it holds none. A store that holds no
/// keys under the scope is a failure here, never a reason to make keys.
pub fn load_keys(store: &dyn SecretStore, scope: &str) -> Result<DeviceKeys, String> {
    match load_device_keys(store, scope) {
        Ok(Some(keys)) => Ok(keys),
        Ok(None) => Err(format!("{scope} holds no device keys")),
        Err(error) => Err(format!("{scope} does not load: {error}")),
    }
}

/// The device keys of a script's label, read back from its store, or why there are none for that
/// script, label and signer kind.
pub fn try_device_keys(
    script: &str,
    label: &str,
    signer: ServiceRequestSigner,
) -> Result<DeviceKeys, String> {
    match KEYS
        .iter()
        .find(|declared| declared.script == script && declared.label == label)
    {
        None => return Err(format!("{script}/{label} is not a key of the scripts")),
        Some(declared) if declared.signer != signer => {
            return Err(format!(
                "{script}/{label} signs as {:?}, not as {signer:?}",
                declared.signer
            ));
        }
        Some(_) => {}
    }
    load_keys(&script_store(script, label), &scope(script, label))
}

/// The device keys of a script's label; a label the table does not hold for that script and
/// signer kind stops the script.
pub fn device_keys(script: &str, label: &str, signer: ServiceRequestSigner) -> DeviceKeys {
    ASKED.with(|asked| {
        if let Some(log) = asked.borrow_mut().as_mut() {
            log.push((script.to_owned(), label.to_owned()));
        }
    });
    try_device_keys(script, label, signer).unwrap_or_else(|why| panic!("{why}"))
}

/// The key a script's label signs with, and the signer kind it signs as.
pub fn keyed(script: &str, label: &str, signer: ServiceRequestSigner) -> Arc<Keyed> {
    Arc::new(Keyed {
        key: device_keys(script, label, signer).authorisation,
        signer,
    })
}

thread_local! {
    /// The (script, label) pairs that `device_keys` was asked for on this thread since
    /// `labels_asked` began, while it runs.
    static ASKED: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
}

/// The labels of `script` that `device_keys` is asked for while `run` runs to its end on the thread
/// that awaits it, as a test's body does.
pub async fn labels_asked<F: std::future::Future>(script: &str, run: F) -> BTreeSet<String> {
    ASKED.with(|asked| *asked.borrow_mut() = Some(Vec::new()));
    let _ = run.await;
    let asked = ASKED
        .with(|asked| asked.borrow_mut().take())
        .expect("the log is kept while the script runs");
    asked
        .into_iter()
        .filter(|(asked_script, _)| asked_script == script)
        .map(|(_, label)| label)
        .collect()
}

/// A set of labels, as a script declares the ones its scenario needs.
pub fn label_set(labels: &[&str]) -> BTreeSet<String> {
    labels.iter().map(|label| (*label).to_owned()).collect()
}

/// How a key identifier is written in an answer.
pub fn written(key: &Keyed) -> String {
    serde_json::to_value(key.key.key_id())
        .expect("a key identifier")
        .as_str()
        .expect("text")
        .to_owned()
}

/* -------------------------------------------------------------------------- */
/* What the client made of an answer                                           */
/* -------------------------------------------------------------------------- */

/// What a refusal or a failure is to a caller: the code, what a person does, and the delay named.
pub fn refused(error: &ClientError) -> String {
    let delay = match error {
        ClientError::Refused {
            retry_after_seconds,
            ..
        } => *retry_after_seconds,
        _ => None,
    };
    format!(
        "refused {:?}, {:?}, after {delay:?}",
        error.code(),
        error.user_action()
    )
}

/// What a decoded answer is, in the words of the values the caller acts on.
pub fn decoded<T>(answer: &Result<T, ClientError>, show: impl FnOnce(&T) -> String) -> String {
    match answer {
        Ok(answer) => show(answer),
        Err(error) => refused(error),
    }
}

pub fn debug<T: std::fmt::Debug>(value: &T) -> String {
    format!("{value:?}")
}

/* -------------------------------------------------------------------------- */
/* Shapes, and the record                                                      */
/* -------------------------------------------------------------------------- */

/// The shape of one JSON value: members and types, with the decisive words kept.
pub fn shape(key: &str, value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(name, member)| (name.clone(), shape(name, member)))
                .collect(),
        ),
        Value::Array(items) => serde_json::json!({
            "array": items.first().map_or(Value::Null, |first| shape(key, first)),
        }),
        Value::String(text) if DECISIVE.contains(&key) => Value::String(text.clone()),
        Value::Bool(flag) if DECISIVE.contains(&key) => Value::Bool(*flag),
        Value::String(_) => Value::String("string".to_owned()),
        Value::Number(_) => Value::String("number".to_owned()),
        Value::Bool(_) => Value::String("boolean".to_owned()),
        Value::Null => Value::String("null".to_owned()),
    }
}

/// An answer's shape, or the word for an answer that is content and not a document.
pub fn shape_of(exchange: &Exchange) -> serde_json::Value {
    serde_json::from_slice::<serde_json::Value>(&exchange.body).map_or_else(
        |_| serde_json::json!("content"),
        |document| shape("", &document),
    )
}

/// An answer's body for the record: the document, or the content's bytes in base64.
pub fn body_of(exchange: &Exchange) -> serde_json::Value {
    serde_json::from_slice::<serde_json::Value>(&exchange.body).unwrap_or_else(|_| {
        serde_json::json!({
            "content_base64": base64::engine::general_purpose::STANDARD.encode(&exchange.body),
        })
    })
}

pub fn recorded(journal: &Journal, web_commit: &str) -> serde_json::Value {
    serde_json::json!({
        "recorded_from": "a Worker on this machine, started by infra/scripts/testing/local-restore.mjs",
        "web_commit": web_commit,
        "names": journal.names.lock().expect("the names").clone(),
        "exchanges": journal.exchanges().iter().map(|exchange| serde_json::json!({
            "step": exchange.step,
            "path": exchange.path,
            "status": exchange.status,
            "shape": shape_of(exchange),
            "body": body_of(exchange),
        })).collect::<Vec<_>>(),
        "decoded": journal.outcomes().iter().map(|(step, outcome)| serde_json::json!({
            "step": step,
            "outcome": outcome,
        })).collect::<Vec<_>>(),
    })
}

/// The recorded answers as exchanges a transport can give back.
pub fn held_exchanges(held: &serde_json::Value) -> Vec<Exchange> {
    held["exchanges"]
        .as_array()
        .expect("recorded exchanges")
        .iter()
        .map(|exchange| Exchange {
            step: exchange["step"].as_str().expect("a step").to_owned(),
            path: exchange["path"].as_str().expect("a path").to_owned(),
            status: u16::try_from(exchange["status"].as_u64().expect("a status"))
                .expect("a status"),
            body: match exchange["body"]["content_base64"].as_str() {
                Some(content) => base64::engine::general_purpose::STANDARD
                    .decode(content)
                    .expect("content"),
                None => serde_json::to_vec(&exchange["body"]).expect("a body"),
            },
        })
        .collect()
}

/// What the recording says each step decoded to.
pub fn held_outcomes(held: &serde_json::Value) -> Vec<(String, String)> {
    held["decoded"]
        .as_array()
        .expect("recorded outcomes")
        .iter()
        .map(|outcome| {
            (
                outcome["step"].as_str().expect("a step").to_owned(),
                outcome["outcome"].as_str().expect("an outcome").to_owned(),
            )
        })
        .collect()
}

/// The steps at which `ran` differs from `held`, in words.
pub fn differences(held: &[(String, String)], ran: &[(String, String)]) -> Vec<String> {
    let mut differing = Vec::new();
    for (index, (step, outcome)) in held.iter().enumerate() {
        match ran.get(index) {
            Some((ran_step, ran_outcome)) if ran_step == step && ran_outcome == outcome => {}
            Some((ran_step, ran_outcome)) => differing.push(format!(
                "{step}: the client decoded\n    {ran_outcome}\n  at {ran_step}, and the recording \
                 holds\n    {outcome}"
            )),
            None => differing.push(format!("{step}: this run made no such step")),
        }
    }
    if ran.len() > held.len() {
        differing.push(format!(
            "this run made {} steps and the recording holds {}",
            ran.len(),
            held.len()
        ));
    }
    differing
}

/// The exchanges at which `ran` differs from `held` in status or in the shape of the answer, in
/// words.
pub fn exchange_differences(held: &serde_json::Value, ran: &serde_json::Value) -> Vec<String> {
    let held_exchanges = held["exchanges"].as_array().expect("recorded exchanges");
    let ran_exchanges = ran["exchanges"].as_array().expect("exchanges");
    let mut differing = Vec::new();
    for (index, held) in held_exchanges.iter().enumerate() {
        match ran_exchanges.get(index) {
            Some(ran) if ran["step"] == held["step"] && ran["path"] == held["path"] => {
                for member in ["status", "shape"] {
                    if ran[member] != held[member] {
                        differing.push(format!(
                            "{}: {member} was {} and the Worker's was {}",
                            held["step"], ran[member], held[member]
                        ));
                    }
                }
            }
            other => differing.push(format!(
                "{}: the stand-in made {other:?} where the Worker was asked {}",
                held["step"], held["path"]
            )),
        }
    }
    if ran_exchanges.len() > held_exchanges.len() {
        differing.push(format!(
            "the stand-in answered {} requests and the recording holds {}",
            ran_exchanges.len(),
            held_exchanges.len()
        ));
    }
    differing
}
