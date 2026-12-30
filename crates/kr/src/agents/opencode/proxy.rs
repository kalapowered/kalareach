// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stands between the OpenCode screen and its server. Every byte passes as it is. On the way it
//! reads the request lines, which say which conversation is on the screen, and it readies a
//! conversation before the first thing that the person says in it.
//!
//! The screen and the main process have a password of their own, in whose place this puts the
//! server's: each server has another. A request without it passes as it is, and the server turns
//! it away: anybody on this computer can find the port.

use super::api::OURS;
use super::prepare::Prepare;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{Instant, sleep};

/// No request head is anywhere near this long.
const HEAD: u64 = 64 * 1024;
/// Once its event stream is back, the screen reads every conversation that it has open, not just
/// the one in front.
const READING_BACK: Duration = Duration::from_secs(3);

/// The screen's event stream: when it was last opened, and whether that was the first time.
pub type Stream = Arc<Mutex<Option<(Instant, bool)>>>;

/// A password, and the way it goes in a request: `opencode:password` in base64.
pub type Keys = [String; 2];

pub fn keys(password: &str) -> Keys {
    let basic = data_encoding::BASE64_NOPAD.encode(format!("opencode:{password}").as_bytes());
    [password.to_owned(), basic]
}

/// Where a server listens, and its password.
pub type At = (SocketAddr, Keys);

#[derive(Clone)]
pub struct Proxy {
    /// Where the server is, and its password: nowhere while another is being started.
    pub server: watch::Receiver<Option<At>>,
    /// The password of the screen and the main process.
    pub ours: Keys,
    pub prepare: Arc<Prepare>,
    /// The conversation on the screen.
    pub screen: Arc<watch::Sender<Option<String>>>,
    /// Set once the screen has asked for anything.
    pub seen: Arc<AtomicBool>,
    /// The `Authorization` header that goes with the password.
    pub authorization: Arc<str>,
    pub events: Stream,
}

impl Proxy {
    pub async fn run(self, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(self.clone().serve(stream));
                }
                // Out of descriptors for a moment, say. Nobody else would listen again.
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn serve(self, screen: TcpStream) {
        let Some((address, theirs)) = self.server.borrow().clone() else { return };
        let Ok(server) = TcpStream::connect(address).await else { return };
        let (from_screen, mut to_screen) = screen.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        let back = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut from_server, &mut to_screen).await;
        });
        self.requests(BufReader::new(from_screen), &mut to_server, &theirs).await;
        // The screen has no more to ask. What the server still says reaches it.
        let _ = to_server.shutdown().await;
        let _ = back.await;
    }

    /// Passes on one request after another.
    async fn requests(
        &self,
        mut screen: BufReader<impl AsyncRead + Unpin>,
        server: &mut (impl AsyncWrite + Unpin),
        theirs: &Keys,
    ) -> Option<()> {
        loop {
            let head = head(&mut screen).await?;
            let request = Request::read(&head)?;
            if request.authorization == *self.authorization {
                self.note(&request).await;
            }
            server.write_all(&keyed(head, &self.ours, theirs)).await.ok()?;
            if request.upgrade {
                // What follows is no longer HTTP.
                tokio::io::copy(&mut screen, server).await.ok()?;
                return Some(());
            }
            if request.chunked {
                chunks(&mut screen, server).await?;
            } else if request.length > 0 {
                pass(&mut screen, server, request.length).await?;
            }
        }
    }

    /// Learns from a request which conversation is in front of the person, and readies one that
    /// is about to work, whether the screen or the main process asks for that.
    async fn note(&self, request: &Request) {
        let path = request.path.split('?').next().unwrap_or_default();
        let starts = request.method == "POST" && starts_work(path);
        // What the main process asks about says nothing about the screen.
        if !request.ours {
            self.seen.store(true, Ordering::Relaxed);
            self.on_screen(&request.method, path);
        }
        if starts && let Some(session) = session(path) {
            self.prepare.session(session).await;
        }
    }

    /// What a request of the screen says about the conversation in front of the person.
    fn on_screen(&self, method: &str, path: &str) {
        if method == "GET" && path == "/api/event" {
            let mut events = self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *events = Some((Instant::now(), events.is_none()));
        }
        let Some(session) = session(path) else { return };
        let posted = method == "POST";
        if posted && starts_work(path) {
            // Said even when it was the last one: the phone may show another since.
            self.screen.send_replace(Some(session.to_owned()));
        } else if posted || (path.ends_with("/terminal") && !self.reading_back()) {
            self.screen.send_if_modified(|now| {
                let new = now.as_deref() != Some(session);
                if new {
                    *now = Some(session.to_owned());
                }
                new
            });
        }
    }

    fn reading_back(&self) -> bool {
        let events = self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        events.is_some_and(|(at, first)| !first && at.elapsed() < READING_BACK)
    }
}

/// The request line and the headers, with the empty line that ends them.
async fn head(screen: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let mut screen = screen.take(HEAD);
    loop {
        if screen.read_until(b'\n', &mut head).await.ok()? == 0 {
            return None;
        }
        if head.ends_with(b"\r\n\r\n") {
            return Some(head);
        }
    }
}

/// The head with the server's password in the place of ours, wherever it carries that: in its
/// `Authorization` header, or in its address.
fn keyed(head: Vec<u8>, ours: &Keys, theirs: &Keys) -> Vec<u8> {
    match String::from_utf8(head) {
        Ok(head) => {
            let each = ours.iter().zip(theirs);
            each.fold(head, |head, (ours, theirs)| head.replace(ours, theirs)).into_bytes()
        }
        Err(not_text) => not_text.into_bytes(),
    }
}

struct Request {
    method: String,
    path: String,
    length: u64,
    chunked: bool,
    upgrade: bool,
    /// From the main process, not from the screen.
    ours: bool,
    authorization: String,
}

impl Request {
    fn read(head: &[u8]) -> Option<Request> {
        let mut lines = std::str::from_utf8(head).ok()?.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
        let mut request = Request {
            method,
            path,
            length: 0,
            chunked: false,
            upgrade: false,
            ours: false,
            authorization: String::new(),
        };
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => request.length = value.parse().ok()?,
                "transfer-encoding" => request.chunked = value.eq_ignore_ascii_case("chunked"),
                "upgrade" => request.upgrade = true,
                "authorization" => request.authorization = value.to_owned(),
                OURS => request.ours = true,
                _ => {}
            }
        }
        Some(request)
    }
}

/// The conversation that a path is about.
fn session(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/api/session/")
        .or_else(|| path.strip_prefix("/api/experimental/session/"))?;
    let session = rest.split(['/', '?']).next()?;
    let plain = session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (plain && session.starts_with("ses_")).then_some(session)
}

/// Whether the model is going to read the conversation because of this request.
fn starts_work(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or_default();
    ["/prompt", "/command", "/shell", "/compact", "/synthetic", "/skill"]
        .iter()
        .any(|end| path.ends_with(end))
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

    #[test]
    fn a_server_gets_its_own_password_in_the_place_of_ours() {
        let (ours, theirs) = (keys("front-password"), keys("other-password"));
        let head = |key: &Keys| {
            let basic = &key[1];
            format!("GET /pty?auth_token={basic} HTTP/1.1\r\nAuthorization: Basic {basic}=\r\n\r\n")
        };
        assert_eq!(keyed(head(&ours).into_bytes(), &ours, &theirs), head(&theirs).into_bytes());
        // What doesn't carry ours is not given theirs.
        let bare = b"GET / HTTP/1.1\r\n\r\n".to_vec();
        assert_eq!(keyed(bare.clone(), &ours, &theirs), bare);
    }

    #[test]
    fn knows_the_conversation_that_a_request_is_about() {
        assert_eq!(session("/api/session/ses_1a/prompt"), Some("ses_1a"));
        assert_eq!(session("/api/experimental/session/ses_1a/terminal"), Some("ses_1a"));
        assert_eq!(session("/api/session/ses_1a?x=1"), Some("ses_1a"));
        assert_eq!(session("/api/session?limit=1"), None);
        assert_eq!(session("/api/session/active"), None);
        assert!(starts_work("/api/session/ses_1a/prompt"));
        assert!(!starts_work("/api/session/ses_1a/model"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn passes_a_body_in_pieces_and_leaves_the_next_request() {
        let sent = b"4\r\nwiki\r\n0\r\n\r\nGET /next HTTP/1.1\r\n";
        let mut from = BufReader::new(&sent[..]);
        let mut to = Vec::new();
        chunks(&mut from, &mut to).await.expect("a body");
        assert_eq!(to, b"4\r\nwiki\r\n0\r\n\r\n");
        let mut rest = Vec::new();
        from.read_to_end(&mut rest).await.expect("the rest");
        assert_eq!(rest, b"GET /next HTTP/1.1\r\n");
    }
}
