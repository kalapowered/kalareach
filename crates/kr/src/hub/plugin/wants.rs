// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks of its session. Whatever only changes what the hub knows is done, and
//! answered, before this returns, so that a plugin's requests take effect in the order in which it
//! sent them. Files, streams, programs and HTTP are the engine's.

use super::front::in_another_terminal;
use super::typing::Job;
use super::{Follower, process, talk};
use crate::hub::made;
use crate::hub::session::now;
use crate::hub::web_apps::links;
use crate::hub::{Mail, Word};
use crate::shells::{self, Shell};
use crate::system;
use kr_engine::Asked;
use kr_plugin_api::{self as api, Error, FileInfo, Made, Reopens, Reply, Want};
use kr_wire::What;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// The most that a plugin may save.
const SAVED: usize = 1024 * 1024;
/// Older words of a program's are no news: they come out of a log that was read late.
const NEWS: u64 = 600_000;
/// How long the files of one turn may be looked for.
const LOOKS: Duration = Duration::from_secs(5);

pub fn yes(asked: Asked, yes: bool) {
    asked.reply(if yes { Reply::Yes } else { Reply::No }, Vec::new());
}

pub fn want(follower: &Arc<Follower>, asked: Asked, want: Want, tail: Vec<u8>) {
    // A module calls from a thread of its own.
    let _runtime = follower.runtime.enter();
    let cx = &follower.cx;
    match want {
        Want::Put { item, what, at, only_new } => {
            let new = !cx.has(&item);
            if new || !only_new {
                follower.put(item, talk::what(what), at);
            }
            yes(asked, new);
        }
        Want::Written { start } => {
            let items = cx.hub.live(&cx.session, |live| live.talk.texts(&start));
            asked.reply(Reply::Written { items: items.unwrap_or_default() }, Vec::new());
        }
        Want::Show(show) => {
            follower.wants_shown(show);
            asked.done();
        }
        Want::Notify { item, text, at } => {
            follower.notifies(item, text, at);
            asked.done();
        }
        Want::Did { person, how } => {
            follower.did(person, how);
            asked.done();
        }
        Want::Has { person } => yes(asked, follower.has(person)),

        Want::Wait { .. }
        | Want::Sending { .. }
        | Want::Took { .. }
        | Want::Hold { .. }
        | Want::Forget { .. } => follower.message(asked, want),

        Want::Ask(ask) => {
            follower.ask(ask, asked.id());
            asked.done();
        }
        Want::Unask { ask, of, how } => {
            if follower.asked_as(&ask, of) {
                follower.unask(&ask, how);
            }
            asked.done();
        }
        Want::Answered { ask, of, how } => {
            follower.answered_as(&(ask, of), how);
            asked.done();
        }
        Want::Card { card } => {
            follower.wants_card(card);
            asked.done();
        }

        Want::Keyboard { wait } => follower.keyboard(wait, asked),
        Want::LetGo => {
            follower.state().typing = None;
            asked.done();
        }
        Want::Type(_) if !follower.module().manifest.allow.types => {
            asked.failed(Error::NotAllowed, "its manifest says nothing of typing");
        }
        Want::Type(what) => {
            let number = follower.state().wants(asked.id());
            // Dropped once nobody types any more, which answers it.
            let _ = follower.jobs.send(Job { what, bytes: tail, asked, number });
        }

        Want::Print { hook, on } => follower.print(&hook, &on, &tail, asked),
        Want::PassOn { hook } => follower.pass_on(&hook, asked),

        Want::Reopens { with } => {
            if follower.state().was_front {
                follower.reopens(with);
            }
            asked.done();
        }
        Want::AtPrompt { with } => follower.at_prompt(with, asked),
        Want::Save { .. } if tail.len() > SAVED => {
            asked.failed(Error::TooLarge, "at most 1 MiB is kept");
        }
        Want::Save { format } => {
            follower.state().saved = Some((format, tail));
            let (kept, is_kept) = oneshot::channel();
            cx.mail_later(&follower.runtime, Mail::Saves(kept));
            follower.runtime.spawn(async move {
                match is_kept.await {
                    Ok(true) => asked.done(),
                    _ => asked.failed(Error::Failed, "the session couldn't keep that"),
                }
            });
        }

        Want::Made(made) if made.until.is_some() => follower.finds(made, asked),
        Want::Made(made) => {
            let turn = format!("{}-{}", follower.module().id, made.since);
            made::show(cx, &turn, move || turn_of(made), move || asked.done());
        }
        Want::Process { pid } => follower.look_up(pid, asked),
        Want::Join => follower.joins(asked),
        Want::Links { text } => {
            // A bare address names only the port, and changes no card.
            let bare = text.strip_prefix("http://localhost:").and_then(|port| port.parse().ok());
            match bare {
                Some(port) => cx.web_app(port, None),
                None => links::look(cx, &text),
            }
            asked.done();
        }
        _ => asked.failed(Error::NotAllowed, "this isn't for a plugin here"),
    }
}

impl Follower {
    fn put(&self, item: String, mut what: What, at: Option<u64>) {
        if let What::Asked { ask, .. } = &mut what {
            *ask = self.phones_ask(ask);
        }
        self.cx.put_at(item, what, at.unwrap_or_else(now));
    }

    fn notifies(&self, item: Option<String>, text: String, at: Option<u64>) {
        if let Some(item) = item {
            // A log that is read again says it once more.
            if self.cx.has(&item) {
                return;
            }
            // Else it could ring twice, when this process ends before the item is kept.
            self.cx.saves_soon();
            self.put(item, What::Wrote { text: text.clone(), writing: false }, at);
        }
        if at.is_none_or(|at| now().saturating_sub(at) < NEWS) {
            let (session, app_name) = (self.cx.session.clone(), self.module().name().to_owned());
            self.cx.hub.word(Word { session, app_name, text, at: now() });
        }
    }

    /// The shell that the program was started by.
    pub(super) fn reads(&self) -> Shell {
        let shell = system::process(self.shell).map(|shell| shell.name).unwrap_or_default();
        Shell::reading(&shell)
    }

    fn reopens(&self, with: Option<Reopens>) {
        let left = !self.is_there();
        let Some(with) = with else { return self.cx.nothing_to_open(left) };
        let shell = self.reads();
        let word = |word: &String| match shells::plain(word) {
            true => Some(word.clone()),
            false => shell.quote(word),
        };
        let words: Option<Vec<String>> = with.args.iter().map(word).collect();
        let Some(words) = words else { return self.cx.nothing_to_open(left) };
        let folder = Some(with.folder.as_str()).filter(|folder| !folder.is_empty());
        self.cx.goes_on_in(folder, &self.module().id, &with.name, &words.join(" "), left);
        if left {
            self.cx.forget_left(&self.runtime);
        }
    }

    fn keyboard(self: &Arc<Self>, wait: u32, asked: Asked) {
        let id = asked.id();
        let number = {
            let mut state = self.state();
            state.typing.is_none().then(|| state.wants(id))
        };
        let Some(number) = number else { return yes(asked, true) };
        let (follower, keyboard) = (Arc::clone(self), Arc::clone(&self.keyboard));
        self.runtime.spawn(async move {
            let wait = Duration::from_millis(wait.into());
            let guard = timeout(wait, keyboard.lock_owned()).await.ok();
            let mut state = follower.state();
            // It may have given up by now, and nobody would let the keyboard go then.
            let wanted = state.wanted.get(&id) == Some(&number);
            if wanted {
                state.wanted.remove(&id);
            }
            let ours = wanted && guard.is_some() && state.runs;
            if ours {
                state.typing = guard;
            }
            drop(state);
            yes(asked, ours);
        });
    }

    /// A disk on a server may not answer, and macOS may ask the person first.
    fn finds(&self, made: Made, asked: Asked) {
        self.runtime.spawn(async move {
            let looked = timeout(LOOKS, system::aside(move || files_of(made))).await;
            let files = looked.ok().flatten().unwrap_or_default();
            asked.reply(Reply::Files { files }, Vec::new());
        });
    }

    /// A process that is this plugin's business: its own, one whose hook came here, and what runs
    /// below those.
    fn look_up(self: &Arc<Self>, pid: u32, asked: Asked) {
        let mut ours = vec![self.process.pid];
        ours.extend(self.state().also.keys());
        let (module, shell) = (self.module(), self.shell);
        self.runtime.spawn_blocking(move || {
            if !ours.contains(&pid) && !ours.iter().any(|of| system::below(*of).contains(&pid)) {
                return asked.failed(Error::NotAllowed, "not a process of its program");
            }
            let found = system::process(pid).filter(|_| system::alive(pid));
            let process = found.map(|program| api::Process {
                elsewhere: in_another_terminal(pid, shell),
                ..process(&module, &program)
            });
            asked.reply(Reply::Process { process }, Vec::new());
        });
    }
}

/// The files of a turn that is read back, for the plugin to put where they belong.
fn files_of(made: Made) -> Vec<FileInfo> {
    let until = time(made.until.unwrap_or(made.since));
    let files = made::named_in(&turn_of(made), until);
    let info = |path: PathBuf| {
        let found = path.metadata().ok()?;
        let changed = found.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(FileInfo {
            name: path.file_name()?.to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            size: found.len(),
            changed: changed.as_millis() as u64,
            folder: false,
        })
    };
    files.into_iter().filter_map(info).collect()
}

/// The end of the year 9999. The clock of Windows ends sooner than a plugin can count.
const LAST: u64 = 253_402_300_799_999;

fn time(at: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(at.min(LAST))
}

/// What a turn did, with the names of files in it found.
fn turn_of(made: Made) -> made::Turn {
    let folder = PathBuf::from(&made.folder);
    let mut shown: Vec<PathBuf> = made.shown.iter().map(PathBuf::from).collect();
    let mut named = Vec::new();
    for wrote in &made.wrote {
        let path = PathBuf::from(&wrote.path);
        named.extend(made::in_text(&path, &wrote.text, &folder, time(wrote.at)));
        shown.push(path);
    }
    // A long turn edits the same files again and again.
    shown.sort();
    shown.dedup();
    let edited = made::Edited::new(&shown);
    for ran in &made.ran {
        let folder = PathBuf::from(&ran.folder);
        named.extend(made::in_command(
            &ran.command,
            ran.shell.as_deref(),
            &folder,
            time(ran.at),
            &edited,
        ));
    }
    made::Turn { folder, since: time(made.since), reply: made.reply, named, shown }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_plugin_api::{Command, Written};

    /// Whoever waits for the cards gives up after two seconds.
    #[test]
    fn what_many_agents_did_in_hours_is_looked_through_at_once() {
        let folder = std::env::temp_dir().join(format!("kr-long-turn-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let place = folder.to_string_lossy().into_owned();
        let script = |at| format!("{place}/src/part{}/step{}.py", at % 60, at % 1500);
        let text = "read('data.csv'), write('index.html')\n".repeat(40);
        let wrote = |at| Written { path: script(at), text: text.clone(), at };
        let words = "alder amber basin birch ".repeat(80);
        let ran = |at| {
            let command = format!("python3 {} && echo {words}", script(at * 7));
            Command { command, shell: None, folder: place.clone(), at }
        };
        let last = Command { command: "convert a b.png".into(), folder: place.clone(), ..ran(0) };
        std::fs::write(folder.join("b.png"), "x").expect("a picture");
        let made = Made {
            folder: place.clone(),
            wrote: (0..2000).map(wrote).collect(),
            shown: (0..12_000).map(script).collect(),
            ran: (0..2000).map(ran).chain([last]).collect(),
            until: Some(u64::MAX / 2),
            ..Made::default()
        };
        let began = std::time::Instant::now();
        let found: Vec<String> = files_of(made).into_iter().map(|file| file.name).collect();
        let took = began.elapsed();
        std::fs::remove_dir_all(&folder).expect("it goes");
        assert_eq!(found, ["b.png"]);
        // Three seconds in a build for tests, seven times that beside many other tests, and many minutes
        // if each command is compared with each file.
        assert!(took < Duration::from_secs(60), "{took:?}");
    }

    #[test]
    fn a_turn_that_is_read_back_has_only_what_it_left() {
        let folder = std::env::temp_dir().join(format!("kr-read-back-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("a time").as_millis() as u64;
        let hour = 60 * 60 * 1000;
        for (name, changed) in [("chart.png", now - 2 * hour), ("later.png", now)] {
            let file = std::fs::File::create(folder.join(name)).expect("a file");
            file.set_modified(time(changed)).expect("its time");
        }
        let place = folder.to_string_lossy().into_owned();
        let command = "python3 plot.py chart.png later.png".to_owned();
        let made = Made {
            since: now - 3 * hour,
            folder: place.clone(),
            ran: vec![Command { command, shell: None, folder: place, at: now - 3 * hour }],
            until: Some(now - hour),
            ..Made::default()
        };
        let found: Vec<String> = files_of(made).into_iter().map(|file| file.name).collect();
        std::fs::remove_dir_all(&folder).expect("it goes");
        // The other one was changed by somebody since.
        assert_eq!(found, ["chart.png"]);
    }
}
