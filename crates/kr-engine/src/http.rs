// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! HTTP to what a plugin's own program serves on this computer, and to nothing else.

use crate::api::{Error, Http};
use crate::files::Failed;
use reqwest::{Client, Method, Response, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::timeout;

/// If the plugin names no limit.
const WITHIN: Duration = Duration::from_secs(15);
/// A longer answer is none.
const LARGEST: usize = 64 << 20;
/// How long we trust that a port is still the program's. To look costs much on a Mac.
const KNOWN: Duration = Duration::from_secs(60);

/// What the program serves here.
#[derive(Clone)]
pub struct Local {
    client: Client,
    serves: Arc<dyn Fn(u16) -> bool + Send + Sync>,
    known: Arc<Mutex<HashMap<u16, Instant>>>,
}

impl Local {
    /// `serves` says whether the program, or something below it, listens on a port. It may block.
    pub fn new(client: Client, serves: impl Fn(u16) -> bool + Send + Sync + 'static) -> Local {
        Local { client, serves: Arc::new(serves), known: Arc::default() }
    }

    async fn is_its(&self, port: u16) -> bool {
        let lock = || self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if lock().get(&port).is_some_and(|seen| seen.elapsed() < KNOWN) {
            return true;
        }
        let serves = self.serves.clone();
        let its = tokio::task::spawn_blocking(move || serves(port)).await.unwrap_or(false);
        if its {
            lock().insert(port, Instant::now());
        }
        its
    }

    /// Sends a request and gives the answer as soon as its head is there.
    pub async fn send(&self, asked: Http, body: Vec<u8>) -> Result<Response, Failed> {
        let refused = |words: &str| (Error::NotAllowed, format!("{}: {words}", asked.url));
        let url = Url::parse(&asked.url).map_err(|_| refused("not an address"))?;
        let here = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if url.scheme() != "http" || !here {
            return Err(refused("not on this computer"));
        }
        if !self.is_its(url.port_or_known_default().unwrap_or(80)).await {
            return Err(refused("not served by its program"));
        }
        let method = Method::from_bytes(asked.method.as_bytes());
        let method = method.map_err(|_| refused("not a method"))?;
        let mut request = self.client.request(method, url);
        for (name, value) in &asked.headers {
            request = request.header(name, value);
        }
        if !body.is_empty() {
            request = request.body(body);
        }
        match timeout(within(&asked), request.send()).await {
            Ok(Ok(answer)) => Ok(answer),
            // It never got there, so it can be asked again.
            Ok(Err(why)) if why.is_connect() || why.is_builder() => {
                Err((Error::NotSent, why.to_string()))
            }
            Ok(Err(why)) => Err((Error::Unsure, why.to_string())),
            Err(_) => Err((Error::Unsure, "no answer in time".into())),
        }
    }
}

/// How long all of it may take.
pub fn within(asked: &Http) -> Duration {
    if asked.within == 0 { WITHIN } else { Duration::from_millis(u64::from(asked.within)) }
}

/// The whole body.
pub async fn body(mut answer: Response, within: Duration) -> Result<Vec<u8>, Failed> {
    let mut bytes = Vec::new();
    let all = async {
        loop {
            match answer.chunk().await {
                Ok(Some(more)) if bytes.len() + more.len() <= LARGEST => {
                    bytes.extend_from_slice(&more);
                }
                Ok(Some(_)) => return Err((Error::TooLarge, "the answer is too large".into())),
                Ok(None) => return Ok(()),
                Err(why) => return Err((Error::Unsure, why.to_string())),
            }
        }
    };
    timeout(within, all).await.unwrap_or(Err((Error::Unsure, "no whole answer in time".into())))?;
    Ok(bytes)
}

/// The headers that are text.
pub fn headers(answer: &Response) -> Vec<(String, String)> {
    let text = |(name, value): (&reqwest::header::HeaderName, &reqwest::header::HeaderValue)| {
        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
    };
    answer.headers().iter().filter_map(text).collect()
}
