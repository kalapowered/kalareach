// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How a phone finds the machine that shows a code. The machine leaves its public key on our server
//! under the code's label and the phone looks the label up. The server is not trusted with more
//! than that: whatever it answers, only a machine that knows the whole code can pair.
//!
//! - `PUT /pair/<label>` with `{"key": "<public key>", "until": <ms>}`
//! - `GET /pair/<label>` gives `{"entries": [{"key": .., "until": ..}]}`, newest first
//! - `DELETE /pair/<label>` with `{"key": "<public key>"}`
//!
//! A change is signed by the key in its body, in `kr-time` and `kr-signature` headers.

use crate::dns::SystemResolver;
use crate::endpoint::test_value;
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use iroh::{Endpoint, EndpointId, SecretKey};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a code lives.
pub const LIVES: Duration = Duration::from_secs(5 * 60);
/// How many machines a phone tries for one label. The server keeps no more.
const MOST: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(8);
const MOST_LOOKUP: usize = 64 * 1024;
/// The largest one is an account with all that its phones signed.
const MOST_ANSWER: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum IntroError {
    /// The label has too many machines already. Take another code.
    Full,
    /// The server said no.
    Refused(u16),
    /// The server can't be reached.
    Unreachable,
}

impl std::fmt::Display for IntroError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IntroError::Full => out.write_str("too many codes start the same way right now"),
            IntroError::Refused(status) => write!(out, "our server said no ({status})"),
            IntroError::Unreachable => out.write_str("can't reach our server"),
        }
    }
}

impl std::error::Error for IntroError {}

pub struct Intro {
    api: String,
    http: Option<reqwest::Client>,
    /// How far the server's clock is ahead of ours, in milliseconds.
    ahead: AtomicI64,
}

#[derive(Deserialize)]
struct Entries {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    key: String,
}

#[derive(Deserialize)]
struct Refusal {
    #[serde(default)]
    error: String,
    #[serde(default)]
    now: Option<u64>,
}

impl Intro {
    /// Uses the trust anchors of the endpoint.
    pub fn new(endpoint: &Endpoint) -> Intro {
        let mut http = reqwest::Client::builder()
            .tls_backend_preconfigured(endpoint.tls_config().clone())
            // Our server sends nobody elsewhere, so what it names is not asked.
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(SystemResolver::default())
            .timeout(TIMEOUT);
        let api = test_value("KR_TEST_API").unwrap_or_else(|| kr_brand::API.to_owned());
        // A server on this computer is never behind a proxy.
        if api.starts_with("http://127.0.0.1:") {
            http = http.no_proxy();
        }
        Intro { api, http: http.build().ok(), ahead: AtomicI64::new(0) }
    }

    /// Leaves this machine's key under the label.
    pub async fn announce(
        &self,
        key: &SecretKey,
        label: &str,
        lives: Duration,
    ) -> Result<(), IntroError> {
        let lives = lives.min(LIVES).as_millis() as u64;
        self.change(Method::PUT, key, self.url(label), |now| {
            format!(r#"{{"key":"{}","until":{}}}"#, key.public(), now + lives)
        })
        .await
    }

    /// Takes it back.
    pub async fn withdraw(&self, key: &SecretKey, label: &str) -> Result<(), IntroError> {
        let url = self.url(label);
        self.change(Method::DELETE, key, url, |_| format!(r#"{{"key":"{}"}}"#, key.public())).await
    }

    /// Sends `body` to a path of our server's API, such as `/push`, signed by the key that it names.
    pub async fn post(&self, key: &SecretKey, path: &str, body: &str) -> Result<(), IntroError> {
        let url = format!("{}{path}", self.api);
        self.change(Method::POST, key, url, |_| body.to_owned()).await
    }

    /// The machines that show a code with this label now.
    pub async fn lookup(&self, label: &str) -> Result<Vec<EndpointId>, IntroError> {
        let reply = self.client()?.get(self.url(label)).send().await;
        let reply = reply.map_err(|_| IntroError::Unreachable)?;
        if !reply.status().is_success() {
            return Err(IntroError::Refused(reply.status().as_u16()));
        }
        let body = read(reply, MOST_LOOKUP).await.ok_or(IntroError::Unreachable)?;
        let found: Entries = serde_json::from_slice(&body).map_err(|_| IntroError::Unreachable)?;
        Ok(found.entries.iter().filter_map(|e| e.key.parse().ok()).take(MOST).collect())
    }

    async fn change(
        &self,
        method: Method,
        key: &SecretKey,
        url: String,
        body: impl Fn(u64) -> String,
    ) -> Result<(), IntroError> {
        match self.signed(method, key, &url, None, body).await? {
            (status, _) if status.is_success() => Ok(()),
            (StatusCode::CONFLICT, _) => Err(IntroError::Full),
            (status, _) => Err(IntroError::Refused(status.as_u16())),
        }
    }

    /// Sends a signed request, with a sign-in token if there is one, and gives back the answer.
    pub(crate) async fn signed(
        &self,
        method: Method,
        key: &SecretKey,
        url: &str,
        token: Option<&str>,
        body: impl Fn(u64) -> String,
    ) -> Result<(StatusCode, Vec<u8>), IntroError> {
        let path = reqwest::Url::parse(url).map_err(|_| IntroError::Unreachable)?;
        // Twice: a computer whose clock is wrong learns the server's and signs again.
        for _ in 0..2 {
            let now = self.now();
            let body = body(now);
            let signed = signed_text(method.as_str(), path.path(), now, body.as_bytes());
            let signature = BASE64URL_NOPAD.encode(&key.sign(signed.as_bytes()).to_bytes());
            let mut request = self
                .client()?
                .request(method.clone(), url)
                .header("content-type", "application/json")
                .header("kr-time", now)
                .header("kr-signature", signature);
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let reply = request.body(body).send().await.map_err(|_| IntroError::Unreachable)?;
            let status = reply.status();
            let said = read(reply, MOST_ANSWER).await.ok_or(IntroError::Unreachable)?;
            match serde_json::from_slice::<Refusal>(&said) {
                Ok(Refusal { error, now: Some(theirs) }) if error == "stale" => {
                    self.ahead.store(theirs as i64 - local_now() as i64, Ordering::Relaxed);
                }
                _ => return Ok((status, said)),
            }
        }
        Ok((StatusCode::UNAUTHORIZED, Vec::new()))
    }

    fn client(&self) -> Result<&reqwest::Client, IntroError> {
        self.http.as_ref().ok_or(IntroError::Unreachable)
    }

    fn url(&self, label: &str) -> String {
        format!("{}/pair/{label}", self.api)
    }

    fn now(&self) -> u64 {
        local_now().saturating_add_signed(self.ahead.load(Ordering::Relaxed))
    }
}

/// Our server's answers are small. More than this isn't one, and isn't kept.
async fn read(mut reply: reqwest::Response, most: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.ok()? {
        if body.len() + chunk.len() > most {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// What a signature covers: the request, when it was made, and every byte of its body.
pub fn signed_text(method: &str, path: &str, time: u64, body: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, body);
    format!("kalareach-api-1\n{method}\n{path}\n{time}\n{}", HEXLOWER.encode(digest.as_ref()))
}

fn local_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}
