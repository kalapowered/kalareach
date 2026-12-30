// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person does from a phone: says something, or taps a button. Everything goes to the
//! server's API, so the screen at the desk shows it as it happens.

use super::api::{Api, Refused};
use super::held;
use super::items;
use super::link::Down;
use super::shared::Shared;
use crate::agents::no;
use crate::hub::{Cx, Queued, now};
use kr_wire::{Got, When, Why};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Somebody who typed into OpenCode this recently is at the desk, and may have a draft there.
const AT_DESK: u64 = 2 * 60 * 1000;

pub fn gone() -> Got {
    no(Why::Gone, "OpenCode isn't reachable right now.")
}

fn got(result: Result<Value, Refused>) -> Got {
    match result {
        Ok(_) => Got::Done,
        Err(refused) => failed(refused),
    }
}

/// A phone never hears that something didn't happen when it may have.
pub fn failed(refused: Refused) -> Got {
    match refused.unsure {
        true => no(Why::Other, "OpenCode didn't answer. Check before you try again."),
        false => no(Why::Other, &refused.words),
    }
}

fn api(shared: &Shared) -> Result<Api, Got> {
    let state = shared.state();
    if state.starting {
        return Err(no(Why::NotNow, "OpenCode is still starting."));
    }
    state.api.clone().ok_or_else(gone)
}

/// Has `kr opencode` end its screen. Nothing is typed, because a half-written line or an open box at
/// the desk would take the words for itself.
async fn quit(shared: &Shared) -> Got {
    let (screen, quits) = {
        let state = shared.state();
        (state.out.clone(), state.quits)
    };
    if !quits && screen.is_some() {
        return no(Why::Unsupported, "Quit OpenCode at the computer.");
    }
    match screen {
        Some(screen) if screen.send(Down::Quit).await.is_ok() => Got::Done,
        _ => gone(),
    }
}

pub async fn say(cx: &Cx, shared: &Shared, text: &str, files: &[String], when: When) -> Got {
    let text = text.trim_end();
    if let Some((name, rest)) = slash(text) {
        if !files.is_empty() {
            return no(Why::Unsupported, "A command can't take files. Send them without it.");
        }
        if matches!(name, "quit" | "exit") && rest.is_empty() {
            return quit(shared).await;
        }
        let known = shared.state().commands.iter().any(|command| command["name"] == name);
        if when == When::Now && (known || name == "new" || name == "compact") {
            let working = shared.state().session.clone();
            if let Some(session) = &working {
                shared.replaces(session);
            }
            let stopped = run(cx, shared, "opencode/stop", None).await;
            if stopped != Got::Done {
                return stopped;
            }
            // Compact refuses a conversation that still works.
            let session = {
                let state = shared.state();
                state.next.clone().or_else(|| state.session.clone())
            };
            if let Some(session) = session {
                shared.stopped(&session).await;
            }
        }
        return match name {
            "new" | "compact" => run(cx, shared, &format!("opencode/{name}"), None).await,
            _ if known => run(cx, shared, &format!("opencode/command/{name}"), Some(rest)).await,
            _ => no(Why::Unsupported, "Use the buttons for that, or type it in the terminal."),
        };
    }
    if text.is_empty() && files.is_empty() {
        return no(Why::Other, "There is nothing to say.");
    }
    let files: Vec<Value> = files.iter().filter_map(|path| attached(path)).collect();
    send(cx, shared, json!({ "text": text, "files": files }), when).await
}

fn attached(path: &str) -> Option<Value> {
    let uri = reqwest::Url::from_file_path(path).ok()?;
    let name = Path::new(path).file_name()?.to_string_lossy().into_owned();
    Some(json!({ "uri": uri.as_str(), "name": name }))
}

/// The command and what follows it in "/review the last change", but not in a path like "/tmp/a".
fn slash(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('/')?;
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_:.".contains(c);
    (!name.is_empty() && name.chars().all(plain)).then_some((name, rest.trim()))
}

/// The conversation on the screen, or a new one.
async fn session(cx: &Cx, shared: &Shared, api: &Api) -> Result<String, Got> {
    let session = {
        let state = shared.state();
        state.next.clone().or_else(|| state.session.clone())
    };
    match session {
        Some(session) => Ok(session),
        None => new(cx, shared, api).await,
    }
}

/// Starts a conversation and puts it on the screen.
async fn new(cx: &Cx, shared: &Shared, api: &Api) -> Result<String, Got> {
    let (agent, model) = {
        let state = shared.state();
        (state.agent.clone(), state.model.clone())
    };
    let mut body = json!({ "location": { "directory": api.folder() } });
    if !agent.is_empty() {
        body["agent"] = agent.into();
    }
    if let Some((provider, id)) = model {
        body["model"] = json!({ "providerID": provider, "id": id });
    }
    let made = api.post("/api/session", &body).await;
    let id = match made {
        Ok(made) => made["id"].as_str().map(str::to_owned).ok_or_else(gone)?,
        Err(refused) => return Err(failed(refused)),
    };
    show(cx, shared, &id).await;
    Ok(id)
}

/// Follows a conversation, and has the screen show it unless somebody is busy with it.
async fn show(cx: &Cx, shared: &Shared, session: &str) {
    let (follow, screen, came) = {
        let state = shared.state();
        (state.show.clone(), state.out.clone(), state.came)
    };
    if let Some(follow) = follow {
        // What is said next goes there, also before the follower has looked.
        shared.state().next = Some(session.to_owned());
        let _ = follow.send(session.to_owned());
    }
    let desk = cx.desk();
    let at_desk = desk.window && desk.typed > came && now().saturating_sub(desk.typed) < AT_DESK;
    if let (false, Some(screen)) = (at_desk, screen) {
        let _ = screen.send(Down::Show { session: session.to_owned() }).await;
    }
}

/// Stops what a conversation does. OpenCode leaves the dialog of a stopped turn standing on the
/// screen, where it answers nothing, so what waits there is turned down first, which closes it.
async fn stop(api: &Api, session: &str) -> Result<Value, Refused> {
    let (permissions, forms) =
        tokio::join!(api.list("/api/permission/request"), api.list("/api/form"));
    for (waiting, permission) in [(permissions, true), (forms, false)] {
        for request in waiting.unwrap_or_default() {
            let (Some(id), Some(of)) = (request["id"].as_str(), request["sessionID"].as_str())
            else {
                continue;
            };
            // A helper of this conversation stops with it.
            if of != session {
                let helper = api.get(&format!("/api/session/{of}")).await;
                if !helper.is_ok_and(|helper| helper["parentID"] == session) {
                    continue;
                }
            }
            // If the desk was first, there is nothing left to turn down.
            let path = format!("/api/session/{of}");
            let _ = match permission {
                true => {
                    let path = format!("{path}/permission/{id}/reply");
                    api.post(&path, &json!({ "decision": "reject" })).await
                }
                false => api.delete(&format!("{path}/form/{id}")).await,
            };
        }
    }
    api.post(&format!("/api/session/{session}/interrupt"), &json!({})).await
}

/// Sends a prompt. While the agent works it waits in the queue, or stops what it does now.
async fn send(cx: &Cx, shared: &Shared, mut body: Value, when: When) -> Got {
    let api = match api(shared) {
        Ok(api) => api,
        Err(gone) => return gone,
    };
    let session = match session(cx, shared, &api).await {
        Ok(session) => session,
        Err(why) => return why,
    };
    // Whether it works right now is for OpenCode to say: what we heard may be a moment behind. A
    // queued prompt runs at once when it is idle, and there is nothing to interrupt then.
    if when == When::Now {
        shared.replaces(&session);
        if let Err(refused) = stop(&api, &session).await {
            // Nothing is stopped, so the next stop holds what waits as any other does.
            shared.state().replacing.remove(&session);
            return no(Why::Other, &refused.words);
        }
    }
    body["delivery"] = if when == When::Queue { "queue" } else { "steer" }.into();
    let path = format!("/api/session/{session}/prompt");
    if when != When::Queue {
        return got(api.post(&path, &body).await);
    }
    // One that may wait is remembered before OpenCode has it, as it may take it up before it
    // answers: a stop can then hold it, and its row says what was written.
    let id = message_id();
    body["id"] = id.clone().into();
    let text = body["text"].as_str().unwrap_or_default().to_owned();
    let files = items::files(&body);
    cx.queue(
        &id,
        Queued { conversation: session, text, files, send: body.clone(), ..Queued::default() },
    );
    let made = api.post(&path, &body).await;
    if made.as_ref().is_err_and(|refused| !refused.unsure) {
        cx.forget(&id);
    }
    got(made)
}

/// An id in the shape of OpenCode's own, which sort by when they were made.
fn message_id() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let count = LAST.fetch_add(1, Ordering::Relaxed);
    let time = now().wrapping_mul(0x1000).wrapping_add(count % 0x1000);
    format!(
        "msg_{:012x}kr{:08x}{:04x}",
        time & 0xffff_ffff_ffff,
        std::process::id(),
        count & 0xffff
    )
}

/// A button of the palette.
pub async fn run(cx: &Cx, shared: &Shared, command: &str, value: Option<&str>) -> Got {
    // A message that a stop held back. The hub deletes one itself.
    if command == "held/send" {
        return held::send(cx, shared, value.unwrap_or_default()).await;
    }
    // Also while the server can't be reached: leaving doesn't need it.
    if command == "opencode/quit" {
        return quit(shared).await;
    }
    // The Stop of a start, which comes too late once OpenCode is up.
    if command == "opencode/cancel" {
        let starting = shared.state().starting;
        return match starting {
            true => quit(shared).await,
            false => no(Why::NotNow, "OpenCode has started already."),
        };
    }
    let api = match api(shared) {
        Ok(api) => api,
        Err(gone) => return gone,
    };
    let Some(command) = command.strip_prefix("opencode/") else {
        return no(Why::Unsupported, "OpenCode has no button like that.");
    };
    let value = value.filter(|value| !value.is_empty());
    let (session, busy) = {
        let state = shared.state();
        let session = state.next.clone().or_else(|| state.session.clone());
        let busy = session.as_ref().is_some_and(|session| state.busy.contains(session));
        (session, busy)
    };
    let pick = || no(Why::Other, "Pick one.");
    let working = || no(Why::NotNow, "OpenCode is working. Stop it first.");
    match command {
        "new" => new(cx, shared, &api).await.map_or_else(|why| why, |_| Got::Done),
        "resume" => match value {
            Some(other) => {
                show(cx, shared, other).await;
                Got::Done
            }
            None => pick(),
        },
        "compact" if busy => working(),
        _ => {
            if let Some(skill) = command.strip_prefix("skill/") {
                let text = value.unwrap_or("Use this skill.");
                let body = json!({ "text": text, "skills": [{ "id": skill }] });
                return send(cx, shared, body, When::Queue).await;
            }
            let Some(session) = session else {
                return match command {
                    "stop" => Got::Done,
                    name => match name.strip_prefix("command/") {
                        Some(name) => {
                            let made = new(cx, shared, &api).await;
                            match made {
                                Ok(session) => custom(&api, &session, name, value).await,
                                Err(why) => why,
                            }
                        }
                        None => no(Why::NotNow, "Say something first."),
                    },
                };
            };
            let path = format!("/api/session/{session}");
            match command {
                "stop" => got(stop(&api, &session).await),
                "compact" => got(api.post(&format!("{path}/compact"), &json!({})).await),
                "model" => {
                    let Some((provider, id)) = value.and_then(|value| value.split_once('/')) else {
                        return pick();
                    };
                    let body = json!({ "model": { "providerID": provider, "id": id } });
                    got(api.post(&format!("{path}/model"), &body).await)
                }
                "agent" => match value {
                    Some(agent) => {
                        got(api.post(&format!("{path}/agent"), &json!({ "agent": agent })).await)
                    }
                    None => pick(),
                },
                _ => match command.strip_prefix("command/") {
                    Some(name) => custom(&api, &session, name, value).await,
                    None => no(Why::Unsupported, "OpenCode has no button like that."),
                },
            }
        }
    }
}

/// One of OpenCode's own slash commands, or one that the person wrote.
async fn custom(api: &Api, session: &str, name: &str, value: Option<&str>) -> Got {
    let body = json!({ "name": name, "text": value.unwrap_or_default() });
    got(api.post(&format!("/api/session/{session}/command"), &body).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_command_from_a_path() {
        assert_eq!(slash("/compact"), Some(("compact", "")));
        assert_eq!(slash("/review the last one "), Some(("review", "the last one")));
        assert_eq!(slash("/tmp/a is broken"), None);
        assert_eq!(slash("a /new"), None);
    }
}
