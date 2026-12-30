// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped OpenCode. Left in its queue they would go out with
//! whatever is said next, so they are taken out and kept here until the person says so.

use super::api::Api;
use super::items;
use super::shared::Shared;
use crate::agents::no;
use crate::hub::Cx;
use kr_wire::{Got, What, Why};
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub struct Held {
    pub session: String,
    /// As a phone showed it while it waited.
    payload: Value,
    /// As OpenCode takes it again, under the same id.
    body: Value,
}

impl Held {
    fn of(session: &str, waiting: &Value) -> Held {
        let payload = waiting["payload"].clone();
        let body = body(&waiting["id"], &payload);
        Held { session: session.to_owned(), payload, body }
    }

    /// The row of the conversation.
    pub fn shown(&self, held: bool) -> What {
        let text = self.payload["text"].as_str().unwrap_or_default().to_owned();
        What::Said { text, files: items::files(&self.payload), queued: true, held }
    }
}

/// Takes what waits in a stopped conversation out of OpenCode's queue.
pub async fn hold(api: Api, shared: Arc<Shared>, session: String) {
    let path = format!("/api/session/{session}/inbox");
    let Ok(inbox) = api.search(&path, &[]).await else { return };
    for waiting in inbox.iter().filter(|one| one["type"] == "user" && one["delivery"] == "queue") {
        let Some(id) = waiting["id"].as_str() else { continue };
        // Kept before it is taken out: the event that says so may be here before the answer.
        shared.state().held.insert(id.to_owned(), Held::of(&session, waiting));
        let deleted = api.delete(&format!("{path}/{id}")).await;
        if deleted.is_err_and(|refused| !refused.unsure) {
            shared.state().held.remove(id);
        }
    }
}

/// "Send": it starts at once, or waits its turn if OpenCode works again by now.
pub async fn send(cx: &Cx, shared: &Shared, id: &str) -> Got {
    let Some(api) = shared.state().api.clone() else { return super::act::gone() };
    let Some(held) = shared.state().held.remove(id) else {
        return no(Why::NothingThere, "That message isn't waiting any more.");
    };
    // Before it is sent: what OpenCode says next about it has to come after this.
    cx.put(id.to_owned(), held.shown(false));
    let path = format!("/api/session/{}/prompt", held.session);
    // Sending the same id twice does nothing, so one that may have arrived can be held again.
    match api.post(&path, &held.body).await {
        Ok(_) => Got::Done,
        Err(refused) => {
            cx.put(id.to_owned(), held.shown(true));
            shared.state().held.insert(id.to_owned(), held);
            super::act::failed(refused)
        }
    }
}

/// "Delete".
pub fn delete(cx: &Cx, shared: &Shared, id: &str) -> Got {
    if shared.state().held.remove(id).is_some() {
        let text = "A queued message was deleted.".to_owned();
        cx.put(id.to_owned(), What::Note { text, bad: false });
    }
    Got::Done
}

/// What the queue holds, as a prompt takes it. It refuses a field that it doesn't know.
fn body(id: &Value, payload: &Value) -> Value {
    let only = |from: &Value, keys: &[&str]| {
        let kept = keys.iter().filter(|key| !from[**key].is_null());
        kept.map(|key| ((*key).to_owned(), from[*key].clone())).collect::<Map<_, _>>()
    };
    let each = |name: &str, keys: &[&str]| {
        let all = payload[name].as_array().into_iter().flatten();
        all.map(|one| Value::Object(only(one, keys))).collect::<Vec<_>>()
    };
    let files = payload["files"].as_array().into_iter().flatten().map(|file| {
        let mut taken = only(file, &["name", "mention"]);
        // The queue has the file's bytes. One that came from a file goes by its name again.
        let uri = file["source"]["uri"].as_str().map(str::to_owned).unwrap_or_else(|| {
            let mime = file["mime"].as_str().unwrap_or("application/octet-stream");
            format!("data:{mime};base64,{}", file["data"].as_str().unwrap_or_default())
        });
        taken.insert("uri".to_owned(), uri.into());
        Value::Object(taken)
    });
    let mut body = json!({
        "id": id,
        // At once when OpenCode is idle, and in its turn if it works again by then.
        "delivery": "queue",
        "text": payload["text"],
        "files": files.collect::<Vec<_>>(),
        "agents": each("agents", &["name", "mention"]),
        "skills": each("skills", &["id", "mention"]),
    });
    if !payload["metadata"].is_null() {
        body["metadata"] = payload["metadata"].clone();
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_the_queue_holds_as_bytes_is_given_as_a_file_again() {
        let payload = json!({ "text": "look", "files": [
            { "data": "YQ==", "mime": "text/plain", "name": "a", "source": { "uri": "file:///a" } },
            { "data": "YQ==", "mime": "image/png" },
        ] });
        let body = body(&"msg_1".into(), &payload);
        assert_eq!(body["files"][0], json!({ "uri": "file:///a", "name": "a" }));
        assert_eq!(body["files"][1], json!({ "uri": "data:image/png;base64,YQ==" }));
    }
}
