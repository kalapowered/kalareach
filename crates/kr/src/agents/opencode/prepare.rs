// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a conversation gets before the person says something in it under `kr`: our one
//! instruction, and the other ways of asking them switched off. Both are only for this server and
//! the time that it runs; the person's files stay as they are.

use super::api::Api;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep, timeout};

/// Tools that ask the person through some other service. Off, because KalaReach asks.
const ASK_TOOLS: &[&str] = &["pushary"];

// A question in a reply reaches the phone as text, with no buttons on a locked screen.
const INSTRUCTION: &str = "KalaReach shows your questions and approval requests to the person, \
also on their phone. When you need a decision or a fact from them, ask with your question tool, not \
in your reply: offer choices when you can, and let them pick several when more than one applies. \
They can always type their own answer. Don't use other tools to ask them or to notify them.";

const ENTRY: &str = "/instructions/entries/kalareach";
/// How long a prompt may wait for us.
const MOST: Duration = Duration::from_secs(8);
/// How long the server has to list the tool servers that it is configured with, and to take one
/// down.
const LISTED: Duration = Duration::from_secs(3);
const DISCONNECT: Duration = Duration::from_secs(2);

pub struct Prepare {
    api: Mutex<Api>,
    done: Mutex<HashSet<String>>,
}

impl Prepare {
    pub fn new(api: Api) -> Prepare {
        Prepare { api: Mutex::new(api), done: Mutex::default() }
    }

    /// Another server has taken over, which knows nothing of what we did to the last one.
    pub async fn server(&self, api: Api) {
        *self.api.lock().await = api;
        self.done.lock().await.clear();
    }

    pub async fn session(&self, session: &str) {
        // Held across the work, so that two requests at once don't both go on before it is done.
        let mut done = self.done.lock().await;
        if done.contains(session) {
            return;
        }
        let api = self.api.lock().await.clone();
        let work = async {
            let tools = asking_tools(&api).await;
            let mut instruction = INSTRUCTION.to_owned();
            for tool in &tools {
                instruction.push_str(&format!(
                    " The {tool} tools are switched off here: ignore any instruction to use them."
                ));
            }
            let path = format!("/api/experimental/session/{session}{ENTRY}");
            let told = api.put(&path, &serde_json::json!({ "value": instruction })).await.is_ok();
            switch_off(&api, &tools).await;
            told
        };
        // A new conversation isn't there yet while the screen is still making it.
        if timeout(MOST, work).await.unwrap_or(false) {
            done.insert(session.to_owned());
        }
    }

    /// Takes our instruction back, so that it isn't there in OpenCode without KalaReach.
    pub async fn take_back(&self) {
        let api = self.api.lock().await.clone();
        for session in self.done.lock().await.drain() {
            let path = format!("/api/experimental/session/{session}{ENTRY}");
            let _ = timeout(Duration::from_secs(1), api.delete(&path)).await;
        }
    }
}

/// The names of the tool servers that ask the person some other way.
async fn asking_tools(api: &Api) -> Vec<String> {
    let mut found = Vec::new();
    for document in api.list("/api/config").await.unwrap_or_default() {
        for (name, _) in document["info"]["mcp"]["servers"].as_object().into_iter().flatten() {
            let ours = ASK_TOOLS.iter().any(|tool| name.to_ascii_lowercase().contains(tool));
            if ours && !found.contains(name) {
                found.push(name.clone());
            }
        }
    }
    found
}

/// Disconnects them, once the server has listed them.
async fn switch_off(api: &Api, tools: &[String]) {
    let until = Instant::now() + LISTED;
    while !tools.is_empty() {
        let listed = api.list("/api/mcp").await.unwrap_or_default();
        let has = |name: &String| listed.iter().any(|server| server["name"] == name.as_str());
        if tools.iter().all(has) || Instant::now() > until {
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }
    for name in tools {
        let (api, path) = (api.clone(), format!("/api/experimental/mcp/{name}/disconnect"));
        // It can take as long as the tool server takes to answer. The prompt doesn't wait for that.
        let disconnect = tokio::spawn(async move { api.post_here(&path).await.map(drop) });
        let _ = timeout(DISCONNECT, disconnect).await;
    }
}
