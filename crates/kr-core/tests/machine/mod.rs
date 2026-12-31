// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A machine for the tests, in this process: it speaks `kr-wire` as `kr` does, over the test relay,
//! and can drop its connections or go deaf in the middle of anything.

use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::iroh::{Endpoint, EndpointId, SecretKey};
use kr_net::{Frames, Intro, LIVES, Offer, send, send_term};
use kr_wire::term::Term;
use kr_wire::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;

pub const SESSION: &str = "s1";

#[derive(Default)]
pub struct Done {
    pub said: Vec<String>,
    /// How many messages came for a program that isn't in front any more.
    pub refused: usize,
    pub answered: Vec<(String, Answer)>,
    pub typed: Vec<u8>,
    pub seen: u64,
    /// How many times somebody has seen the conversation.
    pub looked: usize,
    pub uploads: Vec<(String, Vec<u8>)>,
    pub left: Vec<String>,
    pub passes: Vec<Option<kr_wire::push::PushPass>>,
    /// What each of those said about a finished turn.
    pub finished: Vec<bool>,
}

#[derive(Default)]
struct State {
    phones: HashMap<EndpointId, String>,
    items: Vec<Item>,
    asks: Vec<Ask>,
    /// Keys that were done, with the reply that they got.
    keys: HashMap<String, Got>,
    typed_up_to: HashMap<String, u64>,
    /// Uploads that were saved, by their id.
    uploaded: HashMap<String, FileRef>,
    output: Vec<u8>,
    done: Done,
}

pub struct Fake {
    pub id: String,
    key: SecretKey,
    endpoint: Endpoint,
    offer: Mutex<Option<Arc<Offer>>>,
    state: Mutex<State>,
    connections: Mutex<Vec<Connection>>,
    events: broadcast::Sender<Event>,
    output: broadcast::Sender<()>,
    /// Send the first message of a connection in pieces over this long, as a slow line would.
    pub trickle: AtomicU64,
    /// Drop the connection once the next message or answer has been done, before the reply.
    pub drop_before_reply: AtomicBool,
    /// End as the next message comes in: that it came is known afterwards, and not what became of it.
    pub killed: AtomicBool,
    /// A port the phone asks for, and the one that is served for it: both ends of a test are one
    /// computer, so a port that the phone can have is never the server's own.
    pub served_at: Mutex<Option<(u16, u16)>>,
    /// Drop the connection once this many bytes of an upload have come.
    pub drop_upload_at: AtomicUsize,
    /// Drop the connection once the next upload is saved, before the reply.
    pub drop_upload_reply: AtomicBool,
    /// Drop the connection once this many bytes of a download have gone.
    pub drop_download_at: AtomicUsize,
    /// The program that is in front, as `Session.front` counts them.
    front: AtomicU64,
    /// Answer nothing on the control streams that are open now.
    deaf: Mutex<HashSet<usize>>,
    /// How long a new connection waits before it is taken, in milliseconds.
    pub slow: AtomicU64,
    /// Refuse the next connection, and answer a ping only a moment after that.
    pub refuse_next: AtomicBool,
    /// How long a terminal waits before it is there, in milliseconds.
    pub terminal_after: AtomicU64,
    /// How many terminals have been asked for.
    pub terminals: AtomicUsize,
    /// How many items a phone gets at first, the newest ones.
    pub first: AtomicUsize,
    /// What the phone hears while the next page of older items is on its way.
    pub before_page: Mutex<Option<Event>>,
}

impl Fake {
    pub async fn start() -> Arc<Fake> {
        kr_net::testing::local();
        Fake::start_as(SecretKey::generate()).await
    }

    /// The machine with this key, as when its main process starts again.
    pub async fn start_as(key: SecretKey) -> Arc<Fake> {
        let endpoint =
            kr_net::endpoint(key.clone(), &[ALPN, PAIR_ALPN]).await.expect("an endpoint");
        endpoint.online().await;
        let fake = Arc::new(Fake {
            id: key.public().to_string(),
            key,
            endpoint,
            offer: Mutex::new(None),
            state: Mutex::default(),
            connections: Mutex::default(),
            served_at: Mutex::default(),
            events: broadcast::channel(256).0,
            output: broadcast::channel(256).0,
            drop_before_reply: AtomicBool::new(false),
            killed: AtomicBool::new(false),
            trickle: AtomicU64::new(0),
            drop_upload_at: AtomicUsize::new(0),
            drop_upload_reply: AtomicBool::new(false),
            drop_download_at: AtomicUsize::new(0),
            front: AtomicU64::new(1),
            deaf: Mutex::default(),
            slow: AtomicU64::new(0),
            refuse_next: AtomicBool::new(false),
            terminal_after: AtomicU64::new(0),
            terminals: AtomicUsize::new(0),
            first: AtomicUsize::new(usize::MAX),
            before_page: Mutex::default(),
        });
        tokio::spawn(fake.clone().accept());
        fake
    }

    /// Shows a new code, as `kr pair` does.
    pub async fn code(&self) -> String {
        // All tests share one stand-in for our server. A phone gives its one proof to the oldest
        // computer whose code begins like the one that it was given, so no two may begin alike.
        static SHOWN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let offer = Arc::new(loop {
            let offer = Offer::new(self.key.public());
            if SHOWN.lock().unwrap().insert(offer.code().label().to_owned()) {
                break offer;
            }
        });
        Intro::new(&self.endpoint)
            .announce(&self.key, offer.code().label(), LIVES)
            .await
            .expect("announced");
        let code = offer.code().link();
        *self.offer.lock().unwrap() = Some(offer);
        code
    }

    /// What a machine still knows after it started again: its phones.
    pub fn remembers(&self, before: &Fake) {
        let phones = before.state.lock().unwrap().phones.clone();
        self.state.lock().unwrap().phones = phones;
    }

    pub fn done<R>(&self, look: impl FnOnce(&Done) -> R) -> R {
        look(&self.state.lock().unwrap().done)
    }

    /// The person removes the phone at the computer, which says so as it closes.
    pub fn remove_phones(&self) {
        self.state.lock().unwrap().phones.clear();
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.close(closed::NOT_PAIRED.into(), b"");
        }
    }

    /// Every connection breaks, as when the network goes.
    pub fn drop_connections(&self) {
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.close(0u32.into(), b"");
        }
    }

    /// How many connections from a phone it has taken.
    pub fn connections(&self) -> usize {
        self.connections.lock().unwrap().len()
    }

    /// Switched off: what is open ends, and nothing answers from now on.
    pub async fn off(&self) {
        self.endpoint.close().await;
    }

    /// The connections that are open stay open and say nothing more.
    pub fn go_deaf(&self) {
        let open = self.connections.lock().unwrap().iter().map(Connection::stable_id).collect();
        *self.deaf.lock().unwrap() = open;
    }

    pub fn another_program(&self) {
        self.front.fetch_add(1, Ordering::SeqCst);
        self.say_program();
    }

    /// As of a session that doesn't answer the computer yet.
    pub fn unknown_program(&self) {
        self.front.store(0, Ordering::SeqCst);
        self.say_program();
    }

    /// The phone doesn't hear of it yet.
    pub fn another_program_quietly(&self) {
        self.front.fetch_add(1, Ordering::SeqCst);
    }

    pub fn say_program(&self) {
        let _ = self.events.send(Event::Session { session: self.session() });
    }

    pub fn ask(&self, id: &str) {
        let ask = Ask {
            id: id.into(),
            session: SESSION.into(),
            app: "claude".into(),
            app_name: "Claude Code".into(),
            folder: "/home/me".into(),
            since: 1,
            what: AskWhat::Permission {
                title: "Run a command".into(),
                detail: "npm install".into(),
                detail_is: DetailIs::Command,
                why: None,
                diff: None,
                always: Vec::new(),
            },
            partly_shown: false,
            see_first: false,
            changed: String::new(),
        };
        self.state.lock().unwrap().asks.push(ask.clone());
        let _ = self.events.send(Event::Ask { ask });
    }

    /// The program in the session prints something.
    pub fn print(&self, bytes: &[u8]) {
        self.state.lock().unwrap().output.extend_from_slice(bytes);
        let _ = self.output.send(());
    }

    pub fn put(&self, what: What) {
        let mut state = self.state.lock().unwrap();
        let place = state.items.len() as u64 + 1;
        let item = Item { id: format!("i{place}"), rev: place, place, at: place, what, from: None };
        state.items.push(item.clone());
        let _ = self.events.send(Event::Items {
            session: SESSION.into(),
            epoch: "e1".into(),
            fresh: false,
            older: false,
            items: vec![item],
        });
    }

    /// An item that is there already changes.
    pub fn change(&self, place: u64, what: What) {
        let mut state = self.state.lock().unwrap();
        let rev = state.items.iter().map(|item| item.rev).max().unwrap_or(0) + 1;
        let item = &mut state.items[place as usize - 1];
        *item = Item { what, rev, ..item.clone() };
        let _ = self.events.send(Event::Items {
            session: SESSION.into(),
            epoch: "e1".into(),
            fresh: false,
            older: false,
            items: vec![item.clone()],
        });
    }

    pub fn say_event(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn start_anew(&self) -> Event {
        let last = self.item(9);
        let items = vec![Item { id: "new".into(), place: last.place + 10, ..last }];
        let (session, epoch) = (SESSION.into(), "e2".into());
        Event::Items { session, epoch, fresh: true, older: true, items }
    }

    pub fn item(&self, place: usize) -> Item {
        self.state.lock().unwrap().items[place - 1].clone()
    }

    /// What was said of the first item before, which comes late.
    pub fn late(&self, what: What) {
        let item = Item { what, rev: 1, ..self.item(1) };
        let _ = self.events.send(Event::Items {
            session: SESSION.into(),
            epoch: "e1".into(),
            fresh: false,
            older: false,
            items: vec![item],
        });
    }

    /// The newest item is an agent's text and gets longer. A phone that connects anew gets all of it.
    pub fn more(&self, rev: u64, after: u64, text: &str) {
        let mut state = self.state.lock().unwrap();
        let item = state.items.last_mut().expect("an item");
        if let What::Wrote { text: here, .. } = &mut item.what
            && rev > item.rev
            && here.len() as u64 == after
        {
            here.push_str(text);
            item.rev = rev;
        }
        let _ = self.events.send(Event::More {
            session: SESSION.into(),
            epoch: "e1".into(),
            item: item.id.clone(),
            rev,
            after,
            text: text.into(),
        });
    }

    fn welcome(&self, pairing: String) -> Event {
        let machine = Machine {
            id: self.id.clone(),
            name: "Studio Mac".into(),
            os: Os::Mac,
            system: "macOS 27.2".into(),
            version: "0.1.0".into(),
            home: "/home/me".into(),
            can_show_windows: true,
            updating: false,
            settings: MachineSettings::default(),
        };
        let asks = self.state.lock().unwrap().asks.clone();
        let sessions = vec![self.session()];
        let (apps, removals) = (vec![], vec![]);
        Event::Welcome { wire: WIRE, pairing, machine, sessions, asks, apps, removals }
    }

    fn session(&self) -> Session {
        let front = self.front.load(Ordering::SeqCst);
        Session {
            id: SESSION.into(),
            title: "Claude Code".into(),
            // Claude Code comes and goes, over the shell.
            app: Some(if front % 2 == 1 { "claude" } else { "shell" }.into()),
            front,
            folder: "/home/me".into(),
            state: SessionState::Idle,
            line: String::new(),
            kind: if front % 2 == 1 { SessionKind::Agent } else { SessionKind::Shell },
            window: true,
            size: TermSize { cols: 80, rows: 24 },
            started: 1,
            active: 1,
            commands: Vec::new(),
            can_queue: false,
            detail: String::new(),
            password: None,
            takes_files: false,
            dark: None,
        }
    }

    async fn accept(self: Arc<Fake>) {
        while let Some(incoming) = self.endpoint.accept().await {
            if self.refuse_next.swap(false, Ordering::SeqCst) {
                incoming.refuse();
                continue;
            }
            let fake = self.clone();
            tokio::spawn(async move {
                let slow = fake.slow.load(Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(slow)).await;
                let Ok(connection) = incoming.await else { return };
                if connection.alpn() == PAIR_ALPN {
                    fake.pair(connection).await;
                } else {
                    fake.serve(connection).await;
                }
            });
        }
    }

    async fn pair(&self, connection: Connection) {
        let offer = self.offer.lock().unwrap().clone();
        let Some(offer) = offer else { return };
        offer
            .serve(
                &connection,
                "Studio Mac",
                || {},
                |phone| {
                    self.state.lock().unwrap().phones.insert(phone.key, phone.pairing.clone());
                    true
                },
            )
            .await;
    }

    async fn serve(self: Arc<Fake>, connection: Connection) {
        let pairing = self.state.lock().unwrap().phones.get(&connection.remote_id()).cloned();
        let Some(pairing) = pairing else {
            connection.close(closed::NOT_PAIRED.into(), b"");
            return;
        };
        kr_net::widen(&connection);
        self.connections.lock().unwrap().push(connection.clone());
        while let Ok((to, from)) = connection.accept_bi().await {
            let (fake, connection, pairing) = (self.clone(), connection.clone(), pairing.clone());
            tokio::spawn(async move {
                let mut from = Frames::new(from);
                match from.next::<Open>().await {
                    Ok(Some(Open::Control { .. })) => {
                        fake.control(connection, to, from, pairing).await
                    }
                    Ok(Some(Open::Terminal { from: at, size, screen, .. })) => {
                        fake.terminal(to, from, at, size, screen).await
                    }
                    Ok(Some(Open::Upload { name, size, id, .. })) => {
                        fake.upload(connection, to, from, name, size, id).await
                    }
                    Ok(Some(Open::Download { path })) => fake.download(connection, to, path).await,
                    Ok(Some(Open::Forward { port })) => fake.forward(to, from, port).await,
                    _ => {}
                }
            });
        }
    }

    async fn control(
        &self,
        connection: Connection,
        mut to: SendStream,
        mut from: Frames,
        pairing: String,
    ) {
        let mut events = self.events.subscribe();
        let welcome = kr_wire::frame(&self.welcome(pairing));
        let pause = Duration::from_millis(self.trickle.load(Ordering::SeqCst) / 8);
        for piece in welcome.chunks(welcome.len().div_ceil(8)) {
            tokio::time::sleep(pause).await;
            if to.write_all(piece).await.is_err() {
                return;
            }
        }
        loop {
            let deaf = self.deaf.lock().unwrap().contains(&connection.stable_id());
            tokio::select! {
                event = events.recv() => {
                    let Ok(event) = event else { return };
                    let deaf = self.deaf.lock().unwrap().contains(&connection.stable_id());
                    if !deaf && send(&mut to, &event).await.is_err() {
                        return;
                    }
                }
                request = from.next::<Request>() => {
                    let Ok(Some(request)) = request else { return };
                    if deaf || self.deaf.lock().unwrap().contains(&connection.stable_id()) {
                        continue;
                    }
                    if matches!(request.call, Call::Ping) {
                        while self.refuse_next.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                    if matches!(request.call, Call::Say { .. })
                        && self.killed.swap(false, Ordering::SeqCst)
                    {
                        let text = "That may not have gone through.".into();
                        let got = Got::No { failure: Failure { why: Why::Unsure, text } };
                        self.state.lock().unwrap().keys.extend(request.key.map(|key| (key, got)));
                        connection.close(0u32.into(), b"");
                        return;
                    }
                    let (got, then) = self.answer(&request);
                    if matches!(request.call, Call::Say { .. } | Call::Answer { .. })
                        && self.drop_before_reply.swap(false, Ordering::SeqCst)
                    {
                        connection.close(0u32.into(), b"");
                        return;
                    }
                    let mut before = None;
                    if matches!(request.call, Call::Older { .. }) {
                        before = self.before_page.lock().unwrap().take();
                    }
                    if let Some(event) = before
                        && send(&mut to, &event).await.is_err()
                    {
                        return;
                    }
                    if send(&mut to, &Event::Reply { id: request.id, got }).await.is_err() {
                        return;
                    }
                    if let Some(event) = then
                        && send(&mut to, &event).await.is_err()
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Does a call once for each key, as `kr` does.
    fn answer(&self, request: &Request) -> (Got, Option<Event>) {
        let known =
            request.key.as_ref().and_then(|k| self.state.lock().unwrap().keys.get(k).cloned());
        if let Some(got) = known {
            return (got, None);
        }
        let mut then = None;
        let got = match &request.call {
            Call::Follow { epoch, after, .. } => {
                let state = self.state.lock().unwrap();
                let fresh = epoch != "e1";
                let after = if fresh { 0 } else { *after };
                let mut items: Vec<Item> =
                    state.items.iter().filter(|i| i.rev > after).cloned().collect();
                let more = items.len().saturating_sub(self.first.load(Ordering::SeqCst));
                let older = fresh && more > 0;
                if older {
                    items.drain(..more);
                }
                let session = SESSION.into();
                let epoch = "e1".into();
                then = Some(Event::Items { session, epoch, fresh, older, items });
                Got::Done
            }
            Call::Older { before, .. } => {
                let state = self.state.lock().unwrap();
                let items = state.items.iter().filter(|i| i.place < *before).cloned().collect();
                Got::Items { items, older: false }
            }
            Call::Seen { .. } => {
                self.state.lock().unwrap().done.looked += 1;
                Got::Done
            }
            Call::Say { front, .. } if *front != self.front.load(Ordering::SeqCst) => {
                self.state.lock().unwrap().done.refused += 1;
                Got::No {
                    failure: Failure {
                        why: Why::NotNow,
                        text: "Another program is in front now.".into(),
                    },
                }
            }
            Call::Say { text, .. } => {
                self.state.lock().unwrap().done.said.push(text.clone());
                self.put(What::Said {
                    text: text.clone(),
                    files: Vec::new(),
                    queued: false,
                    held: false,
                });
                Got::Done
            }
            Call::Answer { ask, answer } => {
                let mut state = self.state.lock().unwrap();
                match state.asks.iter().position(|a| &a.id == ask) {
                    Some(at) => {
                        state.asks.remove(at);
                        state.done.answered.push((ask.clone(), answer.clone()));
                        let over = AskOver::Answered { by: None, reply: "Allowed".into() };
                        let _ = self.events.send(Event::AskOver { ask: ask.clone(), over });
                        Got::Done
                    }
                    None => Got::No {
                        failure: Failure {
                            why: Why::AlreadyAnswered,
                            text: "Already answered: Allowed".into(),
                        },
                    },
                }
            }
            Call::Leave { pairing } => {
                self.state.lock().unwrap().done.left.push(pairing.clone());
                Got::Done
            }
            Call::SetPush { pass, finished } => {
                let mut state = self.state.lock().unwrap();
                state.done.passes.push(pass.clone());
                state.done.finished.push(*finished);
                Got::Done
            }
            Call::Output { .. } => Got::Text { text: "all of it".into() },
            _ => Got::Done,
        };
        if let Some(key) = &request.key {
            self.state.lock().unwrap().keys.insert(key.clone(), got.clone());
        }
        (got, then)
    }

    async fn terminal(
        &self,
        mut to: SendStream,
        mut from: Frames,
        at: Option<u64>,
        size: TermSize,
        screen: String,
    ) {
        let mut more = self.output.subscribe();
        self.terminals.fetch_add(1, Ordering::SeqCst);
        let after = self.terminal_after.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(after)).await;
        if send(&mut to, &Opened::Terminal { size }).await.is_err() {
            return;
        }
        let mut next = at.unwrap_or(0) as usize;
        loop {
            let output = self.state.lock().unwrap().output[next..].to_vec();
            if !output.is_empty() {
                let offset = next as u64;
                next += output.len();
                let frame = Term::Output { offset, bytes: output };
                if send_term(&mut to, &frame).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                changed = more.recv() => if changed.is_err() { return },
                frame = from.term() => match frame {
                    Ok(Some(Term::Input { number, bytes })) => {
                        let new = {
                            let mut state = self.state.lock().unwrap();
                            let last = state.typed_up_to.entry(screen.clone()).or_default();
                            let new = number > *last;
                            *last = number.max(*last);
                            if new {
                                state.done.typed.extend_from_slice(&bytes);
                            }
                            new
                        };
                        if new {
                            self.print(&bytes);
                        }
                        if send_term(&mut to, &Term::Typed { number }).await.is_err() {
                            return;
                        }
                    }
                    Ok(Some(Term::Seen { offset })) => {
                        self.state.lock().unwrap().done.seen = offset;
                    }
                    Ok(Some(_)) => {}
                    _ => return,
                },
            }
        }
    }

    async fn upload(
        &self,
        connection: Connection,
        mut to: SendStream,
        from: Frames,
        name: String,
        size: u64,
        id: String,
    ) {
        let mut from = from.into_stream();
        let known = self.state.lock().unwrap().uploaded.get(&id).cloned();
        if let Some(file) = known {
            let _ = from.stop(0u32.into());
            if send(&mut to, &Opened::Uploaded { file }).await.is_ok() {
                let _ = to.finish();
            }
            return;
        }
        let mut bytes = Vec::new();
        let mut chunk = vec![0; 64 * 1024];
        while let Ok(Some(n)) = from.read(&mut chunk).await {
            bytes.extend_from_slice(&chunk[..n]);
            let drop_at = self.drop_upload_at.load(Ordering::SeqCst);
            if drop_at != 0 && bytes.len() >= drop_at {
                self.drop_upload_at.store(0, Ordering::SeqCst);
                connection.close(0u32.into(), b"");
                return;
            }
        }
        if bytes.len() as u64 != size {
            return;
        }
        self.state.lock().unwrap().done.uploads.push((name.clone(), bytes));
        let file = FileRef { path: format!("/tmp/{name}"), name, size, mime: String::new() };
        self.state.lock().unwrap().uploaded.insert(id, file.clone());
        if self.drop_upload_reply.swap(false, Ordering::SeqCst) {
            connection.close(0u32.into(), b"");
            return;
        }
        if send(&mut to, &Opened::Uploaded { file }).await.is_ok() {
            let _ = to.finish();
        }
    }

    /// Any uploaded file can be downloaded by its path.
    async fn download(&self, connection: Connection, mut to: SendStream, path: String) {
        let found = self.done(|done| {
            done.uploads.iter().find(|(name, _)| path == format!("/tmp/{name}")).cloned()
        });
        let Some((name, bytes)) = found else {
            let failure = Failure { why: Why::Gone, text: "That file is gone.".into() };
            let _ = send(&mut to, &Opened::No { failure }).await;
            let _ = to.finish();
            return;
        };
        let file = FileRef { path, name, size: bytes.len() as u64, mime: String::new() };
        if send(&mut to, &Opened::Sending { file }).await.is_ok() {
            let drop_at = self.drop_download_at.swap(0, Ordering::SeqCst);
            if drop_at != 0 {
                let _ = to.write_all(&bytes[..drop_at]).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                connection.close(0u32.into(), b"");
                return;
            }
            let _ = to.write_all(&bytes).await;
            let _ = to.finish();
        }
    }

    async fn forward(&self, mut to: SendStream, from: Frames, port: u16) {
        let served = self.served_at.lock().unwrap().filter(|served| served.0 == port);
        let port = served.map_or(port, |served| served.1);
        let Ok(tcp) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
            let failure = Failure { why: Why::NothingThere, text: "Nothing listens there.".into() };
            let _ = send(&mut to, &Opened::No { failure }).await;
            let _ = to.finish();
            return;
        };
        if send(&mut to, &Opened::Forwarding).await.is_err() {
            return;
        }
        let mut tcp = tcp;
        let mut stream = tokio::io::join(from.into_stream(), to);
        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
    }
}

/// A web server that answers every request with the same page.
pub async fn page() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("bound").port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 2048];
                if socket.read(&mut request).await.is_ok_and(|n| n > 0) {
                    let body = "hello from the machine";
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
            });
        }
    });
    port
}

#[allow(dead_code)]
pub const CODE_LIVES: Duration = LIVES;
