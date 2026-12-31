// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Two relays and a pairing server on this computer, for tests. A relay is the released
//! `iroh-relay` without TLS. The server does what ours does for pairing, for a phone's passes and
//! for accounts, signatures included. It keeps the notifications that it should pass on.

mod accounts;

pub use accounts::{Account, Book, CODE, MOST_DEVICES, book};

use crate::intro::signed_text;
use data_encoding::BASE64URL_NOPAD;
use iroh::{PublicKey, Signature};
use iroh_relay::server::{RelayConfig, RelayUrls, Server, ServerConfig};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};

/// Where they listen. Give these to a `kr` that a test starts, as `KR_TEST_RELAY` and
/// `KR_TEST_API`.
pub struct Local {
    /// Both relays, as `KR_TEST_RELAY` names them.
    pub relay: String,
    pub api: String,
    stop: Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<()>)>>,
}

static LOCAL: OnceLock<Local> = OnceLock::new();

/// Starts both, once for the whole test process, and points this process at them. They run on a
/// thread of their own, so that they outlive each test's runtime.
pub fn local() -> &'static Local {
    LOCAL.get_or_init(|| {
        let (ready, wait) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("a runtime for the test servers");
            runtime.block_on(async move {
                let ((first, server), (second, _second)) = (relay().await, relay().await);
                let api = api().await;
                let (stop, stopped) = oneshot::channel();
                let (done, gone) = mpsc::channel();
                let relay = format!("{first},{second}");
                let local = Local { relay, api, stop: Mutex::new(Some((stop, gone))) };
                ready.send(local).expect("the test waits");
                if stopped.await.is_ok() {
                    server.shutdown().await.expect("the relay stops");
                    let _ = done.send(());
                }
                std::future::pending::<()>().await;
            });
        });
        wait.recv().expect("the test servers started")
    })
}

/// The server answers 429 to whoever asks about this label from now on.
pub fn too_many(label: &str) {
    busy().insert(label.to_owned());
}

fn busy() -> MutexGuard<'static, HashSet<String>> {
    static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    BUSY.lock().expect("no test holds this across a panic")
}

/// The sealed notes of all pushes so far, of every machine of this process.
pub fn pushed() -> MutexGuard<'static, Vec<String>> {
    static PUSHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    PUSHED.lock().expect("no test holds this across a panic")
}

/// Takes the first relay away, for good.
pub fn stop_first_relay() {
    let stop = local().stop.lock().expect("not poisoned").take();
    if let Some((stop, gone)) = stop {
        let _ = stop.send(());
        gone.recv().expect("the relay stopped");
    }
}

pub(crate) fn value(name: &str) -> Option<String> {
    let local = LOCAL.get()?;
    match name {
        "KR_TEST_RELAY" => Some(local.relay.clone()),
        "KR_TEST_API" => Some(local.api.clone()),
        _ => None,
    }
}

/// A relay that lives as long as the returned server.
pub async fn relay() -> (String, Server) {
    let (listener, url) = free();
    let server = serve(listener, &url).await;
    (url, server)
}

/// A relay behind a line that can die as a mobile one does: from `false` on it takes everything,
/// brings nothing and closes nothing.
pub async fn relay_on_a_line() -> (String, Server, watch::Sender<bool>) {
    let ((line, url), (listener, behind)) = (free(), free());
    let server = serve(listener, &url).await;
    let line = TcpListener::from_std(line).expect("a listener");
    let (alive, lives) = watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut near, _)) = line.accept().await {
            let (mut lives, behind) = (lives.clone(), behind.clone());
            tokio::spawn(async move {
                let address = behind.trim_start_matches("http://");
                let mut far = TcpStream::connect(address).await.expect("the relay runs");
                let dies = async { lives.wait_for(|alive| !alive).await.is_ok() };
                tokio::select! {
                    _ = copy_bidirectional(&mut near, &mut far) => {}
                    true = dies => std::future::pending().await,
                }
            });
        }
    });
    (url, server, alive)
}

fn free() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.set_nonblocking(true).expect("a socket");
    let url = format!("http://{}", listener.local_addr().expect("bound"));
    (listener, url)
}

/// The relay on `listener`, which phones and machines know as `url`.
async fn serve(listener: std::net::TcpListener, url: &str) -> Server {
    let mut relay = RelayConfig::from_http_listener(listener).expect("a listener");
    let urls = [url.parse().expect("a URL")];
    relay.relay_urls = Some(RelayUrls::new(urls).expect("a supported URL"));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    Server::spawn(config).await.expect("the relay starts")
}

#[derive(Default)]
struct Kept {
    /// What machines show under each label, and until when.
    shown: HashMap<String, Vec<(String, u64)>>,
    /// The phones and the machines that have a pass from them.
    passes: HashSet<(String, String)>,
}

type Entries = Arc<Mutex<Kept>>;

/// The pairing server. It runs on the current runtime.
pub async fn api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}/api/v1", listener.local_addr().expect("bound"));
    let entries = Entries::default();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, entries.clone()));
        }
    });
    url
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read(socket: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if data.len() > 16 * 1024 || socket.read_buf(&mut data).await.ok()? == 0 {
            return None;
        }
    };
    let head = String::from_utf8(data[..end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = data.split_off(end + 4);
    while body.len() < length.min(128 * 1024) {
        if socket.read_buf(&mut body).await.ok()? == 0 {
            return None;
        }
    }
    Some(Request { method, path, headers, body })
}

async fn answer(mut socket: TcpStream, entries: Entries) {
    let Some(request) = read(&mut socket).await else { return };
    let (status, body) = handle(&request, &entries);
    let reply = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(reply.as_bytes()).await;
    let _ = socket.shutdown().await;
}

fn handle(request: &Request, entries: &Entries) -> (&'static str, String) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let mut entries = entries.lock().expect("no test holds this across a panic");
    let Some(label) = request.path.strip_prefix("/api/v1/pair/") else {
        if request.path.starts_with("/api/v1/signin") || request.path.starts_with("/api/v1/account")
        {
            return accounts::handle(request, now);
        }
        return pass(request, now, &mut entries.passes);
    };
    if busy().contains(label) {
        return ("429 Too Many Requests", r#"{"error":"too_many"}"#.into());
    }
    let shown = entries.shown.entry(label.to_owned()).or_default();
    shown.retain(|(_, until)| *until > now);
    if request.method == "GET" {
        let list: Vec<String> = shown
            .iter()
            .map(|(key, until)| format!(r#"{{"key":"{key}","until":{until}}}"#))
            .collect();
        return ("200 OK", format!(r#"{{"entries":[{}]}}"#, list.join(",")));
    }
    let Some((key, until)) = signed(request, now) else {
        return ("401 Unauthorized", r#"{"error":"signature"}"#.into());
    };
    shown.retain(|(other, _)| *other != key);
    match (request.method.as_str(), until) {
        ("PUT", Some(until)) if until <= now + 6 * 60 * 1000 => {
            if shown.len() >= 20 {
                return ("409 Conflict", r#"{"error":"full"}"#.into());
            }
            shown.insert(0, (key, until));
        }
        ("DELETE", _) => {}
        _ => return ("400 Bad Request", r#"{"error":"bad"}"#.into()),
    }
    ("200 OK", "{}".into())
}

/// A phone's registration and the passes that it gets for its machines. A push is signed by the
/// machine that the pass is for.
fn pass(
    request: &Request,
    now: u64,
    passes: &mut HashSet<(String, String)>,
) -> (&'static str, String) {
    let Some((phone, _)) = signed(request, now) else {
        return ("401 Unauthorized", r#"{"error":"signature"}"#.into());
    };
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
    let machine = body["machine"].as_str().unwrap_or_default().to_owned();
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/api/v1/phones") => {
            let have = passes.iter().filter(|(of, _)| *of == phone);
            let machines: Vec<&str> = have.map(|(_, machine)| machine.as_str()).collect();
            ("200 OK", serde_json::json!({ "machines": machines }).to_string())
        }
        ("DELETE", "/api/v1/phones") => {
            passes.retain(|(of, _)| *of != phone);
            ("200 OK", "{}".into())
        }
        ("POST", "/api/v1/passes") => {
            passes.insert((phone, machine.clone()));
            ("200 OK", serde_json::json!({ "pass": format!("pass-{machine}") }).to_string())
        }
        ("POST", "/api/v1/push") if body["pass"] == format!("pass-{phone}") => {
            pushed().push(body["note"].as_str().unwrap_or_default().to_owned());
            ("200 OK", "{}".into())
        }
        ("DELETE", "/api/v1/passes") => {
            passes.remove(&(phone, machine));
            ("200 OK", "{}".into())
        }
        _ => ("404 Not Found", r#"{"error":"not_found"}"#.into()),
    }
}

/// The key in the body and `until`, if the request is signed with that key and fresh.
fn signed(request: &Request, now: u64) -> Option<(String, Option<u64>)> {
    let body: serde_json::Value = serde_json::from_slice(&request.body).ok()?;
    let key = body.get("key")?.as_str()?.to_owned();
    let time: u64 = request.headers.get("kr-time")?.parse().ok()?;
    if time.abs_diff(now) > 2 * 60 * 1000 {
        return None;
    }
    let signature = BASE64URL_NOPAD.decode(request.headers.get("kr-signature")?.as_bytes()).ok()?;
    let signature = Signature::from_bytes(&signature.try_into().ok()?);
    let text = signed_text(&request.method, &request.path, time, &request.body);
    key.parse::<PublicKey>().ok()?.verify(text.as_bytes(), &signature).ok()?;
    Some((key, body.get("until").and_then(|until| until.as_u64())))
}
