// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! HTTP to what a plugin's own program serves on this computer, and to nothing else.

use crate::api::{Error, Http};
use crate::cut;
use crate::files::Failed;
use crate::life::{Lasts, Room};
use crate::streams::OVER;
use reqwest::{Client, Method, Response, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout_at;

/// If the plugin names no limit.
const WITHIN: Duration = Duration::from_secs(15);
/// A longer answer is none, also if its strings are cut.
const LARGEST: usize = 64 << 20;
/// Only one at a time grows beyond this.
const SMALL: usize = 1 << 20;
/// How long we trust that a port is the program's, or isn't. To look costs much on a Mac.
const ITS: Duration = Duration::from_secs(60);
const NOT_ITS: Duration = Duration::from_millis(500);

/// What the program serves here.
#[derive(Clone)]
pub struct Local {
    client: Client,
    serves: Arc<dyn Fn(u16) -> bool + Send + Sync>,
    known: Arc<Mutex<HashMap<u16, (bool, Instant)>>>,
    /// Whoever looks for a port.
    looks: Arc<tokio::sync::Mutex<()>>,
}

impl Local {
    /// `serves` says whether the program, or something below it, listens on a port. It may block.
    /// The client may follow no redirect and use no proxy.
    pub fn new(client: Client, serves: impl Fn(u16) -> bool + Send + Sync + 'static) -> Local {
        let (known, looks) = (Arc::default(), Arc::default());
        Local { client, serves: Arc::new(serves), known, looks }
    }

    async fn is_its(&self, port: u16) -> bool {
        if let Some(its) = self.known(port) {
            return its;
        }
        // One look at a time: the others then know what it found.
        let _turn = self.looks.lock().await;
        if let Some(its) = self.known(port) {
            return its;
        }
        let serves = self.serves.clone();
        let its = tokio::task::spawn_blocking(move || serves(port)).await.unwrap_or(false);
        self.all_known().insert(port, (its, Instant::now()));
        its
    }

    fn known(&self, port: u16) -> Option<bool> {
        let (its, seen) = *self.all_known().get(&port)?;
        (seen.elapsed() < if its { ITS } else { NOT_ITS }).then_some(its)
    }

    fn all_known(&self) -> MutexGuard<'_, HashMap<u16, (bool, Instant)>> {
        self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sends a request, if what it is for still lasts then, and gives the answer as soon as its head
    /// is there.
    pub async fn send(
        &self,
        asked: Http,
        body: Vec<u8>,
        lasts: Lasts,
        until: tokio::time::Instant,
    ) -> Result<Response, Failed> {
        let refused = |words: &str| (Error::NotAllowed, format!("{}: {words}", asked.url));
        let url = Url::parse(&asked.url).map_err(|_| refused("not an address"))?;
        let here = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if url.scheme() != "http" || !here {
            return Err(refused("not on this computer"));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        match timeout_at(until, self.is_its(port)).await {
            Ok(true) => {}
            Ok(false) => return Err(refused("not served by its program")),
            Err(_) => return Err((Error::NotSent, "nobody knows yet whose port it is".into())),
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
        if !lasts() {
            return Err((Error::NotSent, OVER.into()));
        }
        match timeout_at(until, request.send()).await {
            Ok(Ok(answer)) => Ok(answer),
            // It never got there, so it can be asked again.
            Ok(Err(why)) if why.is_connect() || why.is_builder() => {
                // Whoever listens there next may be somebody else.
                self.all_known().remove(&port);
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

/// The whole body, at most so many bytes of it once its strings are cut, and its room.
pub async fn body(
    mut answer: Response,
    until: tokio::time::Instant,
    cut: Option<u32>,
    most: usize,
    room: &Room,
) -> Result<(Vec<u8>, Option<OwnedSemaphorePermit>), Failed> {
    let too_large = || (Error::TooLarge, "the answer is too large".to_owned());
    let largest = if cut.is_some() { LARGEST } else { most };
    let mut bytes = Vec::new();
    let mut turn = None;
    let all = async {
        let unsure = |why: reqwest::Error| (Error::Unsure, why.to_string());
        while let Some(more) = answer.chunk().await.map_err(unsure)? {
            if bytes.len() + more.len() > largest {
                return Err(too_large());
            }
            bytes.extend_from_slice(&more);
            if bytes.len() > SMALL && turn.is_none() {
                turn = room.large.acquire().await.ok();
            }
        }
        Ok(())
    };
    timeout_at(until, all)
        .await
        .unwrap_or(Err((Error::Unsure, "no whole answer in time".into())))?;
    if let Some(longest) = cut {
        let mut short = Vec::new();
        cut::strings(&bytes, longest as usize, &mut short);
        bytes = short;
        if bytes.len() > most {
            return Err(too_large());
        }
    }
    let has = room.take(bytes.len() as u64).await;
    Ok((bytes, has))
}

/// The headers that are text.
pub fn headers(answer: &Response) -> Vec<(String, String)> {
    let text = |(name, value): (&reqwest::header::HeaderName, &reqwest::header::HeaderValue)| {
        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
    };
    answer.headers().iter().filter_map(text).collect()
}
