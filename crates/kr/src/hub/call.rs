// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone or `kr` can ask for. Each call ends here in one match.

use super::session::{Act, Done, Mail, is_stop};
use super::{Hub, Live, Times, Who, settings, start};
use crate::plugins::apps;
use crate::really::away;
use crate::term::key_bytes;
use crate::{paths, plugins, system};
use kr_wire::{Call, Failure, Got, MachineSettings, SessionKind, Why};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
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
    times: Times,
) -> Got {
    match call {
        Call::Say { session, front, text, files, when } => {
            hub.act(who, &session, front, times, Act::Say { text, files, when }).await
        }
        Call::Run { session, front, command, value } => {
            hub.act(who, &session, front, times, Act::Run { command, value }).await
        }
        Call::Press { session, front, keys } => {
            hub.act(who, &session, front, times, Act::Press { keys }).await
        }
        // The question has a number of its own, so it doesn't matter who was in front.
        Call::Password { session, prompt, text } => {
            hub.act(who, &session, 0, times, Act::Password { prompt, text }).await
        }
        Call::MoveCursor { session, front, to } => {
            hub.act(who, &session, front, times, Act::MoveCursor { to }).await
        }
        Call::Scroll { session, front, rows } => {
            hub.act(who, &session, front, times, Act::Scroll { rows }).await
        }
        Call::Output { session, item } => {
            hub.mail(&session, |done| Mail::Output { item, done }).await
        }
        Call::Close { session } => hub.mail(&session, |done| Mail::Close { done }).await,
        Call::Older { session, before, limit } => {
            let before = |live: &Live| live.talk.before(before, limit.min(500) as usize);
            let found = hub.state().sessions.get(&session).map(before);
            match found {
                Some((items, older)) => Got::Items { items, older },
                None => hub.not_there(&session),
            }
        }
        Call::Seen { session } => {
            hub.update(&session, |live| {
                live.restored = false;
                live.seen();
            });
            Got::Done
        }
        Call::Answer { ask, answer } => hub.answer(who, &ask, answer).await,
        Call::Start { app, folder, window } => start::start(hub, app, folder, window, key).await,
        Call::Folders { like } => {
            // A look at a folder can bring up a question on a Mac, or wait for a server that is
            // off, and nothing may wait for that here.
            let folders = if is_path(&like) {
                system::aside(move || folders_in(&like)).await.unwrap_or_default()
            } else {
                let recent = recent(hub.recent(), &like);
                let known = recent.clone();
                system::aside(move || without_gone(known)).await.unwrap_or(recent)
            };
            Got::Folders { folders }
        }
        Call::Rename { name } => rename(hub, &name),
        Call::SetSettings { settings } => set(hub, settings),
        Call::AppSeen { app } => {
            apps::seen(hub, &app);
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

/// Whether what was typed is the beginning of a path and not a piece of a name.
fn is_path(like: &str) -> bool {
    like.starts_with('~') || Path::new(like).has_root()
}

/// The recent folders that have this in their names, and the home folder, which is always there.
fn recent(mut recent: Vec<String>, like: &str) -> Vec<String> {
    recent.push(paths::home().to_string_lossy().into_owned());
    let like = like.to_lowercase();
    let mut known = HashSet::new();
    recent
        .into_iter()
        // On Windows one folder can be written in two ways.
        .filter(|folder| {
            known.insert(if cfg!(windows) { folder.to_lowercase() } else { folder.clone() })
        })
        .filter(|folder| folder.to_lowercase().contains(&like))
        .take(FOLDERS)
        .collect()
}

/// Without those that have been deleted since. One on another computer isn't asked for.
fn without_gone(mut folders: Vec<String>) -> Vec<String> {
    let gone = |folder: &Path| {
        !away(folder) && folder.metadata().is_err_and(|error| error.kind() == ErrorKind::NotFound)
    };
    folders.retain(|folder| !gone(Path::new(folder)));
    folders
}

/// The folders whose path begins with what was typed.
fn folders_in(like: &str) -> Vec<String> {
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
                && (!part.is_empty() || !out_of_sight(entry))
        })
        .map(|entry| entry.path().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found.truncate(FOLDERS);
    found
}

/// Whether the computer's own file window hides the folder: AppData and its old names, which nobody
/// can open, on Windows, and ~/Library on a Mac. Elsewhere only a dot in front hides one.
fn out_of_sight(_entry: &std::fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 2;
        _entry.metadata().is_ok_and(|about| about.file_attributes() & HIDDEN != 0)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        _entry.metadata().is_ok_and(|about| about.st_flags() & libc::UF_HIDDEN != 0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    false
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
    /// Whether this stops what runs. Then it waits for nothing that was asked for before it.
    pub fn stops(&self, call: &Call) -> bool {
        match call {
            Call::Press { keys, .. } => keys == &["ctrl+c"],
            Call::Run { session, front, command, .. } => {
                is_stop(command) || self.plugins.stopped_by(session, *front, command).is_some()
            }
            _ => false,
        }
    }

    async fn act(&self, who: &Who, session: &str, front: u64, times: Times, act: Act) -> Got {
        if let Some(got) = self.stop(who, session, front, times, &act).await {
            return got;
        }
        let by = who.id().to_owned();
        self.mail(session, |done| Mail::ToFront { by, front, times, act, done }).await
    }

    /// Stop goes in right here: the session's task may be typing something that a program doesn't
    /// read, which takes seconds, and the holder gives that up for a Stop. None where the task has
    /// to look at what is in front first.
    async fn stop(
        &self,
        who: &Who,
        session: &str,
        front: u64,
        times: Times,
        act: &Act,
    ) -> Option<Got> {
        let in_time = times.by.is_none_or(|by| by > Instant::now());
        // Its plugin knows how its program is stopped.
        let plugin = match act {
            Act::Run { command, .. } => self.plugins.stopped_by(session, front, command),
            _ => None,
        };
        let (hold, program) = self.live(session, |live| {
            // The apps have a Stop of their own for these, which the list leaves out.
            let works = live.info.kind == SessionKind::Shell && live.program.is_some();
            let offered = |id: &str| live.info.commands.iter().any(|command| command.id == id);
            let stops = match act {
                Act::Run { command, .. } => {
                    act.stops() && (offered(command) || works && command == "shell/stop")
                }
                _ => act.stops(),
            };
            // An agent reads, so nothing is held up there.
            let agent = live.info.kind == SessionKind::Agent;
            let stops = plugin.is_some() || stops && !agent;
            let there = stops && in_time && live.info.front == front;
            Some((live.hold.clone().filter(|_| there)?, live.program))
        })??;
        // Another program may have come to the front since the task looked.
        let info = hold.info().await.ok()?;
        let now = program.and_then(|_| system::program(info.front));
        let is_it = match program {
            None => info.front == 0 || info.front == info.shell,
            Some(pid) => info.front == pid || now.as_ref().is_some_and(|now| now.pid == pid),
        };
        // Also without its module an agent reads, and its task knows which keys may go in then.
        let agent = now.as_ref().and_then(apps::known).is_some_and(|known| known.program.agent);
        if !is_it || plugin.is_none() && agent {
            return None;
        }
        self.update(session, |live| live.restored = false);
        if let Some(plugin) = plugin {
            self.typed_on_a_phone(session, None);
            let (done, got) = oneshot::channel();
            plugin.stops(times.read, done).await;
            return Some(got.await.unwrap_or_else(|_| gone()));
        }
        // A person who presses Ctrl-C means that key. The button means whatever stops the program.
        let key = match act {
            Act::Run { command, .. } if command == "screen/stop" => {
                // The file that the button came from.
                let own = now.and_then(|now| plugins::for_command(&now.name));
                plugins::stop_key(own.as_ref().map(|own| &own.manifest))?.to_owned()
            }
            _ => "ctrl+c".to_owned(),
        };
        let bytes = key_bytes(&key, false)?;
        // Said first, so that nothing that was asked before is typed behind it.
        self.typed_on_a_phone(session, Some(times.read));
        self.pressed(session, who.id());
        if bytes != [0x03] {
            // The holder gives up what it types for Ctrl-C by itself.
            hold.stop().await.ok()?;
        }
        Some(hold.type_in(&bytes).await.map_or_else(|_| gone(), |()| Got::Done))
    }

    async fn mail(&self, session: &str, letter: impl FnOnce(Done) -> Mail) -> Got {
        let Some(mail) = self.mail_of(session) else { return self.not_there(session) };
        let (done, got) = oneshot::channel();
        if mail.send(letter(done)).await.is_err() {
            return gone();
        }
        got.await.unwrap_or_else(|_| gone())
    }

    /// Why nothing can be done in this session.
    fn not_there(&self, session: &str) -> Got {
        match self.is_silent(session) {
            true => no(Why::NotNow, "This session doesn't answer yet. Try again in a moment."),
            false => gone(),
        }
    }
}

fn gone() -> Got {
    no(Why::Gone, "This session has ended.")
}

pub fn no(why: Why, text: &str) -> Got {
    Got::No { failure: Failure { why, text: text.to_owned() } }
}

pub fn not_now() -> Got {
    no(Why::NotNow, "That doesn't work in this program.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_was_deleted_is_not_offered_and_the_home_folder_always_is() {
        let folder = std::env::temp_dir().join(format!("kr-recent-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.to_string_lossy().into_owned();
        let home = paths::home().to_string_lossy().into_owned();
        let listed = |used: &[&String], like: &str| {
            without_gone(recent(used.iter().map(|used| (*used).clone()).collect(), like))
        };
        assert_eq!(listed(&[&folder], ""), [&*folder, &*home]);
        assert_eq!(listed(&[&home, &folder], ""), [&*home, &*folder]);
        assert_eq!(listed(&[&folder], "KR-Recent"), [&*folder]);
        std::fs::remove_dir(&folder).unwrap();
        assert_eq!(listed(&[&folder], ""), [&*home]);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_is_listed_once_however_it_is_written() {
        let used = [r"C:\WINDOWS\system32", r"C:\code", r"C:\Windows\System32"];
        let listed = recent(used.map(str::to_owned).to_vec(), r":\");
        assert_eq!(listed[..2], [r"C:\WINDOWS\system32", r"C:\code"]);
        assert!(!listed.contains(&used[2].to_owned()));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_hidden_folder_is_listed_once_its_name_is_begun() {
        let home = std::env::temp_dir().join(format!("kr-hidden-{}", std::process::id()));
        for name in ["Library", "code"] {
            std::fs::create_dir_all(home.join(name)).unwrap();
        }
        let (hide, how) = if cfg!(windows) { ("attrib", "+h") } else { ("chflags", "hidden") };
        let hidden = std::process::Command::new(hide).arg(how).arg(home.join("Library")).status();
        assert!(hidden.unwrap().success());
        let listed = |typed: &str| {
            folders_in(&home.join(typed).to_string_lossy())
                .iter()
                .map(|found| found.rsplit(std::path::is_separator).next().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        // Joined with nothing, the folder ends in a separator, as the app types it.
        assert_eq!(listed(""), ["code"]);
        assert_eq!(listed("li"), ["Library"]);
        std::fs::remove_dir_all(home).unwrap();
    }
}
