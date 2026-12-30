// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A port of a machine's localhost on this phone's loopback. Each TCP connection here is one stream
//! to the machine, so WebSockets and event streams pass through as they are.
//!
//! Any app on a phone can connect to its loopback. Only what was let in gets through: the address
//! that [`WebApp::url`] gives holds a secret, which the web view gets back as a cookie. A request
//! that names another host is refused, as one from a page that points its own name here.
//!
//! A web view that can be told to use a proxy for "localhost" uses the port as that instead
//! ([`WebApp::proxy`]). Then every port that a page asks for is the machine's, and none the
//! phone's. Such a request has to show the proxy's password, and name the phone itself: nothing
//! goes anywhere else.

use crate::shared::Shared;
use crate::store::random_name;
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::Connection;
use kr_net::{Frames, send};
use kr_wire::{Open, Opened};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

const REACH: Duration = Duration::from_secs(10);
/// More connections than a web view opens to one address.
const MOST: usize = 64;
/// The path under which the secret comes.
const KNOCK: &str = "/.kalareach/";
/// The longest start of a request that is looked at.
const HEAD: usize = 64 * 1024;
/// A web view connects ahead of time and may ask only later.
const FIRST_WORD: Duration = Duration::from_secs(30);
/// How long the web view is left waiting on what the machine's connection broke under, once the
/// machine is back: the app loads the page anew in that time.
const HOLD: Duration = Duration::from_secs(2);
/// How long the app waits for the machine before it says that the page didn't finish.
const BACK: Duration = Duration::from_secs(20);
/// How long a port stays ours after its screen is done with it, so that what a page still sends
/// as it goes ends here, not with whoever takes the port.
const LINGER: Duration = Duration::from_secs(10);

/// The name of the web view's data store for a machine, so that cookies and what pages keep don't
/// pass from one machine to another. A UUID, the same for as long as the machine has its key.
#[uniffi::export]
pub fn web_store(machine: String) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, machine.as_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&digest.as_ref()[..16]);
    // Version 8 of RFC 9562: made in one's own way.
    id[6] = id[6] & 0x0f | 0x80;
    id[8] = id[8] & 0x3f | 0x80;
    let hex = data_encoding::HEXLOWER.encode(&id);
    let (a, b, c) = (&hex[..8], &hex[8..12], &hex[12..16]);
    format!("{a}-{b}-{c}-{}-{}", &hex[16..20], &hex[20..])
}

/// How a web view uses a [`WebApp`] as its proxy: on this phone's loopback, with this name and
/// password.
#[derive(uniffi::Record)]
pub struct WebProxy {
    pub port: u16,
    pub name: String,
    pub password: String,
    /// What the proxy calls itself when it asks. Only the address `first` is asked under it, so
    /// no server can know it: a web view that is asked under this name is asked by the proxy, and
    /// gives the password to nobody else.
    pub realm: String,
    /// What the web view loads first, through the proxy. It is asked for the password, and then
    /// sent on to the page: every request after it has the password with it.
    pub first: String,
}

/// The name a web view gives the proxy.
const PROXY_NAME: &str = "kalareach";
/// The name under which a web view first asks its proxy.
const FIRST: &str = "kalareach.localhost";

/// A port of a machine, on this phone, until it is dropped.
#[derive(uniffi::Object)]
pub struct WebApp {
    /// The port here.
    local: u16,
    secret: String,
    password: String,
    realm: String,
    /// The task that serves the port, until the app is done with it.
    serving: std::sync::Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Shared>,
    machine: String,
    /// The port on the machine.
    port: u16,
    /// The last connection that broke under something carried here. Kept, because its
    /// `stable_id` is an address that a newer one could otherwise get.
    cuts: Mutex<watch::Receiver<Option<Connection>>>,
}

#[uniffi::export]
impl WebApp {
    /// The address to load in the web view for a page of the web app, such as "/" or
    /// "/admin?tab=2". It lets the web view in and sends it on to the page.
    pub fn url(&self, path: String) -> String {
        let path = path.trim_start_matches('/');
        format!("http://localhost:{}{KNOCK}{}/{path}", self.local, self.secret)
    }

    /// For a web view that is to use this as its proxy for every "localhost" address, and then
    /// loads them by their own names. `path` is the page to show, as for [`WebApp::url`].
    pub fn proxy(&self, path: String) -> WebProxy {
        let path = path.trim_start_matches('/');
        WebProxy {
            port: self.local,
            name: PROXY_NAME.into(),
            password: self.password.clone(),
            realm: self.realm.clone(),
            first: format!("http://{FIRST}{KNOCK}{}/{path}", self.password),
        }
    }

    /// Waits until the connection to the machine broke under something this port was carrying:
    /// a page that was still loading is then not whole. False once the port is closed: by
    /// [`WebApp::stop`], or because something else on the phone has it now.
    pub async fn cut(&self) -> bool {
        self.cuts.lock().await.changed().await.is_ok()
    }

    /// Waits until the machine can be reached again. False if that takes too long.
    pub async fn back(&self) -> bool {
        let (shared, machine) = (self.shared.clone(), self.machine.clone());
        let reached = self
            .shared
            .handle
            .spawn(async move { shared.connection(&machine, BACK, || false).await.is_ok() });
        reached.await.unwrap_or(false)
    }

    /// The app is done with it. It closes a little later, or at once when a new one for the same
    /// port of the machine takes its place.
    pub fn stop(&self) {
        let Some(serving) = lock(&self.serving).take() else { return };
        let end = serving.abort_handle();
        self.shared.handle.spawn(async move {
            sleep(LINGER).await;
            end.abort();
        });
        let mut closing = lock(&self.shared.closing);
        closing.retain(|closing| !closing.serving.is_finished());
        closing.push(Closing { machine: self.machine.clone(), port: self.port, serving });
    }
}

impl Drop for WebApp {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A port that the app is done with, not yet closed.
pub(crate) struct Closing {
    machine: String,
    port: u16,
    serving: JoinHandle<()>,
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Closes what the app was done with for this port of the machine, so that the next one gets the
/// same port here, and the page the same address.
async fn take_over(shared: &Shared, machine: &str, port: u16) {
    let closing: Vec<_> = {
        let mut closing = lock(&shared.closing);
        let same = |closing: &mut Closing| closing.machine == machine && closing.port == port;
        closing.extract_if(.., same).collect()
    };
    for closing in closing {
        closing.serving.abort();
        // Over only once its listeners are dropped.
        let _ = closing.serving.await;
    }
}

/// Both loopback addresses, because "localhost" may mean either to the web view.
struct Listeners {
    v4: TcpListener,
    v6: Option<TcpListener>,
}

impl Listeners {
    async fn bind(port: u16) -> io::Result<Listeners> {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = v4.local_addr()?.port();
        let v6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(v6) => Some(v6),
            // Something else has the port there, and it would get the web view's requests.
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
            // A phone without IPv6 on loopback.
            Err(_) => None,
        };
        Ok(Listeners { v4, v6 })
    }

    /// A port that is free on both.
    async fn anywhere() -> io::Result<Listeners> {
        let mut bound = Listeners::bind(0).await;
        for _ in 0..4 {
            if bound.is_ok() {
                break;
            }
            bound = Listeners::bind(0).await;
        }
        bound
    }

    async fn accept(&self) -> std::io::Result<TcpStream> {
        let v6 = async {
            match &self.v6 {
                Some(v6) => v6.accept().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            accepted = self.v4.accept() => accepted.map(|(stream, _)| stream),
            accepted = v6 => accepted.map(|(stream, _)| stream),
        }
    }
}

pub(crate) async fn open(
    shared: Arc<Shared>,
    machine: String,
    port: u16,
) -> Result<Arc<WebApp>, Trouble> {
    // Say now if nothing is there, not when the page fails to load.
    let connection = shared.connection(&machine, REACH, || false).await?;
    let gone = Trouble::unreachable(&shared.model().name_of(&machine));
    match timeout(REACH, forward(&connection, port, &[])).await {
        Ok(Ok(_)) => {}
        Ok(Err(Some(trouble))) => return Err(trouble),
        _ => return Err(gone),
    }
    take_over(&shared, &machine, port).await;
    // The same number as on the machine, so that the app's own addresses work. Another one if
    // something on the phone has it.
    let listeners = match Listeners::bind(port).await {
        Ok(listeners) => listeners,
        Err(_) => Listeners::anywhere()
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a port."))?,
    };
    let local = listeners
        .v4
        .local_addr()
        .map_err(|_| Trouble::here("This phone couldn't open a port."))?
        .port();
    let (secret, password, realm) = (random_name(), random_name(), random_name());
    let (cut, cuts) = watch::channel(None);
    let door = Arc::new(Door {
        machine: machine.clone(),
        port,
        local,
        secret: secret.clone(),
        password: password.clone(),
        realm: realm.clone(),
        cut,
    });
    let serving = shared.handle.spawn(serve(shared.clone(), door, listeners));
    let serving = std::sync::Mutex::new(Some(serving));
    let cuts = Mutex::new(cuts);
    Ok(Arc::new(WebApp { local, secret, password, realm, serving, shared, machine, port, cuts }))
}

/// Where a connection to the phone's port goes, and what it has to show.
struct Door {
    machine: String,
    /// The port on the machine, and the one here.
    port: u16,
    local: u16,
    secret: String,
    password: String,
    realm: String,
    cut: watch::Sender<Option<Connection>>,
}

async fn serve(shared: Arc<Shared>, door: Arc<Door>, first: Listeners) {
    let mut listeners = Some(first);
    let mut active = shared.active.subscribe();
    let mut carried = JoinSet::new();
    let mut away = false;
    loop {
        // Away, nobody is served. The port stays ours all the same: an app that took it would get
        // the web view's next request, and the cookie with it.
        let front = *active.borrow_and_update();
        if !front {
            carried.abort_all();
        } else if away && !cfg!(target_os = "android") {
            // An iPhone may have taken the socket from under us meanwhile. A new one, at once.
            // Android leaves it, and the port is never free.
            listeners = None;
        }
        away = !front;
        let Some(open) = &listeners else {
            match Listeners::bind(door.local).await {
                Ok(bound) => listeners = Some(bound),
                // Something else has the port now, and the web view's next request with it. What
                // that request shows must open nothing afterwards, so this door ends.
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => return,
                Err(_) => sleep(Duration::from_secs(1)).await,
            }
            continue;
        };
        tokio::select! {
            accepted = open.accept() => match accepted {
                Ok(stream) if front && carried.len() < MOST => {
                    carried.spawn(carry(shared.clone(), door.clone(), stream));
                }
                Ok(_) => {}
                Err(_) => listeners = None,
            },
            changed = active.changed() => if changed.is_err() {
                return;
            },
            Some(_) = carried.join_next() => {}
        }
    }
}

/// What the start of a request says about who sends it.
#[derive(Debug, PartialEq)]
enum Visit {
    /// It brings the secret: give it the cookie and send it to this page.
    Knock(String),
    /// It has the cookie.
    Known,
    /// The first address of a web view that has this as its proxy, without the password yet.
    Challenge,
    /// The same with it: send it on to this page.
    First(String),
    /// From that web view: a tunnel to this port of the machine.
    Tunnel(u16),
    /// Likewise one request for this port: its head as the machine's server gets it, and how long
    /// its body is.
    Proxied(u16, Vec<u8>, u64),
    /// Likewise, but its body doesn't say how long it is, so it can't be told from a next request.
    Unmeasured,
    Stranger,
}

fn visit(head: &[u8], door: &Door) -> Visit {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.trim_end_matches("\r\n").split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let headers: Vec<(&str, &str)> = lines.filter_map(|line| line.split_once(':')).collect();
    let header = |wanted: &'static str| {
        let found = headers.iter().filter(move |(name, _)| name.eq_ignore_ascii_case(wanted));
        found.map(|(_, value)| value.trim())
    };
    // What a proxy gets: a tunnel to open, or a whole address to ask for.
    let asked = match method {
        "CONNECT" => Some((target, None)),
        _ => target.strip_prefix("http://").map(|rest| {
            let end = rest.find(['/', '?']).unwrap_or(rest.len());
            (&rest[..end], Some(&rest[end..]))
        }),
    };
    if let Some((authority, path)) = asked {
        let password = format!("{PROXY_NAME}:{}", door.password);
        let password = format!("Basic {}", data_encoding::BASE64.encode(password.as_bytes()));
        let proven = header("proxy-authorization").any(|value| value == password);
        if authority == FIRST
            && let Some(page) = path.and_then(|path| knock(path, &door.password))
        {
            let page = format!("http://localhost:{}/{page}", door.port);
            return if proven { Visit::First(page) } else { Visit::Challenge };
        }
        let (name, port) = split_port(authority);
        // The first address's own name never goes on to the machine, whatever else it asks for:
        // a page served under it could keep a worker there, which would see later passwords.
        if !proven || name.eq_ignore_ascii_case(FIRST) {
            return Visit::Stranger;
        }
        let port = match port {
            Some(port) => port.parse().ok(),
            None => path.map(|_| 80),
        };
        let Some(port) = port.filter(|&port| port != 0 && is_phone(name)) else {
            return Visit::Stranger;
        };
        let Some(path) = path else { return Visit::Tunnel(port) };
        if header("transfer-encoding").next().is_some() {
            return Visit::Unmeasured;
        }
        // A web view says how long a body is, when it sends one at all over HTTP/1.1.
        let body = header("content-length").next().and_then(|length| length.parse().ok());
        return Visit::Proxied(port, for_the_server(head, method, path), body.unwrap_or(0));
    }
    if !header("host").next().is_some_and(|host| names_us(host, door.local)) {
        return Visit::Stranger;
    }
    if let Some(page) = knock(target, &door.secret) {
        // One slash, or the browser would take what follows for another host.
        return Visit::Knock(format!("/{}", page.trim_start_matches(['/', '\\'])));
    }
    let cookie = format!("kalareach-{}={}", door.local, door.secret);
    let known = header("cookie").any(|value| value.split(';').any(|one| one.trim() == cookie));
    if known { Visit::Known } else { Visit::Stranger }
}

/// The page that a path asks for, when it starts by knocking with `secret`.
fn knock<'a>(path: &'a str, secret: &str) -> Option<&'a str> {
    path.strip_prefix(KNOCK)?.strip_prefix(secret)?.strip_prefix('/')
}

/// The head of a proxied request as a server gets it: without the name in its target, and without
/// what was said to the proxy.
fn for_the_server(head: &[u8], method: &str, path: &str) -> Vec<u8> {
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut sent = format!("{method} {slash}{path} HTTP/1.1\r\n").into_bytes();
    let mine: [&[u8]; 4] =
        [b"proxy-authorization", b"proxy-connection", b"connection", b"keep-alive"];
    for line in head.split(|&byte| byte == b'\n').skip(1) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let name = line.split(|&byte| byte == b':').next().unwrap_or_default();
        if !line.is_empty() && !mine.iter().any(|one| name.eq_ignore_ascii_case(one)) {
            sent.extend_from_slice(line);
            sent.extend_from_slice(b"\r\n");
        }
    }
    // One request for each connection, so that the next one says anew where it goes.
    sent.extend_from_slice(b"connection: close\r\n\r\n");
    sent
}

/// Whether a `Host` header names this port on this phone.
fn names_us(host: &str, local: u16) -> bool {
    let (name, port) = split_port(host);
    let port = port.map_or(Some(80), |port| port.parse().ok());
    matches!(name, "localhost" | "127.0.0.1" | "[::1]") && port == Some(local)
}

/// The name in "name:port", and the port when one is given.
fn split_port(authority: &str) -> (&str, Option<&str>) {
    match authority.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => (name, Some(port)),
        _ => (authority, None),
    }
}

/// Whether a name or address means the one who asks: a web view would reach this phone by it.
fn is_phone(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    match name.trim_start_matches('[').trim_end_matches(']').parse() {
        Ok(IpAddr::V4(address)) => address.is_loopback() || address.is_unspecified(),
        Ok(IpAddr::V6(address)) => {
            address.is_loopback()
                || address.is_unspecified()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|address| address.is_loopback() || address.is_unspecified())
        }
        Err(_) => false,
    }
}

/// Reads up to the end of the request's headers. Gives what it read, which goes on to the machine.
async fn head(tcp: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let mut part = [0; 4096];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = tcp.read(&mut part).await.ok()?;
        if read == 0 || head.len() + read > HEAD {
            return None;
        }
        head.extend_from_slice(&part[..read]);
    }
    Some(head)
}

/// Answers a request here, and closes.
async fn reply(tcp: &mut TcpStream, status: &str, headers: &str, text: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\n{headers}content-type: text/plain; charset=utf-8\r\n\
         content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = tcp.write_all(reply.as_bytes()).await;
    let _ = tcp.shutdown().await;
}

/// The web view's side of a carried connection. It notes whether a form waits for its reply.
struct View {
    tcp: TcpStream,
    form: bool,
    /// For a request through the proxy, how much of its body is still to come. After it the web
    /// view may not say more here: the next request has to name its port again.
    left: Option<u64>,
}

/// Whether these bytes begin a request, and not for instance a WebSocket's next message.
fn is_request(bytes: &[u8]) -> bool {
    only_asks(bytes) || sends_a_form(bytes)
}

/// Whether a request that begins like this only asks, and may be sent again.
fn only_asks(request: &[u8]) -> bool {
    let methods: [&[u8]; 3] = [b"GET ", b"HEAD ", b"OPTIONS "];
    methods.iter().any(|method| request.starts_with(method))
}

/// Whether these bytes begin a request that changes something where it arrives. A web view sends
/// "patch" as a page wrote it.
fn sends_a_form(bytes: &[u8]) -> bool {
    let methods: [&[u8]; 4] = [b"POST ", b"PUT ", b"PATCH ", b"DELETE "];
    let starts = |method: &&[u8]| {
        bytes.get(..method.len()).is_some_and(|start| start.eq_ignore_ascii_case(method))
    };
    methods.iter().any(starts)
}

impl AsyncRead for View {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.tcp).poll_read(cx, buf))?;
        self.form |= sends_a_form(&buf.filled()[before..]);
        let read = (buf.filled().len() - before) as u64;
        if let Some(left) = &mut self.left {
            // A server that didn't close: the connection ends here, and nothing of the next
            // request goes on. The web view asks again on a new one.
            let Some(rest) = left.checked_sub(read) else {
                buf.set_filled(before);
                return Poll::Ready(Err(io::Error::other("another request")));
            };
            *left = rest;
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for View {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let sent = ready!(Pin::new(&mut self.tcp).poll_write(cx, data))?;
        // "100 Continue" and its like aren't the reply that a form waits for.
        self.form &= sent == 0 || data.starts_with(b"HTTP/1.1 1");
        Poll::Ready(Ok(sent))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

/// The machine's connection broke under what `view` was carrying.
async fn broke(
    shared: &Shared,
    door: &Door,
    connection: Connection,
    mut view: View,
) -> Option<TcpStream> {
    // The app closed it itself by going to the back: nothing broke.
    if !*shared.active.borrow() {
        return None;
    }
    // Once for each connection, however many requests it carried.
    door.cut.send_if_modified(|last| {
        let new = last.as_ref().is_none_or(|last| last.stable_id() != connection.stable_id());
        if new {
            *last = Some(connection);
        }
        new
    });
    if view.form {
        // Closed without a word, the web view would send the form again by itself.
        let words = "The connection broke while this was sent. \
                     Check whether it arrived before you send it again.";
        reply(&mut view.tcp, "502 Bad Gateway", "", words).await;
        return None;
    }
    // The app loads the page anew once the machine is back. Closed before that, the socket would
    // read as a page that ended, or one that failed.
    let back = async {
        let _ = shared.connection(&door.machine, BACK, || false).await;
        sleep(HOLD).await;
    };
    let mut next = [0; 8];
    tokio::select! {
        // Nothing of a new request has left the phone yet, so the next stream takes it.
        read = view.tcp.peek(&mut next) => {
            read.is_ok_and(|read| is_request(&next[..read])).then_some(view.tcp)
        }
        () = back => None,
    }
}

type Pipe = tokio::io::Join<kr_net::iroh::endpoint::RecvStream, kr_net::iroh::endpoint::SendStream>;

/// A stream to the port, with `early` sent along at once. `Err(None)` when the connection broke.
async fn forward(
    connection: &Connection,
    port: u16,
    early: &[u8],
) -> Result<Pipe, Option<Trouble>> {
    let (mut to, from) = connection.open_bi().await.map_err(|_| None)?;
    // Behind what is typed and tapped, and beside a file on its way: a page that never stops
    // sending must not keep a file from leaving.
    let _ = to.set_priority(-1);
    send(&mut to, &Open::Forward { port }).await.map_err(|_| None)?;
    to.write_all(early).await.map_err(|_| None)?;
    let mut from = Frames::new(from);
    match from.next::<Opened>().await {
        Ok(Some(Opened::Forwarding)) => Ok(tokio::io::join(from.into_stream(), to)),
        Ok(Some(Opened::No { failure })) => Err(Some(failure.into())),
        _ => Err(None),
    }
}

async fn carry(shared: Arc<Shared>, door: Arc<Door>, mut tcp: TcpStream) {
    // A request that comes on a socket held through a break is carried anew.
    while let Some(again) = stream(&shared, &door, tcp).await {
        tcp = again;
    }
}

/// Carries what the web view's socket says over one stream to the machine. Gives the socket back
/// when another request waits on it that the stream couldn't take any more.
async fn stream(shared: &Shared, door: &Door, mut tcp: TcpStream) -> Option<TcpStream> {
    let Ok(Some(start)) = timeout(FIRST_WORD, head(&mut tcp)).await else { return None };
    // `head` has found it.
    let end = start.windows(4).position(|end| end == b"\r\n\r\n").map_or(start.len(), |at| at + 4);
    let mut tunnel = false;
    let mut port = door.port;
    let mut request = None;
    let mut left = None;
    // Each app's connections are its own, so the first request speaks for the ones that follow.
    match visit(&start[..end], door) {
        Visit::Known => {}
        Visit::First(page) => {
            reply(&mut tcp, "303 See Other", &format!("location: {page}\r\n"), "").await;
            return None;
        }
        Visit::Tunnel(to) => {
            tunnel = true;
            port = to;
            request = Some(start[end..].to_vec());
        }
        Visit::Proxied(to, mut whole, body) => {
            port = to;
            let here = &start[end..];
            // Only this request, whatever else came with it.
            left = Some(body.checked_sub(here.len() as u64)?);
            whole.extend_from_slice(here);
            request = Some(whole);
        }
        Visit::Unmeasured => {
            reply(&mut tcp, "411 Length Required", "", "This upload can’t be sent from a phone.")
                .await;
            return None;
        }
        Visit::Challenge => {
            let ask = format!("proxy-authenticate: Basic realm=\"{}\"\r\n", door.realm);
            reply(&mut tcp, "407 Proxy Authentication Required", &ask, "Open this in KalaReach.")
                .await;
            return None;
        }
        Visit::Knock(page) => {
            let headers = format!(
                "location: {page}\r\nset-cookie: kalareach-{}={}; Path=/; HttpOnly; SameSite=Lax\r\n",
                door.local, door.secret
            );
            reply(&mut tcp, "303 See Other", &headers, "").await;
            return None;
        }
        Visit::Stranger => {
            reply(&mut tcp, "403 Forbidden", "", "Open this in KalaReach.").await;
            return None;
        }
    }
    let start = request.unwrap_or(start);
    // A request that only asks can go along with the stream, and spare a round trip: one through a
    // proxy has a connection, and so a stream, of its own. Only such a request, because it goes
    // again when the connection turns out to be gone.
    let early = if !tunnel && only_asks(&start) { &start[..] } else { &[][..] };
    let reached = async {
        loop {
            let connection =
                shared.connection(&door.machine, REACH, || false).await.map_err(Some)?;
            match timeout(REACH, forward(&connection, port, early)).await.map_err(|_| None)? {
                // Gone while the stream was made: what may have left only asks, so the next one
                // takes the request.
                Err(None) if connection.close_reason().is_some() => {}
                pipe => return pipe.map(|pipe| (connection, pipe)),
            }
        }
    };
    match timeout(BACK, reached).await.unwrap_or(Err(None)) {
        Ok((connection, mut pipe)) => {
            if tunnel {
                let open = b"HTTP/1.1 200 Connection established\r\n\r\n";
                tcp.write_all(open).await.ok()?;
            }
            // What a tunnel carries isn't a request yet; `View` looks at each part of it.
            let mut view = View { form: !tunnel && !only_asks(&start), left, tcp };
            if !early.is_empty() || pipe.write_all(&start).await.is_ok() {
                let _ = tokio::io::copy_bidirectional(&mut view, &mut pipe).await;
            }
            if connection.close_reason().is_some() {
                let again = broke(shared, door, connection, view).await;
                // Inside a tunnel the next request no longer says where it goes.
                return again.filter(|_| !tunnel);
            }
        }
        Err(trouble) => {
            let text = trouble.map_or_else(|| "The connection broke.".into(), |t| t.to_string());
            reply(&mut tcp, "502 Bad Gateway", "", &text).await;
        }
    }
    None
}
