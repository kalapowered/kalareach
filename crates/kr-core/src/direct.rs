// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One request over a connection of its own, apart from the connections that screens use: a tap on
//! a notification while the app isn't in front, and the goodbye to a removed machine.

use crate::push;
use crate::shared::Shared;
use crate::store::random_name;
use crate::trouble::{Trouble, done};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{Frames, send};
use kr_wire::{Call, Event, Got, Hello, Open, Request};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout, timeout_at};

/// Who the core says it is.
pub(crate) fn hello(shared: &Shared) -> Hello {
    Hello {
        wire: kr_wire::WIRE,
        app: shared.setup.version.clone(),
        name: shared.setup.phone.clone(),
        system: shared.setup.system.clone(),
    }
}

/// Asks a machine one thing while the app isn't in front, when nothing connects by itself.
pub(crate) async fn alone(
    shared: &Shared,
    machine: &str,
    call: Call,
    limit: Duration,
) -> Result<(), Trouble> {
    let name = shared.model().name_of(machine);
    let id: EndpointId = machine.parse().map_err(|_| Trouble::not_paired(&name))?;
    let request = Request { id: 1, key: Some(random_name()), call };
    let endpoint = shared.net.endpoint().await?;
    let deadline = Instant::now() + limit;
    let hello = hello(shared);
    let delivery = deliver(&endpoint, id, &name, &hello, &request, deadline);
    let result =
        timeout_at(deadline, delivery).await.unwrap_or_else(|_| Err(Trouble::unreachable(&name)));
    push::settle(shared).await;
    result
}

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
