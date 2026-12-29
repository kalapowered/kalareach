// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped Codex. At the desk the words go back to the box
//! then, so here too nothing sends them until the person says so.

use super::act;
use super::shared::Shared;
use crate::agents::no;
use crate::hub::Cx;
use kr_wire::{Got, What, When, Why};
use serde_json::{Value, json};
use std::sync::Arc;

pub struct Held {
    /// As a phone showed it while it waited.
    what: What,
    /// As Codex takes it.
    input: Vec<Value>,
}

/// Takes what waits out of Codex's queue. Left there, Codex would run it after whatever turn came
/// next.
pub async fn hold(cx: Cx, shared: Arc<Shared>, thread: String) {
    let params = json!({ "threadId": thread, "limit": 100 });
    let Ok(mut listed) = shared.call("thread/queue/list", params).await else { return };
    let Some(queued) = listed["data"].as_array_mut() else { return };
    for queued in queued {
        let id = queued["clientUserMessageId"].as_str().unwrap_or_default().to_owned();
        if !shared.state().queued.contains_key(&id) {
            continue;
        }
        let params = json!({ "threadId": thread, "queuedSubmissionId": queued["id"] });
        // If it can't be taken out, Codex has started on it.
        if shared.call("thread/queue/delete", params).await.is_err() {
            continue;
        }
        let Some(what) = shared.state().queued.remove(&id) else { continue };
        let input = queued["input"].as_array_mut().map(std::mem::take).unwrap_or_default();
        keep(&cx, &shared, id, Held { what, input });
    }
}

fn keep(cx: &Cx, shared: &Shared, id: String, held: Held) {
    let mut what = held.what.clone();
    if let What::Said { held, .. } = &mut what {
        *held = true;
    }
    cx.put(id.clone(), what);
    shared.state().held.insert(id, held);
}

/// "Send": it starts at once, or waits its turn if Codex works again by now.
pub async fn send(cx: &Cx, shared: &Shared, id: &str) -> Got {
    let thread = match act::conversation(shared) {
        Ok(thread) => thread,
        Err(not_yet) => return not_yet,
    };
    let Some(held) = shared.state().held.remove(id) else {
        return no(Why::NothingThere, "That message isn't waiting any more.");
    };
    cx.put(id.to_owned(), held.what.clone());
    let (input, what) = (held.input.clone(), held.what.clone());
    let got = act::send(cx, shared, id.to_owned(), thread, input, what, When::Queue).await;
    if got != Got::Done {
        keep(cx, shared, id.to_owned(), held);
    }
    got
}

/// "Delete".
pub fn delete(cx: &Cx, shared: &Shared, id: &str) -> Got {
    if shared.state().held.remove(id).is_some() {
        let text = "A queued message was deleted.".to_owned();
        cx.put(id.to_owned(), What::Note { text, bad: false });
    }
    Got::Done
}
