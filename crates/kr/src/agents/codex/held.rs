// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped Codex. At the desk the words go back to the box
//! then, so here too nothing sends them until the person says so.

use super::act;
use super::shared::{Shared, UNHEARD};
use crate::agents::no;
use crate::hub::Cx;
use kr_wire::{Got, When, Why};
use serde_json::json;
use std::sync::Arc;

/// Takes what waits out of Codex's queue. Left there, Codex would run it after whatever turn came
/// next. `ids` are those that waited when the stop came.
pub async fn hold(cx: Cx, shared: Arc<Shared>, thread: String, ids: Vec<String>) {
    let params = json!({ "threadId": thread, "limit": 100 });
    let Ok(listed) = shared.call("thread/queue/list", params).await else { return };
    for id in ids {
        let mut queued = listed["data"].as_array().into_iter().flatten();
        if let Some(queued) = queued.find(|queued| queued["clientUserMessageId"] == id.as_str()) {
            let params = json!({ "threadId": thread, "queuedSubmissionId": queued["id"] });
            // If it can't be taken out, Codex has started on it.
            let deleted = shared.call("thread/queue/delete", params).await;
            if !deleted.is_ok_and(|reply| reply["deleted"] == true) {
                continue;
            }
        }
        // One that isn't there never got there: it too is the person's to send again.
        cx.hold(&id);
    }
}

/// "Send": it starts at once, or waits its turn if Codex works again by now.
pub async fn send(cx: &Cx, shared: &Shared, id: &str) -> Got {
    let thread = match act::conversation(shared) {
        Ok(thread) => thread,
        Err(not_yet) => return not_yet,
    };
    let message = match cx.claim(id, &thread.id) {
        Ok(message) => message,
        Err(not_now) => return not_now,
    };
    match act::send(cx, shared, id.to_owned(), thread, &message, When::Queue).await {
        Ok(()) => Got::Done,
        // Codex may have it all the same, so it stays as one that waits.
        Err(why) if why == UNHEARD => no(Why::Other, &why),
        Err(why) => {
            cx.hold(id);
            no(Why::Other, &why)
        }
    }
}
