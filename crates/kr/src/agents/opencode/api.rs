// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! OpenCode's own HTTP API, on the private server that `kr opencode` started.

use reqwest::{Method, Url};
use serde_json::Value;
use std::time::Duration;

/// Marks the main process's requests, so the proxy doesn't take them for the screen's.
pub const OURS: &str = "x-kalareach";
const ANSWER: Duration = Duration::from_secs(15);
/// No event is anywhere near this long.
const EVENT: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    base: Url,
    password: String,
    /// The folder that lists are asked for.
    folder: String,
}

/// What OpenCode said no with, in its words.
#[derive(Debug)]
pub struct Refused {
    pub words: String,
    /// There is no such thing on the server.
    pub missing: bool,
    /// The server may have done it all the same: the request left and no clear answer came.
    pub unsure: bool,
}

impl Api {
    pub fn new(url: &str, password: String, folder: String) -> Option<Api> {
        let base = Url::parse(url).ok().filter(|url| url.host_str() == Some("127.0.0.1"))?;
        let client = crate::web::local().ok()?;
        Some(Api { client, base, password, folder })
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The full address of `path`, which may carry a query of its own.
    fn url(&self, path: &str, here: bool) -> Url {
        let mut url = self.base.clone();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        url.set_path(path);
        url.set_query((!query.is_empty()).then_some(query));
        if here {
            url.query_pairs_mut().append_pair("location[directory]", &self.folder);
        }
        url
    }

    fn request(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        let request = self.client.request(method, url).header(OURS, "1");
        request.basic_auth("opencode", Some(&self.password))
    }

    fn with(&self, method: Method, url: Url, body: &Value) -> reqwest::RequestBuilder {
        // By hand, because reqwest's own JSON is a feature that we don't build.
        self.request(method, url).header("content-type", "application/json").body(body.to_string())
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, Refused> {
        let unreachable = |unsure| {
            let words = "OpenCode isn't reachable right now.".into();
            Refused { words, missing: false, unsure }
        };
        let sent = request.timeout(ANSWER).send().await;
        let response = sent.map_err(|error| unreachable(!error.is_connect()))?;
        let fine = response.status().is_success();
        let missing = response.status().as_u16() == 404;
        let failed = response.status().is_server_error();
        let body = response.bytes().await.map_err(|_| unreachable(true))?;
        let mut value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if fine {
            return Ok(match value.as_object_mut().and_then(|all| all.remove("data")) {
                Some(data) => data,
                None => value,
            });
        }
        let words = value["message"].as_str().unwrap_or("OpenCode said no.").to_owned();
        Err(Refused { words, missing, unsure: failed })
    }

    /// Whether the server turns away a request that comes without the password. One that answers
    /// it would answer any other person on this computer.
    pub async fn guarded(&self) -> bool {
        let request = self.client.get(self.url("/api/session", false)).timeout(ANSWER);
        let answer = request.send().await;
        answer.is_ok_and(|answer| matches!(answer.status().as_u16(), 401 | 403))
    }

    /// Whether any answer comes within this long. `here` asks for the folder.
    pub async fn answers(&self, path: &str, here: bool, within: Duration) -> bool {
        let request = self.request(Method::GET, self.url(path, here)).timeout(within);
        request.send().await.is_ok()
    }

    /// The same server, asked about another folder.
    pub fn in_folder(&self, folder: &str) -> Api {
        Api { folder: folder.to_owned(), ..self.clone() }
    }

    /// The `data` of a reply, or the whole reply when it has none.
    pub async fn get(&self, path: &str) -> Result<Value, Refused> {
        self.send(self.request(Method::GET, self.url(path, false))).await
    }

    /// The same for the lists that are per folder.
    pub async fn list(&self, path: &str) -> Result<Vec<Value>, Refused> {
        let mut value = self.send(self.request(Method::GET, self.url(path, true))).await?;
        Ok(value.as_array_mut().map(std::mem::take).unwrap_or_default())
    }

    /// A list with a query of its own.
    pub async fn search(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Value>, Refused> {
        let mut url = self.url(path, false);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut value = self.send(self.request(Method::GET, url)).await?;
        Ok(value.as_array_mut().map(std::mem::take).unwrap_or_default())
    }

    /// What is under `data`, for a reply that is per folder.
    pub async fn get_here(&self, path: &str) -> Result<Value, Refused> {
        self.send(self.request(Method::GET, self.url(path, true))).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, Refused> {
        self.send(self.with(Method::POST, self.url(path, false), body)).await
    }

    /// A POST that is per folder.
    pub async fn post_here(&self, path: &str) -> Result<Value, Refused> {
        self.send(self.with(Method::POST, self.url(path, true), &serde_json::json!({}))).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value, Refused> {
        self.send(self.with(Method::PUT, self.url(path, false), body)).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value, Refused> {
        self.send(self.request(Method::DELETE, self.url(path, false))).await
    }

    /// Everything the server publishes, from now on.
    pub async fn events(&self) -> Option<Events> {
        let request = self.request(Method::GET, self.url("/api/event", false));
        let response = tokio::time::timeout(ANSWER, request.send()).await.ok()?.ok()?;
        response.status().is_success().then(|| Events { response, held: Vec::new() })
    }
}

/// The server's stream of events, one `data:` line of JSON each.
pub struct Events {
    response: reqwest::Response,
    held: Vec<u8>,
}

impl Events {
    /// The next event, or nothing once the stream has ended.
    pub async fn next(&mut self) -> Option<Value> {
        loop {
            while let Some(end) = self.held.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.held.drain(..=end).collect();
                if let Some(data) = line.strip_prefix(b"data:")
                    && let Ok(event) = serde_json::from_slice(data)
                {
                    return Some(event);
                }
            }
            // The server says something at least every few seconds.
            let more = tokio::time::timeout(Duration::from_secs(60), self.response.chunk());
            let chunk = more.await.ok()?.ok()??;
            self.held.extend_from_slice(&chunk);
            if self.held.len() > EVENT {
                return None;
            }
        }
    }
}
