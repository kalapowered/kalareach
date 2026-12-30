// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks of its session. Whatever only changes what the hub knows is done, and
//! answered, before this returns, so that a plugin's requests take effect in the order in which it
//! sent them. Files, streams, programs and HTTP are the engine's.

use super::typing::Job;
use super::{Follower, kept, process, talk};
use crate::agents::{self, made};
use crate::hub::Mail;
use crate::hub::session::now;
use crate::shells::{self, Shell};
use crate::system;
use kr_engine::Asked;
use kr_plugin_api::{Error, Made, Reopens, Reply, Want};
use kr_wire::What;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// The most that a plugin may save.
const SAVED: usize = 1024 * 1024;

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
            if follower.asked_as(&ask, of) {
                follower.answered(&ask, how);
            }
            asked.done();
        }
        Want::Card { card } => {
            let card = card.filter(|_| follower.state().front.is_some());
            follower.cards.send_modify(|wanted| wanted.card = card);
            asked.done();
        }

        Want::Keyboard { wait } => follower.keyboard(wait, asked),
        Want::LetGo => {
            follower.state().typing = None;
            asked.done();
        }
        Want::Type(_) if !follower.module.manifest.allow.types => {
            asked.failed(Error::NotAllowed, "its manifest says nothing of typing");
        }
        Want::Type(what) => {
            let number = {
                let mut state = follower.state();
                state.typed += 1;
                let number = state.typed;
                state.wanted.insert(asked.id(), number);
                number
            };
            // Dropped once nobody types any more, which answers it.
            let _ = follower.jobs.send(Job { what, bytes: tail, asked, number });
        }

        Want::Print { hook } => follower.print(&hook, &tail, asked),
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

        Want::Keep { name, value } => match kept::keep(&follower.module.id, name, value) {
            Ok(true) => asked.done(),
            Ok(false) => asked.failed(Error::TooLarge, "a plugin may keep 64 KiB on a computer"),
            Err(error) => asked.failed(Error::Failed, error.to_string()),
        },
        Want::Kept { name } => {
            let value = kept::all(&follower.module.id).remove(&name);
            asked.reply(Reply::Kept { value }, Vec::new());
        }

        Want::Made(made) => {
            let turn = format!("{}-{}", follower.module.id, made.since);
            made::show(cx, &turn, move || turn_of(made));
            asked.done();
        }
        Want::Process { pid } => follower.look_up(pid, asked),
        Want::Join => follower.joins(asked),
        Want::Links { text } => {
            // A bare address names only the port, and changes no card.
            let bare = text.strip_prefix("http://localhost:").and_then(|port| port.parse().ok());
            match bare {
                Some(port) => cx.web_app(port, None),
                None => agents::look_for_web_apps(cx, &text),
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

    fn reopens(&self, with: Option<Reopens>) {
        let Some(with) = with else { return self.cx.nothing_to_open() };
        let shell = system::process(self.shell).map(|shell| shell.name).unwrap_or_default();
        let shell = Shell::reading(&shell);
        let word = |word: &String| match shells::plain(word) {
            true => Some(word.clone()),
            false => shell.quote(word),
        };
        let words: Option<Vec<String>> = with.args.iter().map(word).collect();
        let Some(words) = words else { return self.cx.nothing_to_open() };
        let folder = Some(with.folder.as_str()).filter(|folder| !folder.is_empty());
        self.cx.goes_on_in(folder, &self.module.id, &with.name, &words.join(" "));
    }

    fn keyboard(self: &Arc<Self>, wait: u32, asked: Asked) {
        if self.state().typing.is_some() {
            return yes(asked, true);
        }
        let (follower, keyboard) = (Arc::clone(self), Arc::clone(&self.keyboard));
        self.runtime.spawn(async move {
            let wait = Duration::from_millis(wait.into());
            let guard = timeout(wait, keyboard.lock_owned()).await.ok();
            let mut state = follower.state();
            let ours = guard.is_some() && state.runs;
            if ours {
                state.typing = guard;
            }
            drop(state);
            yes(asked, ours);
        });
    }

    /// A process that is this plugin's business: its own, one whose hook came here, and what runs
    /// below those.
    fn look_up(self: &Arc<Self>, pid: u32, asked: Asked) {
        let mut ours = vec![self.process.pid];
        ours.extend(self.state().also.iter());
        let module = self.module.clone();
        self.runtime.spawn_blocking(move || {
            if !ours.contains(&pid) && !ours.iter().any(|of| system::below(*of).contains(&pid)) {
                return asked.failed(Error::NotAllowed, "not a process of its program");
            }
            let found = system::process(pid).filter(|_| system::alive(pid));
            let process = found.map(|program| process(&module, &program));
            asked.reply(Reply::Process { process }, Vec::new());
        });
    }
}

/// What a turn did, with the names of files in it found.
fn turn_of(made: Made) -> made::Turn {
    let time = |at: u64| UNIX_EPOCH + Duration::from_millis(at);
    let folder = PathBuf::from(&made.folder);
    let mut shown: Vec<PathBuf> = made.shown.iter().map(PathBuf::from).collect();
    let mut named = Vec::new();
    for wrote in &made.wrote {
        let path = PathBuf::from(&wrote.path);
        named.extend(made::in_text(&path, &wrote.text, &folder, time(wrote.at)));
        shown.push(path);
    }
    for ran in &made.ran {
        let folder = PathBuf::from(&ran.folder);
        named.extend(made::in_command(
            &ran.command,
            ran.shell.as_deref(),
            &folder,
            time(ran.at),
            &shown,
        ));
    }
    made::Turn { folder, since: time(made.since), reply: made.reply, named, shown }
}
