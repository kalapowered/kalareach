// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One request over a connection of its own, apart from the connections that screens use: an
//! answer from a notification while the app is closed, and the goodbye to a removed machine.

use crate::trouble::{Trouble, done};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{Frames, send};
use kr_wire::{Event, Got, Hello, Open, Request};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// Tries until the machine has replied or there is no time for another try.
pub(crate) async fn deliver(
    endpoint: &Endpoint,
    machine: EndpointId,
    name: &str,
    hello: &Hello,
    request: &Request,
    deadline: Instant,
) -> Result<(), Trouble> {
    loop {
        let attempt = async {
            let connection =
                endpoint.connect(kr_net::address(machine), kr_wire::ALPN).await.ok()?;
            let talk = async {
                let (mut to, from) = connection.open_bi().await.ok()?;
                send(&mut to, &Open::Control { hello: hello.clone() }).await.ok()?;
                send(&mut to, request).await.ok()?;
                let mut events = Frames::new(from);
                loop {
                    if let Event::Reply { id, got } = events.next::<Event>().await.ok()??
                        && id == request.id
                    {
                        return Some(got);
                    }
                }
            };
            let got: Option<Got> = talk.await;
            if got.is_none() {
                // A machine that won't have this phone says so as it closes.
                let _ = timeout(Duration::from_secs(1), connection.closed()).await;
            }
            let code = connection.close_reason().as_ref().and_then(kr_net::closed_with);
            connection.close(0u32.into(), b"");
            match (got, code) {
                (Some(got), _) => Some(done(got)),
                (None, Some(kr_wire::closed::NOT_PAIRED)) => Some(Err(Trouble::not_paired(name))),
                _ => None,
            }
        };
        if let Ok(Some(result)) = timeout(Duration::from_secs(8), attempt).await {
            return result;
        }
        if Instant::now() + Duration::from_secs(1) >= deadline {
            return Err(Trouble::unreachable(name));
        }
        sleep(Duration::from_millis(500)).await;
    }
}
