// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped OpenCode. Left in its queue they would go out with
//! whatever is said next, so they are taken out and kept here until the person says so.

use super::api::Api;
use super::shared::Shared;
use crate::agents::no;
use crate::hub::{Cx, Queued};
use kr_wire::{Got, Why};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Larger files than this are named by where they are, not by their bytes: what is held back is
/// saved with the session, and a save has room for little.
const SMALL: usize = 1 << 20;

/// Takes what waits out of OpenCode's queue. Left there, it would go out with whatever is said
/// next. `ids` are those that waited when the stop came.
pub async fn hold(cx: Cx, api: Api, shared: Arc<Shared>, session: String, ids: Vec<String>) {
    let path = format!("/api/session/{session}/inbox");
    let Ok(inbox) = api.search(&path, &[]).await else { return };
    for id in ids {
        let Some(waiting) = inbox.iter().find(|one| one["id"] == id.as_str()) else {
            // OpenCode has taken it, as its history says, or it never got there. That history can
            // be longer than what is read again after a restart.
            match api.get(&format!("/api/session/{session}/message/{id}")).await {
                Ok(_) => {
                    cx.took(&id);
                }
                Err(refused) if refused.missing => cx.hold(&id),
                // We can't tell, so it stays as it is: sending it again could say it twice.
                Err(_) => {}
            }
            continue;
        };
        // With the bytes that the queue has, where they are small: the file may be another by the
        // time it goes out.
        let payload = &waiting["payload"];
        let files = super::items::files(payload);
        let text = payload["text"].as_str().unwrap_or_default().to_owned();
        let send = self::body(&waiting["id"], payload);
        cx.queue(
            &id,
            Queued { conversation: session.clone(), text, files, send, ..Queued::default() },
        );
        // Told before: the event that says it is gone may be here before the answer.
        shared.state().taking.insert(id.clone(), false);
        match api.delete(&format!("{path}/{id}")).await {
            Ok(_) => confirmed(&cx, &shared, &id),
            // OpenCode has started on it.
            Err(refused) if !refused.unsure => {
                shared.state().taking.remove(&id);
            }
            // Its event will tell.
            Err(_) => {}
        }
    }
}

/// OpenCode says that a message which we took out is gone, and only then is it held.
pub fn confirmed(cx: &Cx, shared: &Shared, id: &str) {
    let first =
        shared.state().taking.get_mut(id).is_some_and(|held| !std::mem::replace(held, true));
    if first {
        cx.hold(id);
    }
}

/// "Send": it starts at once, or waits its turn if OpenCode works again by now.
pub async fn send(cx: &Cx, shared: &Shared, id: &str) -> Got {
    let (api, session) = {
        let state = shared.state();
        (state.api.clone(), state.next.clone().or_else(|| state.session.clone()))
    };
    let Some(api) = api else { return super::act::gone() };
    let Some(session) = session else {
        return no(Why::NotNow, "Open the conversation that it was written in first.");
    };
    let message = match cx.claim(id, &session) {
        Ok(message) => message,
        Err(not_now) => return not_now,
    };
    let path = format!("/api/session/{session}/prompt");
    match api.post(&path, &message.send).await {
        Ok(_) => Got::Done,
        // OpenCode may have it all the same, so then it stays as one that waits.
        Err(refused) => {
            if !refused.unsure {
                cx.hold(id);
            }
            super::act::failed(refused)
        }
    }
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
        // The bytes that the queue has, before the file that they came from, unless they are too
        // many to keep and the file is there to be read again.
        let source = file["source"]["uri"].as_str().filter(|uri| uri.starts_with("file:"));
        let uri = match file["data"].as_str() {
            Some(data) if data.len() <= SMALL || source.is_none() => {
                let mime = file["mime"].as_str().unwrap_or("application/octet-stream");
                format!("data:{mime};base64,{data}")
            }
            _ => source.or(file["source"]["uri"].as_str()).unwrap_or_default().to_owned(),
        };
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
    fn what_the_queue_holds_as_bytes_goes_out_as_those_bytes() {
        let payload = json!({ "text": "look", "files": [
            { "data": "YQ==", "mime": "text/plain", "name": "a", "source": { "uri": "file:///a" } },
            { "mime": "image/png", "source": { "uri": "file:///b" } },
        ] });
        let body = body(&"msg_1".into(), &payload);
        assert_eq!(body["files"][0], json!({ "uri": "data:text/plain;base64,YQ==", "name": "a" }));
        assert_eq!(body["files"][1], json!({ "uri": "file:///b" }));
        // Too large to keep: the file is named instead.
        let payload = json!({ "files": [{ "data": "A".repeat(SMALL + 4), "source": { "uri": "file:///big" } }] });
        assert_eq!(
            self::body(&"msg_2".into(), &payload)["files"][0],
            json!({ "uri": "file:///big" })
        );
    }
}
