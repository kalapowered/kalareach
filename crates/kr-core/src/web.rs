// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A port of a machine's localhost on this phone's loopback. Each TCP connection here is one stream
//! to the machine, so WebSockets and event streams pass through as they are.

use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::Connection;
use kr_net::{Frames, send};
use kr_wire::{Open, Opened};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{sleep, timeout};

const REACH: Duration = Duration::from_secs(10);
/// More connections than a web view opens to one address.
const MOST: usize = 64;

/// A port of a machine, on this phone, until it is dropped.
#[derive(uniffi::Object)]
pub struct WebApp {
    port: u16,
    serving: AbortHandle,
}

#[uniffi::export]
impl WebApp {
    /// "http://localhost:5173/"
    pub fn url(&self) -> String {
        format!("http://localhost:{}/", self.port)
    }

    pub fn stop(&self) {
        self.serving.abort();
    }
}

impl Drop for WebApp {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Both loopback addresses, because "localhost" may mean either to the web view.
struct Listeners {
    v4: TcpListener,
    v6: Option<TcpListener>,
}

impl Listeners {
    async fn bind(port: u16) -> io::Result<Listeners> {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = v4.local_addr()?.port();
        let v6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(v6) => Some(v6),
            // Something else has the port there, and it would get the web view's requests.
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
            // A phone without IPv6 on loopback.
            Err(_) => None,
        };
        Ok(Listeners { v4, v6 })
    }

    /// A port that is free on both.
    async fn anywhere() -> io::Result<Listeners> {
        let mut bound = Listeners::bind(0).await;
        for _ in 0..4 {
            if bound.is_ok() {
                break;
            }
            bound = Listeners::bind(0).await;
        }
        bound
    }

    async fn accept(&self) -> std::io::Result<TcpStream> {
        let v6 = async {
            match &self.v6 {
                Some(v6) => v6.accept().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            accepted = self.v4.accept() => accepted.map(|(stream, _)| stream),
            accepted = v6 => accepted.map(|(stream, _)| stream),
        }
    }
}

pub(crate) async fn open(
    shared: Arc<Shared>,
    machine: String,
    port: u16,
) -> Result<Arc<WebApp>, Trouble> {
    // Say now if nothing is there, not when the page fails to load.
    let connection = shared.connection(&machine, REACH, || false).await?;
    let gone = Trouble::unreachable(&shared.model().name_of(&machine));
    match timeout(REACH, forward(&connection, port)).await {
        Ok(Ok(_)) => {}
        Ok(Err(Some(trouble))) => return Err(trouble),
        _ => return Err(gone),
    }
    // The same number as on the machine, so that the app's own addresses work. Another one if
    // something on the phone has it.
    let listeners = match Listeners::bind(port).await {
        Ok(listeners) => listeners,
        Err(_) => Listeners::anywhere()
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a port."))?,
    };
    let local = listeners
        .v4
        .local_addr()
        .map_err(|_| Trouble::here("This phone couldn't open a port."))?
        .port();
    let serving = shared.handle.spawn(serve(shared.clone(), machine, port, local, listeners));
    Ok(Arc::new(WebApp { port: local, serving: serving.abort_handle() }))
}

async fn serve(shared: Arc<Shared>, machine: String, port: u16, local: u16, first: Listeners) {
    let mut listeners = Some(first);
    let mut active = shared.active.subscribe();
    let mut carried = JoinSet::new();
    loop {
        let Some(open) = &listeners else {
            // Nothing is open while the app is away: a phone may kill listening sockets then, and
            // other apps have no business with them.
            if !*active.borrow_and_update() {
                if active.changed().await.is_err() {
                    return;
                }
                continue;
            }
            listeners = Listeners::bind(local).await.ok();
            if listeners.is_none() {
                sleep(Duration::from_secs(1)).await;
            }
            continue;
        };
        tokio::select! {
            accepted = open.accept() => match accepted {
                Ok(stream) if carried.len() < MOST => {
                    carried.spawn(carry(shared.clone(), machine.clone(), port, stream));
                }
                Ok(_) => {}
                Err(_) => listeners = None,
            },
            changed = active.changed() => {
                if changed.is_err() {
                    return;
                }
                listeners = None;
            }
            Some(_) = carried.join_next() => {}
        }
    }
}

type Pipe = tokio::io::Join<kr_net::iroh::endpoint::RecvStream, kr_net::iroh::endpoint::SendStream>;

/// A stream to the port. `Err(None)` when the connection broke.
async fn forward(connection: &Connection, port: u16) -> Result<Pipe, Option<Trouble>> {
    let (mut to, from) = connection.open_bi().await.map_err(|_| None)?;
    send(&mut to, &Open::Forward { port }).await.map_err(|_| None)?;
    let mut from = Frames::new(from);
    match from.next::<Opened>().await {
        Ok(Some(Opened::Forwarding)) => Ok(tokio::io::join(from.into_stream(), to)),
        Ok(Some(Opened::No { failure })) => Err(Some(failure.into())),
        _ => Err(None),
    }
}

async fn carry(shared: Arc<Shared>, machine: String, port: u16, mut tcp: TcpStream) {
    let reached = async {
        let connection = shared.connection(&machine, REACH, || false).await.map_err(Some)?;
        timeout(REACH, forward(&connection, port)).await.map_err(|_| None)?
    };
    match reached.await {
        Ok(mut pipe) => {
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut pipe).await;
        }
        Err(trouble) => {
            let text = trouble.map_or_else(|| "The connection broke.".into(), |t| t.to_string());
            let reply = format!(
                "HTTP/1.1 502 Bad Gateway\r\ncontent-type: text/plain; charset=utf-8\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = tcp.write_all(reply.as_bytes()).await;
            let _ = tcp.shutdown().await;
        }
    }
}
