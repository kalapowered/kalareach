// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! HTTP to what a plugin's own program serves on this computer, and to nothing else.

use crate::api::{Error, Http};
use crate::cut;
use crate::files::Failed;
use crate::life::{Lasts, Room};
use crate::mail::Shared;
use crate::streams::OVER;
use reqwest::{Client, ClientBuilder, Method, Response, Url};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout_at;
use tower::BoxError;
use tower::util::AndThenLayer;

/// If the plugin names no limit.
const WITHIN: Duration = Duration::from_secs(15);
/// A longer answer is none, also if its strings are cut.
const LARGEST: usize = 64 << 20;
/// Only one at a time grows beyond this.
const SMALL: usize = 1 << 20;
/// How long we trust that a port is the program's, or isn't, to say which one a request is for. To
/// look costs much on a Mac.
const ITS: Duration = Duration::from_secs(60);
const NOT_ITS: Duration = Duration::from_millis(500);
/// Of more addresses than this we start again with their connections.
const ADDRESSES: usize = 16;

/// What the program serves here.
#[derive(Clone)]
pub struct Local {
    builder: Arc<dyn Fn() -> Option<ClientBuilder> + Send + Sync>,
    /// One for each address, which looks who is there with every connection that it makes.
    clients: Arc<Mutex<HashMap<SocketAddr, Client>>>,
    looks: Arc<Looks>,
}

/// Who answers at an address.
struct Looks {
    serves: Box<dyn Fn(SocketAddr) -> bool + Send + Sync>,
    known: Mutex<Known>,
    /// Whoever looks for an address.
    turn: Arc<tokio::sync::Mutex<()>>,
}

/// Whether an address is the program's, by a look that began then.
type Known = HashMap<SocketAddr, (bool, Instant)>;

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

impl Looks {
    /// `after`: only a look that began after this counts.
    async fn is_its(
        self: &Arc<Self>,
        at: SocketAddr,
        shared: &Arc<Shared>,
        after: Option<Instant>,
    ) -> bool {
        if let Some(its) = self.known(at, after) {
            return its;
        }
        // One look at a time: the others then know what it found.
        let turn = self.turn.clone().lock_owned().await;
        if let Some(its) = self.known(at, after) {
            return its;
        }
        // It goes on when nobody waits for it any more, so that a slow one is of use for the next.
        let (looks, shared) = (self.clone(), shared.clone());
        let look = move || {
            let _turn = turn;
            let began = Instant::now();
            let its = (looks.serves)(at);
            shared.counts(began);
            lock(&looks.known).insert(at, (its, began));
            its
        };
        tokio::task::spawn_blocking(look).await.unwrap_or(false)
    }

    fn known(&self, at: SocketAddr, after: Option<Instant>) -> Option<bool> {
        let (its, began) = *lock(&self.known).get(&at)?;
        let counts = match after {
            Some(after) => began >= after,
            None => began.elapsed() < if its { ITS } else { NOT_ITS },
        };
        counts.then_some(its)
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Local {
    /// `serves` says whether it is the program, or something below it, that answers at an address of
    /// this computer: another program can have the same port at 127.0.0.1 or at ::1. It may block.
    /// What `builder` makes may follow no redirect and use no proxy.
    pub fn new(
        builder: impl Fn() -> Option<ClientBuilder> + Send + Sync + 'static,
        serves: impl Fn(SocketAddr) -> bool + Send + Sync + 'static,
    ) -> Local {
        let (known, turn) = (Mutex::default(), Arc::default());
        let looks = Arc::new(Looks { serves: Box::new(serves), known, turn });
        Local { builder: Arc::new(builder), clients: Arc::default(), looks }
    }

    /// The program may end at any moment, and another one take its address. So who is there counts
    /// only once we are connected: a connection stays with whoever took it. We can see who listens
    /// there then, and not who took it. So one that took it and left the address to the program again
    /// within that moment would pass.
    fn client(&self, at: SocketAddr, shared: &Arc<Shared>) -> Option<Client> {
        let mut clients = lock(&self.clients);
        if let Some(client) = clients.get(&at) {
            return Some(client.clone());
        }
        let (looks, shared) = (self.looks.clone(), shared.clone());
        let is_its = move |connection| {
            let (looks, shared, connected) = (looks.clone(), shared.clone(), Instant::now());
            async move {
                match looks.is_its(at, &shared, Some(connected)).await {
                    true => Ok(connection),
                    false => Err(BoxError::from("another program answers there now")),
                }
            }
        };
        let client = (self.builder)()?.connector_layer(AndThenLayer::new(is_its)).build().ok()?;
        if clients.len() == ADDRESSES {
            clients.clear();
        }
        clients.insert(at, client.clone());
        Some(client)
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
                if self.looks.is_its(at, shared, None).await {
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
        let Some(client) = self.client(at, shared) else {
            return Err((Error::NotSent, "no request can be made here".into()));
        };
        let mut request = client.request(method, url);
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
                lock(&self.looks.known).remove(&at);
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
