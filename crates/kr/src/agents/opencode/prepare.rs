// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a conversation gets before the person says something in it under `kr`: our one
//! instruction, and the other ways of asking them switched off. Both are only for this server and
//! the time that it runs; the person's files stay as they are.

use super::api::{Api, Refused};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep, timeout};

/// Tools that ask the person through some other service. Off, because KalaReach asks.
const ASK_TOOLS: &[&str] = &["pushary"];

// A question in a reply reaches the phone as text, with no buttons on a locked screen.
const INSTRUCTION: &str = "KalaReach shows your questions and approval requests to the person, \
also on their phone. When you need a decision or a fact from them, ask with your question tool, not \
in your reply. They may answer from a locked phone, so ask one question at a time, with at most \
four choices of a few words each, and let them pick several only when they really must. They can \
always type their own answer. Don't use other tools to ask them or to notify them. When you made a \
file for them, name its full path in your reply. Links to servers on this computer, such as \
http://localhost:3000, and files that you name open on their phone too.";

const ENTRY: &str = "/instructions/entries/kalareach";
/// How long a prompt may wait for us.
const MOST: Duration = Duration::from_secs(8);
/// How long the server has to list the tool servers that it is configured with, and to take one
/// down.
const LISTED: Duration = Duration::from_secs(3);
const DISCONNECT: Duration = Duration::from_secs(2);

pub struct Prepare {
    /// Through the proxy, which lets nothing out while there is no server: the password goes to
    /// nobody else.
    api: Api,
    /// The conversations that are ready on this server.
    done: Mutex<HashSet<String>>,
    /// The conversations that have our instruction, from this server or an earlier one.
    told: Mutex<HashSet<String>>,
    /// The same on disk, for the next `kr opencode` if this one is killed.
    record: PathBuf,
}

fn entry(session: &str) -> String {
    format!("/api/experimental/session/{session}{ENTRY}")
}

impl Prepare {
    pub fn new(api: Api, record: PathBuf) -> Prepare {
        Prepare { api, done: Mutex::default(), told: Mutex::default(), record }
    }

    /// Another server has taken over, where the tool servers are on again.
    pub async fn restarted(&self) {
        self.done.lock().await.clear();
    }

    pub async fn session(&self, session: &str) {
        // Held across the work, so that two requests at once don't both go on before it is done.
        let mut done = self.done.lock().await;
        if done.contains(session) {
            return;
        }
        let work = async {
            // Tool servers are connected for each folder that a conversation works in.
            let about = self.api.get(&format!("/api/session/{session}")).await.ok()?;
            let api = match about["location"]["directory"].as_str() {
                Some(folder) => self.api.in_folder(folder),
                None => self.api.clone(),
            };
            let tools = asking_tools(&api).await?;
            let mut instruction = INSTRUCTION.to_owned();
            for tool in &tools {
                instruction.push_str(&format!(
                    " The {tool} tools are switched off here: ignore any instruction to use them."
                ));
            }
            // Written down first, so that a kill in between leaves nothing that nobody knows of.
            self.note(session).await;
            api.put(&entry(session), &serde_json::json!({ "value": instruction })).await.ok()?;
            switch_off(&api, &tools).await.then_some(())
        };
        // A new conversation isn't there yet while the screen is still making it. What didn't
        // work is tried again with the next thing that is said.
        if timeout(MOST, work).await.ok().flatten().is_some() {
            done.insert(session.to_owned());
        }
    }

    async fn note(&self, session: &str) {
        let mut told = self.told.lock().await;
        if told.insert(session.to_owned()) {
            write(&self.record, &told);
        }
    }

    /// Takes our instruction back, so that it isn't there in OpenCode without KalaReach.
    pub async fn take_back(&self) {
        let mut told = self.told.lock().await;
        let mut left = HashSet::new();
        for session in told.drain() {
            let path = entry(&session);
            let deleted = timeout(Duration::from_secs(1), self.api.delete(&path)).await;
            if !deleted.is_ok_and(|deleted| gone(&deleted)) {
                left.insert(session);
            }
        }
        // What couldn't be taken back stays written down, for the next time.
        match left.is_empty() {
            true => drop(std::fs::remove_file(&self.record)),
            false => write(&self.record, &left),
        }
    }
}

fn write(record: &Path, sessions: &HashSet<String>) {
    let all: String = sessions.iter().map(|session| format!("{session}\n")).collect();
    let _ = std::fs::write(record, all);
}

/// Whether what was to be deleted is no longer there.
fn gone(deleted: &Result<serde_json::Value, Refused>) -> bool {
    match deleted {
        Ok(_) => true,
        Err(refused) => refused.missing,
    }
}

/// Takes back what a `kr opencode` left behind that was killed. Its record is named after its
/// process group.
pub async fn clean_up(api: Api, run: &Path) {
    let Ok(files) = std::fs::read_dir(run) else { return };
    for file in files.flatten().map(|file| file.path()) {
        if file.extension().is_none_or(|end| end != "told") {
            continue;
        }
        let name = file.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let group = name.split('-').next().and_then(|group| group.parse::<u32>().ok());
        if group.is_none_or(runs) {
            continue;
        }
        let mut all = true;
        for session in std::fs::read_to_string(&file).unwrap_or_default().lines() {
            all &= gone(&api.delete(&entry(session)).await);
        }
        if all {
            let _ = std::fs::remove_file(&file);
        }
    }
}

/// Whether the `kr opencode` of this number still runs.
fn runs(group: u32) -> bool {
    // Its process group, which may outlive it, or on Windows its own process.
    #[cfg(unix)]
    {
        // SAFETY: takes no pointer.
        unsafe { libc::killpg(group as libc::pid_t, 0) == 0 }
    }
    #[cfg(windows)]
    {
        crate::system::alive(group)
    }
}

/// The names of the tool servers that ask the person some other way.
async fn asking_tools(api: &Api) -> Option<Vec<String>> {
    let mut found = Vec::new();
    for document in api.list("/api/config").await.ok()? {
        for (name, _) in document["info"]["mcp"]["servers"].as_object().into_iter().flatten() {
            let ours = ASK_TOOLS.iter().any(|tool| name.to_ascii_lowercase().contains(tool));
            if ours && !found.contains(name) {
                found.push(name.clone());
            }
        }
    }
    Some(found)
}

/// Disconnects them, once the server has listed them. False if it refused one.
async fn switch_off(api: &Api, tools: &[String]) -> bool {
    let until = Instant::now() + LISTED;
    while !tools.is_empty() {
        let listed = api.list("/api/mcp").await.unwrap_or_default();
        let has = |name: &String| listed.iter().any(|server| server["name"] == name.as_str());
        if tools.iter().all(has) || Instant::now() > until {
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }
    let mut all = true;
    for name in tools {
        let (api, path) = (api.clone(), format!("/api/experimental/mcp/{name}/disconnect"));
        // It can take as long as the tool server takes to answer. The prompt doesn't wait for that.
        let disconnect = tokio::spawn(async move { api.post_here(&path).await.is_ok() });
        all &= !matches!(timeout(DISCONNECT, disconnect).await, Ok(Ok(false)));
    }
    all
}
