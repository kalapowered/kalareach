// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stands between a screen and a server on this computer that speak HTTP. It keeps one address for
//! its whole life, whatever server is behind it. Whoever has it sees the head of each request that
//! has a word of theirs, and says whether it goes on. Everything else passes as it is and is never
//! kept.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout};

/// No request head is anywhere near this long.
const HEAD: u64 = 64 * 1024;
/// How long a new connection has for its first head.
const FIRST: Duration = Duration::from_secs(10);
/// So many connections at most that have shown no word of ours yet: any program on this computer can
/// find the port. One more closes the oldest of them, so that nobody keeps the screen out.
const STRANGERS: usize = 128;
/// What one without a word of ours gets. The server never hears of it.
const NO: &[u8] = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

/// A server behind the proxy.
#[derive(Debug)]
pub struct Target {
    pub address: SocketAddr,
    /// Words of a head, its address too, and what the server gets in their place: its own password,
    /// which the screen doesn't know.
    pub change: Vec<(String, String)>,
    /// The headers that [`Head`] brings, in small letters.
    pub show: Vec<String>,
}

impl Target {
    fn knows(&self, head: &str) -> bool {
        self.change.iter().any(|(word, _)| head.contains(word))
    }
}

/// The head of a request with one of the words of [`Target::change`], which waits for
/// [`Proxy::answer`]. Only its own connection waits with it.
#[derive(Debug, PartialEq)]
pub struct Head {
    pub number: u64,
    pub method: String,
    /// With its query.
    pub path: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Proxy(Arc<Inner>);

struct Inner {
    address: SocketAddr,
    /// How long a head waits for a yes. Its screen may send the request again after that, and then
    /// the first one must not go on as well.
    decides: Duration,
    target: watch::Sender<Option<Arc<Target>>>,
    heads: mpsc::UnboundedSender<Head>,
    /// The heads that wait for a yes or no.
    waits: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    count: AtomicU64,
}

impl Proxy {
    /// Listens from now on. Every connection is closed at once until there is a target.
    pub async fn listen(decides: Duration) -> Option<(Proxy, mpsc::UnboundedReceiver<Head>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
        let address = listener.local_addr().ok()?;
        let (heads, seen) = mpsc::unbounded_channel();
        let (target, waits, count) =
            (watch::Sender::new(None), Mutex::default(), AtomicU64::new(1));
        let proxy = Proxy(Arc::new(Inner { address, decides, target, heads, waits, count }));
        tokio::spawn(proxy.clone().run(listener));
        Some((proxy, seen))
    }

    /// "http://127.0.0.1:4711".
    pub fn url(&self) -> String {
        format!("http://{}", self.0.address)
    }

    /// Another server is behind it, or none. What is open to the one before is closed. Say none as
    /// soon as a server's process has ended: its port may be anybody's from then on.
    pub fn aim(&self, target: Option<Target>) {
        self.0.target.send_replace(target.map(Arc::new));
    }

    /// Lets the request with this number go on, or closes its connection.
    pub fn answer(&self, head: u64, pass: bool) {
        if let Some(waits) = self.waits().remove(&head) {
            let _ = waits.send(pass);
        }
    }

    fn waits(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<bool>>> {
        self.0.waits.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn run(self, listener: TcpListener) {
        let mut strangers: VecDeque<oneshot::Sender<Never>> = VecDeque::new();
        loop {
            match listener.accept().await {
                Ok((screen, _)) => {
                    strangers.retain(|stranger| !stranger.is_closed());
                    if strangers.len() >= STRANGERS {
                        strangers.pop_front();
                    }
                    let (stranger, closes) = oneshot::channel();
                    strangers.push_back(stranger);
                    tokio::spawn(self.clone().serve(screen, closes));
                }
                // Out of descriptors for a moment, say. Nobody else would listen again.
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn serve(self, screen: TcpStream, closes: oneshot::Receiver<Never>) {
        let mut targets = self.0.target.subscribe();
        let Some(target) = targets.borrow_and_update().clone() else { return };
        tokio::select! {
            // First, so that nothing more goes to a port that is no longer the server's.
            biased;
            _ = targets.changed() => {}
            () = self.between(screen, &target, closes) => {}
        }
    }

    async fn between(&self, screen: TcpStream, target: &Target, closes: oneshot::Receiver<Never>) {
        let (from_screen, mut to_screen) = screen.into_split();
        let mut from_screen = BufReader::new(from_screen);
        let first = tokio::select! {
            first = timeout(FIRST, head(&mut from_screen)) => first,
            _ = closes => return,
        };
        let Ok(Some(first)) = first else { return };
        if !target.knows(&first) {
            let _ = to_screen.write_all(NO).await;
            return;
        }
        let Ok(server) = TcpStream::connect(target.address).await else { return };
        let (mut from_server, mut to_server) = server.into_split();
        let there = async move {
            self.requests(first, from_screen, &mut to_server, target).await?;
            // The screen has no more to ask. What the server still says reaches it.
            let _ = to_server.shutdown().await;
            Ok::<(), Refused>(())
        };
        let back = async move {
            let _ = tokio::io::copy(&mut from_server, &mut to_screen).await;
            Ok(())
        };
        let _ = tokio::try_join!(there, back);
    }

    /// Passes on one request after another.
    async fn requests(
        &self,
        first: String,
        mut screen: BufReader<impl AsyncRead + Unpin>,
        server: &mut (impl AsyncWrite + Unpin),
        target: &Target,
    ) -> Result<(), Refused> {
        let mut next = Some(first);
        while let Some(head) = next {
            let request = Request::read(&head).ok_or(Refused)?;
            // One of the screen's without our word is the server's to turn away.
            if target.knows(&head) && !self.passes(&request, &target.show).await {
                return Err(Refused);
            }
            let body = request.body;
            let change = target.change.iter();
            let head = change.fold(head, |head, (from, to)| head.replace(from, to));
            if server.write_all(head.as_bytes()).await.is_err() {
                break;
            }
            let passed = match body {
                Body::Length(length) => pass(&mut screen, server, length).await,
                Body::Chunks => chunks(&mut screen, server).await,
                // What follows is no longer HTTP.
                Body::Upgrade => {
                    let _ = tokio::io::copy(&mut screen, server).await;
                    None
                }
            };
            if passed.is_none() {
                break;
            }
            next = self::head(&mut screen).await;
        }
        Ok(())
    }

    /// Shows a request, and waits for what is said to it.
    async fn passes(&self, request: &Request<'_>, show: &[String]) -> bool {
        let number = self.0.count.fetch_add(1, Ordering::Relaxed);
        let (answers, answer) = oneshot::channel();
        // Given up with its connection, it waits no more.
        let _waits = Waits { proxy: self, number };
        self.waits().insert(number, answers);
        let shown = request.headers.iter().filter(|(name, _)| show.iter().any(|one| one == name));
        let head = Head {
            number,
            method: request.method.to_owned(),
            path: request.path.to_owned(),
            headers: shown.map(|(name, value)| (name.clone(), (*value).to_owned())).collect(),
        };
        self.0.heads.send(head).is_ok()
            && matches!(timeout(self.0.decides, answer).await, Ok(Ok(true)))
    }
}

/// Nothing is ever sent: only the end of the channel says something.
enum Never {}

struct Waits<'a> {
    proxy: &'a Proxy,
    number: u64,
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.proxy.waits().remove(&self.number);
    }
}

/// The request line and the headers, with the empty line that ends them.
async fn head(screen: &mut (impl AsyncBufReadExt + Unpin)) -> Option<String> {
    let mut head = Vec::new();
    let mut screen = screen.take(HEAD);
    loop {
        if screen.read_until(b'\n', &mut head).await.ok()? == 0 {
            return None;
        }
        if head.ends_with(b"\r\n\r\n") {
            return String::from_utf8(head).ok();
        }
    }
}

/// A request doesn't go on, and its connection ends.
struct Refused;

/// What follows a head.
#[derive(Debug, PartialEq)]
enum Body {
    Length(u64),
    Chunks,
    Upgrade,
}

struct Request<'a> {
    method: &'a str,
    path: &'a str,
    /// Their names in small letters.
    headers: Vec<(String, &'a str)>,
    body: Body,
}

impl Request<'_> {
    fn read(head: &str) -> Option<Request<'_>> {
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?, first.next()?);
        let headers = lines.filter_map(|line| line.split_once(':'));
        let headers: Vec<(String, &str)> =
            headers.map(|(name, value)| (name.to_ascii_lowercase(), value.trim())).collect();
        let named =
            |name: &str| headers.iter().find(|(one, _)| one == name).map(|(_, value)| *value);
        let chunked = named("transfer-encoding")
            .is_some_and(|coding| coding.to_ascii_lowercase().ends_with("chunked"));
        let body = match named("content-length") {
            _ if named("upgrade").is_some() => Body::Upgrade,
            _ if chunked => Body::Chunks,
            Some(length) => Body::Length(length.parse().ok()?),
            None => Body::Length(0),
        };
        Some(Request { method, path, headers, body })
    }
}

async fn pass(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    length: u64,
) -> Option<()> {
    let copied = tokio::io::copy(&mut from.take(length), to).await.ok()?;
    (copied == length).then_some(())
}

/// A body that comes in pieces, each with its length before it, ending with an empty one.
async fn chunks(
    from: &mut (impl AsyncBufReadExt + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
) -> Option<()> {
    loop {
        let mut line = Vec::new();
        from.take(HEAD).read_until(b'\n', &mut line).await.ok()?;
        to.write_all(&line).await.ok()?;
        let size = std::str::from_utf8(&line).ok()?.split(';').next()?.trim();
        let size = u64::from_str_radix(size, 16).ok()?;
        if size == 0 {
            // Trailers, if any, and the empty line.
            loop {
                let mut line = Vec::new();
                from.take(HEAD).read_until(b'\n', &mut line).await.ok()?;
                to.write_all(&line).await.ok()?;
                if line.len() <= 2 {
                    return Some(());
                }
            }
        }
        pass(from, to, size.checked_add(2)?).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_secs(5);

    /// A server that gives each connection to the test.
    async fn server() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    fn target(address: SocketAddr, theirs: &str) -> Target {
        let change = vec![("ours".to_owned(), theirs.to_owned())];
        Target { address, change, show: vec!["x-who".to_owned()] }
    }

    async fn read(from: &mut TcpStream, length: usize) -> String {
        let mut said = vec![0; length];
        timeout(SOON, from.read_exact(&mut said)).await.expect("in time").expect("all of it");
        String::from_utf8(said).unwrap()
    }

    async fn closed(from: &mut TcpStream) {
        let mut rest = Vec::new();
        // A reset is an end too.
        let _ = timeout(SOON, from.read_to_end(&mut rest)).await.expect("closed in time");
        assert_eq!(rest, b"");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_request_of_ours_goes_on_after_a_yes_with_other_words_in_its_head_only() {
        let (proxy, mut heads) = Proxy::listen(SOON).await.unwrap();
        let (listener, address) = server().await;
        proxy.aim(Some(target(address, "THEIRS")));
        let mut screen = TcpStream::connect(proxy.0.address).await.unwrap();
        // Two requests at once, the first with a body in pieces.
        let first =
            "POST /a?key=ours HTTP/1.1\r\nX-Who: ours\r\nTransfer-Encoding: chunked\r\n\r\n";
        let body = "4\r\nours\r\n0\r\n\r\n";
        let second = "GET /b HTTP/1.1\r\n\r\n";
        screen.write_all(format!("{first}{body}{second}").as_bytes()).await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();

        let head = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        assert_eq!((head.method.as_str(), head.path.as_str()), ("POST", "/a?key=ours"));
        assert_eq!(head.headers, [("x-who".to_owned(), "ours".to_owned())]);
        let early = timeout(Duration::from_millis(100), server.read_u8()).await;
        assert!(early.is_err(), "nothing goes on before the yes");
        proxy.answer(head.number, true);
        let changed = first.replace("ours", "THEIRS");
        assert_eq!(read(&mut server, changed.len() + body.len()).await, format!("{changed}{body}"));

        // One without our word is the server's to turn away, and nobody hears of it.
        assert_eq!(read(&mut server, second.len()).await, second);
        assert!(heads.try_recv().is_err());
        server.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
        assert_eq!(read(&mut screen, 12).await, "HTTP/1.1 204");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stranger_gets_nowhere_near_the_server() {
        // More than the 256 that a program may open on a Mac unless it asks.
        #[cfg(unix)]
        crate::system::room_for_files();
        let (proxy, mut heads) = Proxy::listen(SOON).await.unwrap();
        let (listener, address) = server().await;
        proxy.aim(Some(target(address, "THEIRS")));
        // Those that say nothing keep nobody else out for long, and the server never sees them.
        let mut silent = Vec::new();
        for _ in 0..STRANGERS + 1 {
            silent.push(TcpStream::connect(proxy.0.address).await.unwrap());
        }
        let mut stranger = TcpStream::connect(proxy.0.address).await.unwrap();
        stranger.write_all(b"GET /secrets HTTP/1.1\r\n\r\n").await.unwrap();
        assert_eq!(read(&mut stranger, NO.len()).await.as_bytes(), NO);
        assert!(heads.try_recv().is_err());
        assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err());
        let mut screen = TcpStream::connect(proxy.0.address).await.unwrap();
        screen.write_all(b"GET /ours HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(timeout(SOON, heads.recv()).await.unwrap().is_some());
        closed(&mut silent[0]).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_head_that_waits_holds_up_no_other_connection_and_a_no_closes_its_own() {
        let (proxy, mut heads) = Proxy::listen(SOON).await.unwrap();
        let (listener, address) = server().await;
        proxy.aim(Some(target(address, "THEIRS")));
        let mut waits = TcpStream::connect(proxy.0.address).await.unwrap();
        waits.write_all(b"GET /waits?ours HTTP/1.1\r\n\r\n").await.unwrap();
        let held = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        let mut other = TcpStream::connect(proxy.0.address).await.unwrap();
        other.write_all(b"GET /other?ours HTTP/1.1\r\n\r\n").await.unwrap();
        let head = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        assert_eq!(head.path, "/other?ours");
        proxy.answer(head.number, true);
        let _first = listener.accept().await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        assert_eq!(read(&mut server, 10).await, "GET /other");
        proxy.answer(held.number, false);
        closed(&mut waits).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_head_that_nobody_answers_in_time_goes_nowhere() {
        let (proxy, mut heads) = Proxy::listen(Duration::from_millis(50)).await.unwrap();
        let (listener, address) = server().await;
        proxy.aim(Some(target(address, "THEIRS")));
        let mut screen = TcpStream::connect(proxy.0.address).await.unwrap();
        screen.write_all(b"POST /ours HTTP/1.1\r\n\r\n").await.unwrap();
        let head = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        closed(&mut screen).await;
        // The screen has sent it again by now.
        proxy.answer(head.number, true);
        let mut server = listener.accept().await.unwrap().0;
        assert_eq!(server.read(&mut [0; 8]).await.unwrap(), 0, "the server hears nothing of it");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn without_a_server_everything_is_closed_and_the_next_one_has_the_same_address() {
        let (proxy, mut heads) = Proxy::listen(SOON).await.unwrap();
        let mut early = TcpStream::connect(proxy.0.address).await.unwrap();
        closed(&mut early).await;

        let (old, address) = server().await;
        proxy.aim(Some(target(address, "OLD")));
        let mut open = TcpStream::connect(proxy.0.address).await.unwrap();
        open.write_all(b"GET /ours HTTP/1.1\r\n\r\n").await.unwrap();
        let head = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        let (mut server, _) = old.accept().await.unwrap();
        // The server is gone while a request still waits: it goes nowhere, whatever is said to it.
        proxy.aim(None);
        proxy.answer(head.number, true);
        closed(&mut open).await;
        closed(&mut server).await;
        assert!(proxy.waits().is_empty());

        let (new, address) = self::server().await;
        proxy.aim(Some(target(address, "NEW")));
        let mut again = TcpStream::connect(proxy.0.address).await.unwrap();
        again.write_all(b"GET /ours HTTP/1.1\r\n\r\n").await.unwrap();
        let head = timeout(SOON, heads.recv()).await.unwrap().unwrap();
        proxy.answer(head.number, true);
        let (mut server, _) = new.accept().await.unwrap();
        assert_eq!(read(&mut server, 8).await, "GET /NEW");
    }

    #[test]
    fn knows_what_follows_a_head() {
        let body = |headers: &str| {
            Request::read(&format!("GET / HTTP/1.1\r\n{headers}\r\n")).map(|request| request.body)
        };
        assert_eq!(body(""), Some(Body::Length(0)));
        assert_eq!(body("Content-Length: 12\r\n"), Some(Body::Length(12)));
        assert_eq!(body("Content-Length: a\r\n"), None);
        assert_eq!(body("transfer-encoding: gzip, Chunked\r\n"), Some(Body::Chunks));
        assert_eq!(body("Connection: Upgrade\r\nUpgrade: websocket\r\n"), Some(Body::Upgrade));
    }
}
