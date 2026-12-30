// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone or `kr` can ask for. Each call ends here in one match.

use super::session::{Act, Done, Mail};
use super::{Hub, Who, settings, start};
use crate::agents::{self, no};
use crate::{paths, system};
use kr_wire::{Call, Got, MachineSettings, SessionState, Why};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// How many folders a phone gets to choose from. A phone lists a folder's own to browse it, and a
/// home folder has dozens: with too few, the last by name would be missing.
const FOLDERS: usize = 200;

pub(super) async fn call(
    hub: &Arc<Hub>,
    who: &Who,
    call: Call,
    key: Option<&str>,
    by: Option<Instant>,
) -> Got {
    match call {
        Call::Say { session, front, text, files, when } => {
            hub.act(&session, front, by, Act::Say { text, files, when }).await
        }
        Call::Run { session, front, command, value } => {
            hub.act(&session, front, by, Act::Run { command, value }).await
        }
        Call::Press { session, front, keys } => {
            hub.act(&session, front, by, Act::Press { keys }).await
        }
        // The question has a number of its own, so it doesn't matter who was in front.
        Call::Password { session, prompt, text } => {
            hub.act(&session, 0, by, Act::Password { prompt, text }).await
        }
        Call::MoveCursor { session, front, to } => {
            hub.act(&session, front, by, Act::MoveCursor { to }).await
        }
        Call::Scroll { session, front, rows } => {
            hub.act(&session, front, by, Act::Scroll { rows }).await
        }
        Call::Output { session, item } => {
            hub.mail(&session, |done| Mail::Output { item, done }).await
        }
        Call::Close { session } => hub.mail(&session, |done| Mail::Close { done }).await,
        Call::Older { session, before, limit } => match hub.state().sessions.get(&session) {
            Some(live) => {
                let (items, older) = live.talk.before(before, limit.min(500) as usize);
                Got::Items { items, older }
            }
            None => gone(),
        },
        Call::Seen { session } => {
            hub.update(&session, |live| {
                live.restored = false;
                if matches!(live.state, SessionState::Finished { .. }) {
                    live.state = SessionState::Idle;
                }
            });
            Got::Done
        }
        Call::Answer { ask, answer } => hub.answer(who, &ask, answer).await,
        Call::Start { app, folder, window } => start::start(hub, app, folder, window, key).await,
        Call::Folders { like } => {
            // Listing a folder can bring up a question on a Mac, and nothing may wait for that here.
            let recent = hub.recent();
            let folders = system::aside(move || folders(recent, &like)).await.unwrap_or_default();
            Got::Folders { folders }
        }
        Call::Rename { name } => rename(hub, &name),
        Call::SetSettings { settings } => set(hub, settings),
        Call::AppSeen { app } => {
            agents::apps::seen(hub, &app);
            Got::Done
        }
        Call::Ping => Got::Done,
        Call::Appearance { dark } => {
            hub.set_dark(dark);
            Got::Done
        }
        // `link` follows conversations for its own phone and never passes these on.
        Call::Follow { .. } | Call::Unfollow { .. } => Got::Done,
        call @ (Call::Phones
        | Call::RemovePhone { .. }
        | Call::Leave { .. }
        | Call::Forget { .. }
        | Call::SetPush { .. }) => match hub.link() {
            Some(link) => link.call(who, call).await,
            None => no(Why::NotNow, "Phones can't be changed right now."),
        },
        Call::Unknown => no(Why::Unsupported, "Type kr update on your computer first."),
    }
}

/// Recent folders, or the ones that begin with what was typed.
fn folders(recent: Vec<String>, like: &str) -> Vec<String> {
    if !like.starts_with('~') && !std::path::Path::new(like).has_root() {
        let like = like.to_lowercase();
        let mut known = HashSet::new();
        return recent
            .into_iter()
            // On Windows one folder can be written in two ways.
            .filter(|folder| !cfg!(windows) || known.insert(folder.to_lowercase()))
            .filter(|folder| folder.to_lowercase().contains(&like))
            .take(FOLDERS)
            .collect();
    }
    let typed = start::expand(like).to_string_lossy().into_owned();
    let (parent, part) = match typed.rfind(std::path::is_separator) {
        _ if like == "~" => (typed.clone(), String::new()),
        Some(at) => (typed[..=at].to_owned(), typed[at + 1..].to_owned()),
        None => return Vec::new(),
    };
    let Ok(entries) = std::fs::read_dir(&parent) else { return Vec::new() };
    let mut found: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            name.starts_with(&part.to_lowercase())
                && (part.starts_with('.') || !name.starts_with('.'))
        })
        .map(|entry| entry.path().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found.truncate(FOLDERS);
    found
}

fn rename(hub: &Hub, name: &str) -> Got {
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    let name = name.trim().to_owned();
    if name.is_empty() {
        return no(Why::Unsupported, "A computer needs a name.");
    }
    if let Err(error) = settings::change(|settings| settings.name = Some(name.clone())) {
        tracing::warn!("couldn't write {}: {error}", paths::settings().display());
        return no(Why::Other, "The name couldn't be saved.");
    }
    hub.update_machine(|machine| machine.name = name);
    Got::Done
}

fn set(hub: &Hub, to: MachineSettings) -> Got {
    let written = settings::change(|settings| settings.awake_on_battery = to.awake_on_battery);
    if let Err(error) = written {
        tracing::warn!("couldn't write {}: {error}", paths::settings().display());
        return no(Why::Other, "The setting couldn't be saved.");
    }
    hub.update_machine(|machine| machine.settings = to);
    Got::Done
}

impl Hub {
    async fn act(&self, session: &str, front: u64, by: Option<Instant>, act: Act) -> Got {
        self.mail(session, |done| Mail::ToFront { front, by, act, done }).await
    }

    async fn mail(&self, session: &str, letter: impl FnOnce(Done) -> Mail) -> Got {
        let Some(mail) = self.mail_of(session) else { return gone() };
        let (done, got) = oneshot::channel();
        if mail.send(letter(done)).await.is_err() {
            return gone();
        }
        got.await.unwrap_or_else(|_| gone())
    }
}

fn gone() -> Got {
    no(Why::Gone, "This session has ended.")
}

#[cfg(all(test, windows))]
mod tests {
    use super::folders;

    #[test]
    fn a_folder_is_listed_once_however_it_is_written() {
        let recent = [r"C:\WINDOWS\system32", r"C:\code", r"C:\Windows\System32"];
        let listed = folders(recent.map(str::to_owned).to_vec(), "");
        assert_eq!(listed, [r"C:\WINDOWS\system32", r"C:\code"]);
    }
}
