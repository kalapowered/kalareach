// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Tells a machine that was removed here to forget this phone, when it can be reached.

use crate::direct::{deliver, hello};
use crate::shared::Shared;
use crate::store::random_name;
use crate::trouble::Trouble;
use kr_net::iroh::EndpointId;
use kr_wire::{Call, Request};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// For one try.
const TRY: Duration = Duration::from_secs(10);
/// The longest pause between two tries.
const PAUSE: Duration = Duration::from_secs(60);

/// Goes on until the machine has heard it, or the person pairs with that machine again.
pub(crate) async fn say(shared: Arc<Shared>, machine: String, pairing: String) {
    let Ok(id) = machine.parse::<EndpointId>() else { return shared.left(&machine, &pairing) };
    let hello = hello(&shared);
    let call = Call::Leave { pairing: pairing.clone() };
    let request = Request { id: 1, key: Some(random_name()), within: None, call };
    let mut active = shared.active.subscribe();
    let mut pause = Duration::from_secs(1);
    while shared.is_leaving(&machine, &pairing) {
        if !*active.borrow_and_update() {
            if active.changed().await.is_err() {
                return;
            }
            pause = Duration::from_secs(1);
            continue;
        }
        if let Ok(endpoint) = shared.net.endpoint().await {
            let deadline = Instant::now() + TRY;
            let leave = request.clone();
            let said = deliver(&endpoint, id, "the computer", &hello, leave, None, deadline);
            tokio::select! {
                said = said => match said {
                    // It heard, or doesn't know this phone anyway.
                    Ok(()) | Err(Trouble::NotPaired { .. }) => {
                        return shared.left(&machine, &pairing);
                    }
                    Err(_) => {}
                },
                // The network changed: again at once, from the new endpoint.
                () = shared.net.renewed(&endpoint) => continue,
            }
        }
        tokio::select! {
            () = sleep(pause) => {}
            changed = active.changed() => if changed.is_err() { return },
        }
        pause = (pause * 2).min(PAUSE);
    }
}
