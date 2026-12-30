// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! HTTP to what a plugin's own program serves on this computer, and to nothing else.

use crate::api::{Error, Http};
use crate::cut;
use crate::files::Failed;
use crate::life::{Lasts, Room};
use crate::mail::Shared;
use crate::streams::OVER;
use reqwest::{Client, Method, Response, Url};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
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
    serves: Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>,
    known: Arc<Mutex<Known>>,
    /// Whoever looks for an address.
    looks: Arc<tokio::sync::Mutex<()>>,
}

/// Whether an address is the program's, and since when that is known.
type Known = HashMap<SocketAddr, (bool, Instant)>;

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

impl Local {
    /// `serves` says whether it is the program, or something below it, that answers at an address of
    /// this computer: another program can have the same port at 127.0.0.1 or at ::1. It may block.
    /// The client may follow no redirect and use no proxy.
    pub fn new(
        client: Client,
        serves: impl Fn(SocketAddr) -> bool + Send + Sync + 'static,
    ) -> Local {
        let (known, looks) = (Arc::default(), Arc::default());
        Local { client, serves: Arc::new(serves), known, looks }
    }

    async fn is_its(&self, at: SocketAddr, shared: &Arc<Shared>) -> bool {
        if let Some(its) = self.known(at) {
            return its;
        }
        // One look at a time: the others then know what it found.
        let turn = self.looks.clone().lock_owned().await;
        if let Some(its) = self.known(at) {
            return its;
        }
        // It goes on when nobody waits for it any more, so that a slow one is of use for the next.
        let (local, shared) = (self.clone(), shared.clone());
        let look = move || {
            let _turn = turn;
            let began = Instant::now();
            let its = (local.serves)(at);
            shared.counts(began);
            local.all_known().insert(at, (its, Instant::now()));
            its
        };
        tokio::task::spawn_blocking(look).await.unwrap_or(false)
    }

    fn known(&self, at: SocketAddr) -> Option<bool> {
        let (its, seen) = *self.all_known().get(&at)?;
        (seen.elapsed() < if its { ITS } else { NOT_ITS }).then_some(its)
    }

    fn all_known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sends a request, if what it is for still lasts then, and gives the answer as soon as its head
    /// is there.
    pub async fn send(
        &self,
        shared: &Arc<Shared>,
        (asked, body): (Http, Vec<u8>),
        lasts: Lasts,
        until: tokio::time::Instant,
    ) -> Result<Response, Failed> {
        let refused = |words: &str| (Error::NotAllowed, format!("{}: {words}", asked.url));
        let mut url = Url::parse(&asked.url).map_err(|_| refused("not an address"))?;
        let places: &[IpAddr] = match url.host_str() {
            Some("127.0.0.1") => &[V4],
            Some("[::1]") => &[V6],
            Some("localhost") => &[V4, V6],
            _ => &[],
        };
        if url.scheme() != "http" || places.is_empty() {
            return Err(refused("not on this computer"));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        let its = async {
            for place in places {
                let at = SocketAddr::new(*place, port);
                if self.is_its(at, shared).await {
                    return Some(at);
                }
            }
            None
        };
        let at = match timeout_at(until, its).await {
            Ok(Some(at)) => at,
            Ok(None) => return Err(refused("not served by its program")),
            Err(_) => return Err((Error::NotSent, "nobody knows yet whose port it is".into())),
        };
        let method = Method::from_bytes(asked.method.as_bytes());
        let method = method.map_err(|_| refused("not a method"))?;
        // It goes to the address that was looked at, and the program still sees the name.
        let name = url.host_str().unwrap_or_default().to_owned();
        let _ = url.set_ip_host(at.ip());
        let mut request = self.client.request(method, url);
        if places.len() > 1 && !asked.headers.iter().any(|(of, _)| of.eq_ignore_ascii_case("host"))
        {
            request = request.header(reqwest::header::HOST, format!("{name}:{port}"));
        }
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
            Ok(Err(why)) if why.is_builder() => Err((Error::NotSent, why.to_string())),
            // It never got there, so it can be asked again.
            Ok(Err(why)) if why.is_connect() => {
                // Whoever listens there next may be somebody else.
                self.all_known().remove(&at);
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
) -> Result<(Vec<u8>, OwnedSemaphorePermit), Failed> {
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
    let has = room.take(bytes.len() as u64).await?;
    Ok((bytes, has))
}

/// The headers that are text.
pub fn headers(answer: &Response) -> Vec<(String, String)> {
    let text = |(name, value): (&reqwest::header::HeaderName, &reqwest::header::HeaderValue)| {
        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
    };
    answer.headers().iter().filter_map(text).collect()
}
