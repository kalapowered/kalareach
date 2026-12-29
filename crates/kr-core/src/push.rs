// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Notifications: registering with our server, the pass and key that each machine gets, opening the
//! sealed note of a push, and answering from it.
//!
//! The extension that opens a note starts no [`Core`](crate::Core), because it has little memory
//! and a few seconds.

use crate::calls::{Done, Waiting};
use crate::core::{SecretStore, running};
use crate::remote::Tell;
use crate::shared::Shared;
use crate::store::{Folder, Secrets, random};
use crate::trouble::{Trouble, done};
use data_encoding::{BASE64, BASE64URL_NOPAD, HEXLOWER};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{Frames, send};
use kr_wire::push::{Note, NoteWhat, PushPass, SEAL_AAD, SEAL_VERSION};
use kr_wire::{Answer, Call, Event, Got, Hello, Open, Request};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout, timeout_at};

/// Where Apple or Google deliver this phone's notifications.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PushToken {
    Apns {
        /// The device token in hex.
        token: String,
        /// True for builds that Xcode signed for development, and for the simulator.
        sandbox: bool,
        /// The app's bundle id.
        topic: String,
    },
    Fcm {
        token: String,
    },
}

/// A push that this phone could open.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct OpenedNote {
    pub note: Note,
    /// The machine that sent it, by the name that this phone knows.
    pub machine: String,
}

const FILE: &str = "push.json";

/// What has to survive a restart of the app.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    /// Registered with the server.
    on: bool,
    /// Machines that have their pass.
    delivered: Vec<String>,
}

pub(crate) struct Push {
    written: Mutex<Written>,
    /// What the app gave at this start.
    token: Mutex<Option<PushToken>>,
    /// One registration at a time.
    one: tokio::sync::Mutex<()>,
    /// How far the server's clock is ahead of ours, in milliseconds.
    ahead: AtomicI64,
}

impl Push {
    pub(crate) fn new(folder: &Folder) -> Push {
        Push {
            written: Mutex::new(folder.read(FILE).unwrap_or_default()),
            token: Mutex::default(),
            one: tokio::sync::Mutex::new(()),
            ahead: AtomicI64::new(0),
        }
    }

    fn change(&self, folder: &Folder, change: impl FnOnce(&mut Written)) {
        let mut written = self.written.lock().unwrap_or_else(|p| p.into_inner());
        change(&mut written);
        folder.write(FILE, &*written);
    }

    fn token(&self) -> Option<PushToken> {
        self.token.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub(crate) fn delivered(&self, shared: &Shared, machine: &str) {
        self.change(&shared.folder, |written| {
            written.delivered.retain(|m| m != machine);
            written.delivered.push(machine.to_owned());
        });
    }

    /// The machine has lost its pass, or never had it: it gets one at the next registration.
    pub(crate) fn lost(&self, folder: &Folder, machine: &str) {
        self.change(folder, |written| written.delivered.retain(|m| m != machine));
    }
}

/// Makes up what didn't work before: a server that couldn't be reached, a machine that is new.
pub(crate) fn retry(shared: &Arc<Shared>) {
    if let Some(token) = shared.push.token() {
        let shared = shared.clone();
        shared.handle.clone().spawn(async move { register(&shared, &token).await });
    }
}

pub(crate) async fn set_token(
    shared: &Arc<Shared>,
    token: Option<PushToken>,
) -> Result<(), Trouble> {
    *shared.push.token.lock().unwrap_or_else(|p| p.into_inner()) = token.clone();
    match token {
        Some(token) => register(shared, &token).await,
        None => unregister(shared).await,
    }
}

async fn register(shared: &Arc<Shared>, token: &PushToken) -> Result<(), Trouble> {
    let _one = shared.push.one.lock().await;
    let body = match token {
        PushToken::Apns { token, sandbox, topic } => {
            let environment = if *sandbox { "sandbox" } else { "production" };
            json!({ "apns": { "token": token, "environment": environment, "topic": topic } })
        }
        PushToken::Fcm { token } => json!({ "fcm": { "token": token } }),
    };
    let answer = request(shared, "POST", "/phones", body).await?;
    shared.push.change(&shared.folder, |written| written.on = true);
    let passed: Vec<String> = answer
        .get("machines")
        .and_then(|m| serde_json::from_value(m.clone()).ok())
        .unwrap_or_default();
    let kept = shared.secrets.machines()?;
    let paired: Vec<String> = {
        let model = shared.model();
        let live = model.machines.iter().filter(|r| !r.removed && !r.unsure);
        live.map(|r| r.machine.id.clone()).collect()
    };
    for machine in paired {
        let has_key = kept.iter().any(|k| k.id == machine && k.seal.is_some());
        let delivered = {
            let written = shared.push.written.lock().unwrap_or_else(|p| p.into_inner());
            written.delivered.contains(&machine)
        };
        if has_key && delivered && passed.contains(&machine) {
            continue;
        }
        let answer = request(shared, "POST", "/passes", json!({ "machine": machine })).await?;
        let pass = answer.get("pass").and_then(Value::as_str);
        let pass = pass.ok_or_else(server_trouble)?.to_owned();
        let key = BASE64.encode(&random::<32>());
        let name = shared.model().name_of(&machine);
        shared.name_machine(&machine, &name);
        shared.secrets.change_machines(|list| {
            list.iter_mut().filter(|k| k.id == machine).for_each(|k| k.seal = Some(key.clone()));
        })?;
        shared.push.lost(&shared.folder, &machine);
        let call = Call::SetPush { pass: Some(PushPass { pass, key }) };
        shared.tell(&machine, Tell::Call(Waiting { call, until: None, done: Done::Push }));
    }
    Ok(())
}

async fn unregister(shared: &Arc<Shared>) -> Result<(), Trouble> {
    let _one = shared.push.one.lock().await;
    if !shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).on {
        return Ok(());
    }
    request(shared, "DELETE", "/phones", json!({})).await?;
    shared.push.change(&shared.folder, |written| *written = Written::default());
    shared.secrets.change_machines(|list| list.iter_mut().for_each(|k| k.seal = None))?;
    let machines: Vec<String> =
        shared.model().machines.iter().map(|r| r.machine.id.clone()).collect();
    for machine in machines {
        shared.send_quietly(&machine, Call::SetPush { pass: None });
    }
    Ok(())
}

/// Takes back the pass of a machine that was removed.
pub(crate) async fn forget(shared: &Arc<Shared>, machine: &str) {
    let on = shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).on;
    shared.push.lost(&shared.folder, machine);
    if on {
        let _ = request(shared, "DELETE", "/passes", json!({ "machine": machine })).await;
    }
}

fn server_trouble() -> Trouble {
    Trouble::here("Can't reach KalaReach. Notifications are set up when it is back.")
}

/// One signed request to our server. `body` gets this phone's key added.
async fn request(
    shared: &Shared,
    method: &str,
    path: &str,
    mut body: Value,
) -> Result<Value, Trouble> {
    let endpoint = shared.net.endpoint().await?;
    let key = shared.net.key();
    body["key"] = json!(key.public().to_string());
    let body = body.to_string();
    let url = format!("{}{path}", kr_net::api());
    let parsed = reqwest::Url::parse(&url).map_err(|_| server_trouble())?;
    let mut http = reqwest::Client::builder()
        .tls_backend_preconfigured(endpoint.tls_config().clone())
        .timeout(Duration::from_secs(10));
    if parsed.host_str() == Some("127.0.0.1") {
        http = http.no_proxy();
    }
    let http = http.build().map_err(|_| server_trouble())?;
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| server_trouble())?;
    // Twice: a phone whose clock is wrong learns the server's and signs again.
    for _ in 0..2 {
        let now =
            crate::model::now().saturating_add_signed(shared.push.ahead.load(Ordering::Relaxed));
        let signed = kr_net::signed_text(method.as_str(), parsed.path(), now, body.as_bytes());
        let signature = BASE64URL_NOPAD.encode(&key.sign(signed.as_bytes()).to_bytes());
        let reply = http
            .request(method.clone(), &url)
            .header("content-type", "application/json")
            .header("kr-time", now)
            .header("kr-signature", signature)
            .body(body.clone())
            .send()
            .await
            .map_err(|_| server_trouble())?;
        let ok = reply.status().is_success();
        let said = reply.bytes().await.map_err(|_| server_trouble())?;
        let said: Value = serde_json::from_slice(&said).unwrap_or(Value::Null);
        if ok {
            return Ok(said);
        }
        match (said.get("error").and_then(Value::as_str), said.get("now").and_then(Value::as_u64)) {
            (Some("stale"), Some(theirs)) => {
                let ahead = theirs as i64 - crate::model::now() as i64;
                shared.push.ahead.store(ahead, Ordering::Relaxed);
            }
            _ => break,
        }
    }
    Err(server_trouble())
}

fn unsealed(key: &str, sealed: &[u8]) -> Option<Note> {
    let (&version, rest) = sealed.split_first()?;
    if version != SEAL_VERSION || rest.len() < 12 {
        return None;
    }
    let (nonce, boxed) = rest.split_at(12);
    let key = BASE64.decode(key.as_bytes()).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).ok()?);
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut boxed = boxed.to_vec();
    let plain = key.open_in_place(nonce, Aad::from(SEAL_AAD), &mut boxed).ok()?;
    serde_json::from_slice(plain).ok()
}

/// Opens the sealed text of a push (base64) with the keys in `keep`.
#[uniffi::export]
pub fn open_note(sealed: String, keep: Arc<dyn SecretStore>) -> Result<OpenedNote, Trouble> {
    let unknown = || Trouble::here("Something on one of your machines needs you.");
    let sealed = BASE64.decode(sealed.trim().as_bytes()).map_err(|_| unknown())?;
    let machines = Secrets::new(keep).machines()?;
    machines
        .into_iter()
        .find_map(|machine| {
            let note = unsealed(machine.seal.as_deref()?, &sealed)?;
            // Each machine can only speak for itself.
            (note.machine == machine.id).then_some(OpenedNote { note, machine: machine.name })
        })
        .ok_or_else(unknown)
}

/// Connects to the machine, answers, and returns when the machine has said yes or no.
/// Gives up after `seconds`. Closing the connection can take a second more.
#[uniffi::export(async_runtime = "tokio")]
pub async fn answer_from_push(
    note: Note,
    answer: Answer,
    seconds: u32,
    keep: Arc<dyn SecretStore>,
) -> Result<(), Trouble> {
    let ask = match &note.what {
        NoteWhat::Permission { ask }
        | NoteWhat::Question { ask, .. }
        | NoteWhat::NeedsYou { ask } => ask.clone(),
        _ => return Err(Trouble::here("There is nothing to answer here.")),
    };
    let limit = Duration::from_secs(seconds.into());
    if let Some(shared) = running()
        && shared.remote(&note.machine).is_ok()
    {
        let call = Call::Answer { ask, answer };
        return done(shared.call(&note.machine, call, limit).await?);
    }
    let secrets = Secrets::new(keep);
    let machines = secrets.machines()?;
    let name = machines
        .iter()
        .find(|m| m.id == note.machine)
        .map_or_else(|| "the computer".to_owned(), |m| m.name.clone());
    let key = secrets.known_key()?.ok_or_else(|| Trouble::not_paired(&name))?;
    let phone = secrets.phone()?;
    let hello = Hello {
        wire: kr_wire::WIRE,
        app: phone.as_ref().map(|p| p.version.clone()).unwrap_or_default(),
        name: phone.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
        system: phone.map(|p| p.system).unwrap_or_default(),
    };
    let machine: EndpointId = note.machine.parse().map_err(|_| Trouble::not_paired(&name))?;
    // The same answer to the same ask has the same key, so a retry can't count twice. A digest,
    // because a key has a limit and an ask's id has none.
    let body = serde_json::to_vec(&(&ask, &answer)).expect("wire types always serialise");
    let digest = ring::digest::digest(&ring::digest::SHA256, &body);
    let request = Request {
        id: 1,
        key: Some(format!("push-{}", HEXLOWER.encode(&digest.as_ref()[..16]))),
        call: Call::Answer { ask, answer },
    };
    let deadline = Instant::now() + limit;
    let endpoint = kr_net::endpoint(key, &[])
        .await
        .map_err(|_| Trouble::here("This phone couldn't open a connection."))?;
    let result =
        timeout_at(deadline, deliver(&endpoint, machine, &name, &hello, &request, deadline))
            .await
            .unwrap_or_else(|_| Err(Trouble::unreachable(&name)));
    // Outside the limit: an answer that was confirmed at the last moment has arrived.
    let _ = timeout(Duration::from_secs(1), endpoint.close()).await;
    result
}

/// Tries until the machine has replied or there is no time for another try.
async fn deliver(
    endpoint: &Endpoint,
    machine: EndpointId,
    name: &str,
    hello: &Hello,
    request: &Request,
    deadline: Instant,
) -> Result<(), Trouble> {
    loop {
        let attempt = async {
            let connection =
                endpoint.connect(kr_net::address(machine), kr_wire::ALPN).await.ok()?;
            let talk = async {
                let (mut to, from) = connection.open_bi().await.ok()?;
                send(&mut to, &Open::Control { hello: hello.clone() }).await.ok()?;
                send(&mut to, request).await.ok()?;
                let mut events = Frames::new(from);
                loop {
                    if let Event::Reply { id, got } = events.next::<Event>().await.ok()??
                        && id == request.id
                    {
                        return Some(got);
                    }
                }
            };
            let got: Option<Got> = talk.await;
            let code = connection.close_reason().as_ref().and_then(kr_net::closed_with);
            connection.close(0u32.into(), b"");
            match (got, code) {
                (Some(got), _) => Some(done(got)),
                (None, Some(kr_wire::closed::NOT_PAIRED)) => Some(Err(Trouble::not_paired(name))),
                _ => None,
            }
        };
        if let Ok(Some(result)) = timeout(Duration::from_secs(8), attempt).await {
            return result;
        }
        if Instant::now() + Duration::from_secs(1) >= deadline {
            return Err(Trouble::unreachable(name));
        }
        sleep(Duration::from_millis(500)).await;
    }
}
