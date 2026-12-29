// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A relay and a pairing server on this computer, for tests. The relay is the released
//! `iroh-relay` without TLS. The server does what ours does for pairing, signatures included.

use crate::intro::signed_text;
use data_encoding::BASE64URL_NOPAD;
use iroh::{PublicKey, Signature};
use iroh_relay::server::{RelayConfig, RelayUrls, Server, ServerConfig};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Where they listen. Give these to a `kr` that a test starts, as `KR_TEST_RELAY` and
/// `KR_TEST_API`.
pub struct Local {
    pub relay: String,
    pub api: String,
}

static LOCAL: OnceLock<Local> = OnceLock::new();

/// Starts both, once for the whole test process, and points this process at them. They run on a
/// thread of their own, so that they outlive each test's runtime.
pub fn local() -> &'static Local {
    LOCAL.get_or_init(|| {
        let (ready, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("a runtime for the test servers");
            runtime.block_on(async move {
                let (relay, _server) = relay().await;
                let api = api().await;
                ready.send(Local { relay, api }).expect("the test waits");
                std::future::pending::<()>().await;
            });
        });
        wait.recv().expect("the test servers started")
    })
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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.set_nonblocking(true).expect("a socket");
    let url = format!("http://{}", listener.local_addr().expect("bound"));
    let mut relay = RelayConfig::from_http_listener(listener).expect("a listener");
    let urls = [url.parse().expect("a URL")];
    relay.relay_urls = Some(RelayUrls::new(urls).expect("a supported URL"));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    (url, Server::spawn(config).await.expect("the relay starts"))
}

type Entries = Arc<Mutex<HashMap<String, Vec<(String, u64)>>>>;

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
    while body.len() < length.min(4096) {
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
    let Some(label) = request.path.strip_prefix("/api/v1/pair/") else {
        return ("404 Not Found", r#"{"error":"not_found"}"#.into());
    };
    let mut entries = entries.lock().expect("no test holds this across a panic");
    let shown = entries.entry(label.to_owned()).or_default();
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
