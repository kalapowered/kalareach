// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One request over a connection of its own, apart from the connections that screens use: a tap on
//! a notification while the app isn't in front, and the goodbye to a removed machine.

use crate::calls::BACK;
use crate::push;
use crate::remote::{STEP, arriving};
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
    let request = Request { id: 1, key: Some(random_name()), within: None, call };
    // A button can start the app, which then comes to the front and hears of its network while
    // this is under way. A newer endpoint would take this one's place at the relay.
    let hold = shared.net.hold().await;
    let endpoint = shared.net.endpoint().await?;
    let deadline = Instant::now() + limit;
    let hello = hello(shared);
    let begin = Some(deadline - BACK.min(limit));
    let result = deliver(&endpoint, id, &name, &hello, request, begin, deadline).await;
    drop(hold);
    // Not left for the next connection: what the phone keeps of the machine goes now.
    if let Err(Trouble::NotPaired { .. }) = result {
        shared.removed_there(machine);
    }
    push::settle(shared).await;
    result
}

/// Tries until the machine has replied or there is no time for another try. The machine begins the
/// request by `begin` or not at all; nothing: whenever it gets to it.
pub(crate) async fn deliver(
    endpoint: &Endpoint,
    machine: EndpointId,
    name: &str,
    hello: &Hello,
    mut request: Request,
    begin: Option<Instant>,
    deadline: Instant,
) -> Result<(), Trouble> {
    // Once it may have left, nobody can say that nothing came of it.
    let mut sent = false;
    loop {
        if !sent && begin.is_some_and(|begin| begin <= Instant::now()) {
            return Err(Trouble::no_answer(name, false));
        }
        let attempt = async {
            let dial = endpoint.connect(kr_net::address(machine), kr_wire::ALPN);
            let connection = timeout(STEP, dial).await.ok()?.ok()?;
            let talk = async {
                let opening = async {
                    let (mut to, from) = connection.open_bi().await.ok()?;
                    send(&mut to, &Open::Control { hello: hello.clone() }).await.ok()?;
                    Some((to, from))
                };
                let (mut to, from) = timeout(STEP, opening).await.ok()??;
                request.within = begin.map(|begin| {
                    let left = begin.saturating_duration_since(Instant::now());
                    u32::try_from(left.as_millis()).unwrap_or(u32::MAX)
                });
                // Not for the first time once it may no longer be begun: a `kr` from before
                // `within` would do it.
                if !sent && request.within == Some(0) {
                    return None;
                }
                sent = true;
                timeout(STEP, send(&mut to, &request)).await.ok()?.ok()?;
                // The computer sends all it has before the reply (see `arriving`).
                let mut events = Frames::new(from);
                loop {
                    if let Event::Reply { id, got } = arriving(&mut events).await?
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
        if let Ok(Some(result)) = timeout_at(deadline, attempt).await {
            return result;
        }
        if Instant::now() + Duration::from_secs(1) >= deadline {
            return Err(Trouble::no_answer(name, sent));
        }
        sleep(Duration::from_millis(500)).await;
    }
}
