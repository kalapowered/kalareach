// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Notifications: registering with our server, the pass and key that each machine gets, opening the
//! sealed note of a push, and answering from it.
//!
//! The extension that opens a note starts no [`Core`](crate::Core), because it has little memory
//! and a few seconds.

use crate::calls::{BACK, Done, Waiting};
use crate::core::{SecretStore, running};
use crate::direct::deliver;
use crate::model::told_apart;
use crate::remote::Tell;
use crate::shared::Shared;
use crate::store::{Folder, KeptMachine, Secrets, random};
use crate::trouble::{Trouble, done};
use data_encoding::{BASE64, BASE64URL_NOPAD, HEXLOWER};
use flate2::read::DeflateDecoder;
use kr_net::hides;
use kr_net::iroh::EndpointId;
use kr_wire::push::{Note, NoteWhat, PushPass, SEAL_AAD, SEAL_VERSION, Whole};
use kr_wire::{Answer, Call, Hello, Request};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};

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
    /// For a note that says an ask is over: the ids that the pushes about it can have had. A
    /// notification that couldn't be opened has nothing but its id.
    #[uniffi(default = [])]
    pub ids: Vec<String>,
}

const FILE: &str = "push.json";
/// How much of what a notification is about goes in its title.
const ABOUT: usize = 40;
/// Far longer than any pass, and far longer than any reply of our server.
const MAX_PASS: usize = 4096;
const MAX_REPLY: usize = 64 * 1024;
/// The most that [`Note::whole`] unpacks to.
const MOST_WHOLE: u64 = 64 * 1024;

/// What has to survive a restart of the app.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    /// Registered with the server.
    on: bool,
    /// Machines that have their pass.
    delivered: Vec<String>,
    /// The person wants no notification when an agent has finished.
    quiet: bool,
    /// Machines that were told that, each with the version of its `kr` then.
    told_quiet: Vec<(String, String)>,
    /// Machines that were removed, whose passes the server still has to take back.
    forget: Vec<String>,
}

pub(crate) struct Push {
    written: Mutex<Written>,
    /// What the app gave at this start.
    token: Mutex<Option<PushToken>>,
    /// One registration at a time.
    one: tokio::sync::Mutex<()>,
    /// How far the server's clock is ahead of ours, in milliseconds.
    ahead: AtomicI64,
    /// Machines with a pass on its way to them. A second one could overtake it.
    asked: Mutex<HashSet<String>>,
}

impl Push {
    pub(crate) fn new(folder: &Folder) -> Push {
        Push {
            written: Mutex::new(folder.read(FILE).unwrap_or_default()),
            token: Mutex::default(),
            one: tokio::sync::Mutex::new(()),
            ahead: AtomicI64::new(0),
            asked: Mutex::default(),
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

    fn asked(&self) -> MutexGuard<'_, HashSet<String>> {
        self.asked.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn delivered(&self, shared: &Shared, machine: &str, quiet: bool) {
        self.asked().remove(machine);
        let version = version_of(shared, machine);
        self.change(&shared.folder, |written| {
            written.delivered.retain(|m| m != machine);
            written.delivered.push(machine.to_owned());
            written.told_quiet.retain(|(m, _)| m != machine);
            if quiet {
                written.told_quiet.push((machine.to_owned(), version));
            }
        });
    }

    /// The machine couldn't take its pass: the next registration tries again.
    pub(crate) fn refused(&self, machine: &str) {
        self.asked().remove(machine);
    }

    /// The machine has lost its pass, or never had it: it gets one at the next registration.
    pub(crate) fn lost(&self, folder: &Folder, machine: &str) {
        self.asked().remove(machine);
        self.change(folder, |written| written.delivered.retain(|m| m != machine));
    }
}

/// The machines that this phone is registered for and that don't have their pass yet, so they can't
/// send it notifications.
pub(crate) fn waiting(shared: &Shared) -> Vec<String> {
    let delivered = {
        let written = shared.push.written.lock().unwrap_or_else(|p| p.into_inner());
        if shared.push.token().is_none() || !written.on {
            return Vec::new();
        }
        written.delivered.clone()
    };
    let model = shared.model();
    let live = model.machines.iter().filter(|r| !r.removed && !r.unsure);
    live.map(|r| r.machine.id.clone()).filter(|id| !delivered.contains(id)).collect()
}

/// Setting up notifications is going on, and closing the connections now would leave it half done:
/// the server is being asked, or a pass is on its way to a machine that is there or is still being
/// looked for.
pub(crate) fn busy(shared: &Shared) -> bool {
    shared.push.one.try_lock().is_err() || {
        let asked: Vec<String> = shared.push.asked().iter().cloned().collect();
        asked.iter().any(|machine| shared.within_reach(machine))
    }
}

/// Makes up what didn't work before: a server that couldn't be reached, a machine that is new.
pub(crate) fn retry(shared: &Arc<Shared>) {
    if let Some(token) = shared.push.token() {
        let shared = shared.clone();
        shared.handle.clone().spawn(async move {
            let _ = register(&shared, &token).await;
            settle(&shared).await;
        });
    }
}

pub(crate) async fn set_token(
    shared: &Arc<Shared>,
    token: Option<PushToken>,
) -> Result<(), Trouble> {
    *shared.push.token.lock().unwrap_or_else(|p| p.into_inner()) = token.clone();
    let done = match token {
        Some(token) => register(shared, &token).await,
        None => unregister(shared).await,
    };
    settle(shared).await;
    done
}

/// The version of a machine's `kr`, as it last said.
fn version_of(shared: &Shared, machine: &str) -> String {
    shared.model().machine(machine).map(|r| r.machine.version.clone()).unwrap_or_default()
}

pub(crate) fn notifies_finished(shared: &Shared) -> bool {
    !shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).quiet
}

pub(crate) async fn set_notify_finished(shared: &Arc<Shared>, on: bool) -> Result<(), Trouble> {
    {
        let _one = shared.push.one.lock().await;
        shared.push.change(&shared.folder, |written| written.quiet = !on);
        // A pass that is still on its way says what was so before: a new one takes its place.
        shared.push.asked().clear();
    }
    let Some(token) = shared.push.token() else { return Ok(()) };
    let done = register(shared, &token).await;
    settle(shared).await;
    done
}

/// Requests to the server, and answers from notifications, make the endpoint. An app that isn't in
/// front keeps none, because another process of this phone with the same key would take its place.
pub(crate) async fn settle(shared: &Shared) {
    if !*shared.active.borrow() {
        shared.net.close_unused(|| !*shared.active.borrow()).await;
    }
}

async fn register(shared: &Arc<Shared>, token: &PushToken) -> Result<(), Trouble> {
    let _one = shared.push.one.lock().await;
    // While this waited its turn, the app may have given another token or none.
    if shared.push.token().as_ref() != Some(token) {
        return Ok(());
    }
    let body = match token {
        PushToken::Apns { token, sandbox, topic } => {
            let environment = if *sandbox { "sandbox" } else { "production" };
            json!({ "apns": { "token": token, "environment": environment, "topic": topic } })
        }
        PushToken::Fcm { token } => json!({ "fcm": { "token": token } }),
    };
    let answer = request(shared, "POST", "/phones", body).await?;
    shared.push.change(&shared.folder, |written| written.on = true);
    // A reply without the list says nothing about any pass.
    let passed: Option<Vec<String>> =
        answer.get("machines").and_then(|m| serde_json::from_value(m.clone()).ok());
    let forget = shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).forget.clone();
    for machine in forget {
        take_back(shared, &machine).await;
    }
    let kept = shared.secrets.machines()?;
    let paired: Vec<String> = {
        let model = shared.model();
        let live = model.machines.iter().filter(|r| !r.removed && !r.unsure);
        live.map(|r| r.machine.id.clone()).collect()
    };
    for machine in paired {
        let has_key = kept.iter().any(|k| k.id == machine && !k.seals.is_empty());
        let version = version_of(shared, &machine);
        let (delivered, chosen, quiet) = {
            let written = shared.push.written.lock().unwrap_or_else(|p| p.into_inner());
            let told = written.told_quiet.iter().find(|(m, _)| *m == machine);
            // A `kr` that was updated since may have let the choice pass when it was told.
            let chosen = told.is_some() == written.quiet && told.is_none_or(|(_, v)| *v == version);
            (written.delivered.contains(&machine), chosen, written.quiet)
        };
        let known = passed.as_ref().is_none_or(|passed| passed.contains(&machine));
        let has_all = has_key && delivered && known && chosen;
        if shared.push.asked().contains(&machine) || has_all {
            continue;
        }
        let answer = request(shared, "POST", "/passes", json!({ "machine": machine })).await?;
        let pass = answer.get("pass").and_then(Value::as_str);
        let pass =
            pass.filter(|pass| pass.len() <= MAX_PASS).ok_or_else(server_trouble)?.to_owned();
        let key = BASE64.encode(&random::<32>());
        let name = shared.model().name_of(&machine);
        shared.name_machine(&machine, &name);
        shared.secrets.change_machines(|list| {
            list.iter_mut().filter(|k| k.id == machine).for_each(|k| {
                k.seals.insert(0, key.clone());
                k.seals.truncate(KeptMachine::SEALS);
            });
        })?;
        shared.push.lost(&shared.folder, &machine);
        shared.push.asked().insert(machine.clone());
        let call = Call::SetPush { pass: Some(PushPass { pass, key }), finished: !quiet };
        shared.tell(&machine, Tell::Call(Waiting::new(call, None, Done::Push { quiet })));
    }
    Ok(())
}

async fn unregister(shared: &Arc<Shared>) -> Result<(), Trouble> {
    let _one = shared.push.one.lock().await;
    if shared.push.token().is_some()
        || !shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).on
    {
        return Ok(());
    }
    request(shared, "DELETE", "/phones", json!({})).await?;
    // What the person chose stays for when notifications are turned on again.
    shared.push.change(&shared.folder, |written| {
        *written = Written { quiet: written.quiet, ..Written::default() };
    });
    shared.push.asked().clear();
    shared.secrets.change_machines(|list| list.iter_mut().for_each(|k| k.seals.clear()))?;
    let machines: Vec<String> =
        shared.model().machines.iter().map(|r| r.machine.id.clone()).collect();
    for machine in machines {
        shared.send_quietly(&machine, Call::SetPush { pass: None, finished: true });
    }
    Ok(())
}

/// Takes back the pass of a machine that was removed.
pub(crate) async fn forget(shared: &Arc<Shared>, machine: &str) {
    let on = shared.push.written.lock().unwrap_or_else(|p| p.into_inner()).on;
    shared.push.lost(&shared.folder, machine);
    if on {
        // Kept until it has worked, or the next registration tries again.
        shared.push.change(&shared.folder, |written| written.forget.push(machine.to_owned()));
        take_back(shared, machine).await;
    }
}

async fn take_back(shared: &Arc<Shared>, machine: &str) {
    // A machine that was paired again meanwhile gets a new pass in place of the old one.
    let paired = shared.model().machine(machine).is_some();
    if paired || request(shared, "DELETE", "/passes", json!({ "machine": machine })).await.is_ok() {
        shared.push.change(&shared.folder, |written| written.forget.retain(|m| m != machine));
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
        .redirect(reqwest::redirect::Policy::none())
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
        let mut reply = reply;
        let mut said = Vec::new();
        while let Some(part) = reply.chunk().await.map_err(|_| server_trouble())? {
            if said.len() + part.len() > MAX_REPLY {
                return Err(server_trouble());
            }
            said.extend_from_slice(&part);
        }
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

/// What [`Note::whole`] holds: all of an ask whose words a notification cuts.
#[uniffi::export]
pub fn read_whole(packed: String) -> Option<Whole> {
    let packed = BASE64.decode(packed.as_bytes()).ok()?;
    let mut json = Vec::new();
    // Only a machine of ours seals a note, and still nothing this long is one.
    let unpacked = DeflateDecoder::new(packed.as_slice()).take(MOST_WHOLE).read_to_end(&mut json);
    unpacked.ok()?;
    serde_json::from_slice(&json).ok()
}

/// Opens the sealed text of a push (base64) with the keys in `keep`.
#[uniffi::export]
pub fn open_note(sealed: String, keep: Arc<dyn SecretStore>) -> Result<OpenedNote, Trouble> {
    let unknown = || Trouble::here("Open KalaReach to check your computers.");
    let sealed = BASE64.decode(sealed.trim().as_bytes()).map_err(|_| unknown())?;
    let machines = Secrets::new(keep).machines()?;
    machines
        .iter()
        .find_map(|machine| {
            let mut note = machine.seals.iter().find_map(|seal| unsealed(seal, &sealed))?;
            // Each machine can only speak for itself.
            let own = note.machine == machine.id;
            own.then(|| {
                let shown = kept_name(&machines, machine);
                note.title = title(&note, &machine.name, &shown);
                let ids = match &note.what {
                    NoteWhat::Over { ask } => {
                        machine.seals.iter().map(|seal| kr_net::ask_id(seal, ask)).collect()
                    }
                    _ => Vec::new(),
                };
                OpenedNote { note, machine: shown, ids }
            })
        })
        .ok_or_else(unknown)
}

/// "Claude Code on Studio Mac", with the machine named as in the list. The machine wrote the title,
/// and could have put another machine's name there, so only what it is about is taken from it.
fn title(note: &Note, name: &str, shown: &str) -> String {
    // These are about the machine itself.
    if matches!(note.what, NoteWhat::Paired { .. } | NoteWhat::CodeUsed | NoteWhat::Removed { .. })
    {
        return shown.to_owned();
    }
    let about = note.title.strip_suffix(&format!(" on {name}"));
    let about = about.or_else(|| note.title.rsplit_once(" on ").map(|(about, _)| about));
    // Short and on one line, so that it can't push the machine's name out of sight.
    let about: String = about.unwrap_or_default().chars().filter(|c| !hides(*c)).collect();
    let mut short: String = about.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = short.char_indices().nth(ABOUT) {
        short.truncate(end);
        short.push('…');
    }
    match short.as_str() {
        "" => shown.to_owned(),
        about => format!("{about} on {shown}"),
    }
}

/// The name of a machine as the app shows it.
fn kept_name(machines: &[KeptMachine], machine: &KeptMachine) -> String {
    let all = machines.iter().map(|m| (m.id.as_str(), m.name.as_str()));
    told_apart(&machine.id, &machine.name, all)
}

/// Connects to the machine, answers, and returns when the machine has said yes or no.
/// Gives up after `seconds`, all of it counted. Closing the connection can take a second more.
#[uniffi::export(async_runtime = "tokio")]
pub async fn answer_from_push(
    note: Note,
    answer: Answer,
    seconds: u32,
    keep: Arc<dyn SecretStore>,
) -> Result<(), Trouble> {
    let ask = match &note.what {
        NoteWhat::Permission { ask } | NoteWhat::Question { ask, .. } => ask.clone(),
        // The card showed all of it, which the notification couldn't.
        NoteWhat::NeedsYou { ask } if note.whole.is_some() => ask.clone(),
        _ => return Err(Trouble::here("There is nothing to answer here.")),
    };
    let limit = Duration::from_secs(seconds.into());
    let deadline = Instant::now() + limit;
    let core = running();
    if let Some(shared) = &core
        && *shared.active.borrow()
        && shared.remote(&note.machine).is_ok()
    {
        let call = Call::Answer { ask, answer };
        return done(shared.call_by(&note.machine, call, limit).await?);
    }
    let secrets = Secrets::new(keep);
    let machines = secrets.machines()?;
    let name = machines
        .iter()
        .find(|m| m.id == note.machine)
        .map_or_else(|| "the computer".to_owned(), |m| kept_name(&machines, m));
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
        within: None,
        call: Call::Answer { ask, answer },
    };
    let begin = Some(deadline - BACK.min(limit));
    let closed = || Trouble::here("This phone couldn't open a connection.");
    // Two endpoints with one key take each other's place at the relay, so where the app has a
    // core, this goes over the core's, also when the app comes to the front meanwhile.
    if let Some(shared) = core.filter(|core| core.net.key().public() == key.public()) {
        let (work, from) = (shared.clone(), note.machine.clone());
        let result = shared.handle.spawn(async move {
            let held = async { (work.net.hold().await, work.net.endpoint().await) };
            let Ok((hold, endpoint)) = timeout_at(deadline, held).await else {
                return Err(Trouble::unreachable(&name));
            };
            let endpoint = endpoint?;
            let result = deliver(&endpoint, machine, &name, &hello, request, begin, deadline).await;
            drop(hold);
            // As in `direct::alone`.
            if let Err(Trouble::NotPaired { .. }) = result {
                work.removed_there(&from);
            }
            settle(&work).await;
            result
        });
        return result.await.map_err(|_| closed())?;
    }
    let endpoint = timeout_at(deadline, kr_net::endpoint(key, &[]))
        .await
        .map_err(|_| Trouble::unreachable(&name))?
        .map_err(|_| closed())?;
    let result = deliver(&endpoint, machine, &name, &hello, request, begin, deadline).await;
    // Outside the limit: an answer that was confirmed at the last moment has arrived. The close
    // goes on by itself after a second: cut off half way, the endpoint would run on, with this
    // phone's key, and take the app's place at the relay.
    let closing = tokio::spawn(async move { endpoint.close().await });
    let _ = timeout(Duration::from_secs(1), closing).await;
    result
}
