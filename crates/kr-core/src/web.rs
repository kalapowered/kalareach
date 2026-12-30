// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A port of a machine's localhost on this phone's loopback. Each TCP connection here is one stream
//! to the machine, so WebSockets and event streams pass through as they are.
//!
//! Any app on a phone can connect to its loopback. Only what was let in gets through: the address
//! that [`WebApp::url`] gives holds a secret, which the web view gets back as a cookie. A request
//! that names another host is refused, as one from a page that points its own name here.

use crate::shared::Shared;
use crate::store::random_name;
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::Connection;
use kr_net::{Frames, send};
use kr_wire::{Open, Opened};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, watch};
use tokio::task::{AbortHandle, JoinSet};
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

/// A port of a machine, on this phone, until it is dropped.
#[derive(uniffi::Object)]
pub struct WebApp {
    port: u16,
    secret: String,
    serving: AbortHandle,
    shared: Arc<Shared>,
    machine: String,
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
        format!("http://localhost:{}{KNOCK}{}/{path}", self.port, self.secret)
    }

    /// Waits until the connection to the machine broke under something this port was carrying:
    /// a page that was still loading is then not whole. False once the port is closed.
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

    pub fn stop(&self) {
        self.serving.abort();
    }
}

impl Drop for WebApp {
    fn drop(&mut self) {
        self.stop();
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
    match timeout(REACH, forward(&connection, port)).await {
        Ok(Ok(_)) => {}
        Ok(Err(Some(trouble))) => return Err(trouble),
        _ => return Err(gone),
    }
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
    let secret = random_name();
    let (cut, cuts) = watch::channel(None);
    let door =
        Arc::new(Door { machine: machine.clone(), port, local, secret: secret.clone(), cut });
    let serving = shared.handle.spawn(serve(shared.clone(), door, listeners));
    let serving = serving.abort_handle();
    Ok(Arc::new(WebApp { port: local, secret, serving, shared, machine, cuts: Mutex::new(cuts) }))
}

/// Where a connection to the phone's port goes, and what it has to show.
struct Door {
    machine: String,
    /// The port on the machine, and the one here.
    port: u16,
    local: u16,
    secret: String,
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
        } else if away {
            // A phone may have taken the socket from under us meanwhile. A new one, at once.
            listeners = None;
        }
        away = !front;
        let Some(open) = &listeners else {
            listeners = Listeners::bind(door.local).await.ok();
            if listeners.is_none() {
                sleep(Duration::from_secs(1)).await;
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
    Known,
    Stranger,
}

fn visit(head: &str, door: &Door) -> Visit {
    let mut lines = head.split("\r\n");
    let target = lines.next().and_then(|line| line.split(' ').nth(1)).unwrap_or_default();
    let headers: Vec<(&str, &str)> = lines.filter_map(|line| line.split_once(':')).collect();
    let header = |wanted: &'static str| {
        let found = headers.iter().filter(move |(name, _)| name.eq_ignore_ascii_case(wanted));
        found.map(|(_, value)| value.trim())
    };
    if !header("host").next().is_some_and(|host| names_us(host, door.local)) {
        return Visit::Stranger;
    }
    if let Some(rest) = target.strip_prefix(KNOCK)
        && let Some(page) = rest.strip_prefix(&door.secret)
        && page.starts_with('/')
    {
        // One slash, or the browser would take what follows for another host.
        return Visit::Knock(format!("/{}", page.trim_start_matches(['/', '\\'])));
    }
    let cookie = format!("kalareach-{}={}", door.local, door.secret);
    let known = header("cookie").any(|value| value.split(';').any(|one| one.trim() == cookie));
    if known { Visit::Known } else { Visit::Stranger }
}

/// Whether a `Host` header names this port on this phone.
fn names_us(host: &str, local: u16) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => (name, port.parse().ok()),
        _ => (host, Some(80)),
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]") && port == Some(local)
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
}

/// Whether these bytes begin a request, and not for instance a WebSocket's next message.
fn is_request(bytes: &[u8]) -> bool {
    let methods: [&[u8]; 3] = [b"GET ", b"HEAD ", b"OPTIONS "];
    sends_a_form(bytes) || methods.iter().any(|method| bytes.starts_with(method))
}

/// Whether a request that begins like this changes something where it arrives.
fn sends_a_form(request: &[u8]) -> bool {
    let methods: [&[u8]; 4] = [b"POST ", b"PUT ", b"PATCH ", b"DELETE "];
    methods.iter().any(|method| request.starts_with(method))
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
        self.form &= sent == 0;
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

/// A stream to the port. `Err(None)` when the connection broke.
async fn forward(connection: &Connection, port: u16) -> Result<Pipe, Option<Trouble>> {
    let (mut to, from) = connection.open_bi().await.map_err(|_| None)?;
    send(&mut to, &Open::Forward { port }).await.map_err(|_| None)?;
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
    let text = String::from_utf8_lossy(&start);
    let end = text.find("\r\n\r\n").unwrap_or_default();
    // Each app's connections are its own, so the first request speaks for the ones that follow.
    match visit(&text[..end], door) {
        Visit::Known => {}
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
    let reached = async {
        loop {
            let connection =
                shared.connection(&door.machine, REACH, || false).await.map_err(Some)?;
            match timeout(REACH, forward(&connection, door.port)).await.map_err(|_| None)? {
                // Gone while the stream was made: nothing of the request has left, so the next one
                // takes it.
                Err(None) if connection.close_reason().is_some() => {}
                pipe => return pipe.map(|pipe| (connection, pipe)),
            }
        }
    };
    match timeout(BACK, reached).await.unwrap_or(Err(None)) {
        Ok((connection, mut pipe)) => {
            let mut view = View { form: sends_a_form(&start), tcp };
            if pipe.write_all(&start).await.is_ok() {
                let _ = tokio::io::copy_bidirectional(&mut view, &mut pipe).await;
            }
            if connection.close_reason().is_some() {
                return broke(shared, door, connection, view).await;
            }
        }
        Err(trouble) => {
            let text = trouble.map_or_else(|| "The connection broke.".into(), |t| t.to_string());
            reply(&mut tcp, "502 Bad Gateway", "", &text).await;
        }
    }
    None
}
