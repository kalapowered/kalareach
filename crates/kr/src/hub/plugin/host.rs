// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an instance runs in. The engine keeps it from everything that isn't handed to it, and calls
//! this on the instance's own thread.

use super::{Follower, lock, wants};
use crate::link::files_folder;
use crate::plugins::{self, Module, module};
use crate::{really, stand_in, system};
use kr_engine::{Asked, Down, Instance, Level, May};
use kr_plugin_api::manifest::Where;
use kr_plugin_api::talk::SessionState;
use kr_plugin_api::{Event, NOTIFY, On, Program, Role, Start, Want};
use kr_wire::What;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, MutexGuard};

/// Folders above the session's that are looked at.
const ABOVE: usize = 32;

struct Host(Arc<Follower>);

/// Starts the module for this process. None if the system has no thread left for it.
fn start(follower: &Arc<Follower>) -> Option<Instance> {
    let module = follower.module();
    let host = Host(Arc::clone(follower));
    let (code, runtime) = (Arc::clone(&module.code), follower.runtime.clone());
    match Instance::new(&module.id, code, module.limits(), may(follower), runtime, host) {
        Ok(instance) => Some(instance),
        Err(error) => {
            tracing::warn!("the plugin {} didn't start: {error}", module.id);
            None
        }
    }
}

impl kr_engine::Host for Host {
    fn start(&self, fresh: bool) -> (Start, Vec<u8>) {
        self.0.starts(fresh)
    }

    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>) {
        wants::want(&self.0, asked, want, tail);
    }

    fn cancelled(&self, id: u64) {
        let mut state = self.0.state();
        state.wanted.remove(&id);
        state.joining.take_if(|(of, _)| *of == id);
    }

    fn lasts(&self, on: &On) -> bool {
        self.0.lasts(on)
    }

    fn log(&self, level: Level, line: String) {
        let id = &self.0.module().id;
        match level {
            Level::Error => tracing::error!("{id}: {line}"),
            Level::Warn => tracing::warn!("{id}: {line}"),
            Level::Info => tracing::info!("{id}: {line}"),
        }
    }

    fn down(&self, down: Down) {
        let _runtime = self.0.runtime.enter();
        // We wanted a new one, which goes on where this one was. Something may have come since then.
        if down.why.is_none() && down.again {
            self.0.leaves_open();
            return;
        }
        let mut another = None;
        if let Some(why) = &down.why {
            let module = self.0.module();
            tracing::warn!("the plugin {} ended: {why}", module.id);
            if !down.again {
                module::went_wrong(&module, &why.to_string());
            }
            // Also before it is given up here, if it was somewhere else.
            another = module::instead_of(&module);
        }
        let again = down.again || another.is_some();
        {
            let mut state = self.0.state();
            (state.runs, state.down, state.hears) = (false, true, again);
            if !down.again {
                // Whatever comes next begins without it.
                state.saved = None;
            }
        }
        match again {
            true => self.0.pauses(),
            false => self.0.is_lost(),
        }
        if let Some(module) = another {
            self.0.goes_on_with(module);
        }
        self.0.shows_another_way();
    }
}

impl Follower {
    /// This module takes the place of the one that failed.
    pub(super) fn goes_on_with(self: &Arc<Self>, module: Arc<Module>) {
        // The last one may still read how it ended.
        if !self.is_there() {
            return;
        }
        let newer = if module.is_newer() { "a newer one" } else { "the one in this kr" };
        tracing::info!("the plugin {} goes on as {newer}", module.id);
        // What the one before it could read isn't all for this one, nor is what it saved.
        {
            let mut current = lock(&self.module);
            *current = module;
            self.reads.clear();
        }
        let was_lost = {
            let mut state = self.state();
            state.saved = None;
            !std::mem::replace(&mut state.hears, true)
        };
        if was_lost && self.is_there() {
            self.notes_loss("KalaReach shows this conversation again.".to_owned(), false);
        }
        let instance = lock(&self.instance);
        // Whoever waits for the end of its process takes the instance away once, and that may be over.
        if self.is_there() {
            self.begins(instance);
        }
    }

    /// Starts its module. Until that is done, whoever has news for it waits for `instance`.
    pub(super) fn begins(self: &Arc<Self>, mut instance: MutexGuard<'_, Option<Instance>>) {
        *instance = start(self);
        let started = instance.is_some();
        drop(instance);
        if !started {
            self.is_lost();
            self.shows_another_way();
        }
    }

    /// No instance follows its program any more. What was open ends, and nothing waits for one: the
    /// program is shown as any screen is from now on.
    pub(super) fn is_lost(&self) {
        {
            let mut state = self.state();
            (state.down, state.hears) = (true, false);
            if self.module().is_agent() {
                // Nobody hears when it has finished.
                if matches!(state.show.state, Some(SessionState::Working { .. })) {
                    (state.show.state, state.show.line) =
                        (Some(SessionState::Idle), Some(String::new()));
                }
                (state.show.can_queue, state.show.takes_files) = (Some(false), Some(false));
            }
        }
        self.closes(false);
        self.holds_all();
        if self.is_there() {
            self.notes_loss(self.lost_words(), true);
        }
    }

    /// Says in the conversation of an agent whether it goes on, in one row.
    fn notes_loss(&self, text: String, bad: bool) {
        if self.module().is_agent() && self.state().was_front {
            self.cx.put(format!("lost-{}", self.process.pid), What::Note { text, bad });
        }
    }

    /// Why the conversation stops, and why a question that was open is gone.
    pub(super) fn lost_words(&self) -> String {
        let module = self.module();
        let name = module.name();
        format!(
            "KalaReach can't show this conversation any more. {name} keeps running: go on in \
             Terminal. Start it again to get the conversation back."
        )
    }

    /// The first message of an instance, and what the last one saved.
    fn starts(self: &Arc<Self>, fresh: bool) -> (Start, Vec<u8>) {
        // From here on whoever wants something from it tells it, and this message has all from before.
        let mut state = self.state();
        let anew = !std::mem::replace(&mut state.runs, true);
        state.down = false;
        if fresh {
            // Nor does the next main process get it.
            state.saved = None;
        }
        let saved = state.saved.clone();
        let (front, parcel) = (state.front, state.parcel.take());
        let again = anew && state.show.state.is_some();
        drop(state);
        if again && front.is_some() {
            // Its "idle" is no news about what finished before, and nobody has seen.
            self.cx.hub.live(&self.cx.session, |live| live.taken_over = true);
        }
        let (saved, blob) = saved.map_or((None, Vec::new()), |(format, blob)| (Some(format), blob));
        let known = self.cx.hub.live(&self.cx.session, |live| live.talk.ids());
        let program = Program {
            session: self.cx.session.clone(),
            process: self.process.clone(),
            folder: self.folder.clone(),
            front,
            typed: self.cx.typed_word(),
            saved,
            known: known.unwrap_or_default(),
            waits: self.waits(),
            drawn: self.drawn,
            away: self.drawn && plugins::terminal_of(&self.process.name) == Some(Where::Away),
            parcel,
        };
        self.tells_all();
        self.tells_hooks();
        self.expects_asks();
        self.shows_another_way();
        (
            Start {
                host: module::host(&self.module().id, configs(self)),
                role: Role::Program(program),
                can: vec![NOTIFY.to_owned()],
            },
            blob,
        )
    }
}

impl Follower {
    /// All that a new instance sees and nothing else brings: the program may print nothing for hours.
    fn tells_all(&self) {
        let state = self.state();
        if let Some(number) = state.front {
            self.tell(Event::Front { number });
            if self.module().manifest.screen.events && state.picture.now().picture > 0 {
                self.tell(Event::Screen(state.picture.now().clone()));
            }
        }
        self.tell(Event::Desk(state.desk));
        self.tell(Event::Phones(state.phones));
    }
}

/// Where this process has the files of its program, if one of its variables says so.
fn config(follower: &Follower, variable: &str) -> Option<String> {
    let said = lock(&follower.config).get(variable).cloned();
    said.or_else(|| system::variable(follower.process.pid, variable))
}

/// The folders of its program, as they are for this process.
fn configs(follower: &Follower) -> BTreeMap<String, String> {
    let set = |variable: &str| config(follower, variable).or_else(|| std::env::var(variable).ok());
    module::configs(&follower.module().manifest.allow, set)
}

/// What the instance may reach, from its manifest, its process and its session.
fn may(follower: &Arc<Follower>) -> May {
    let allow = &follower.module().manifest.allow;
    let mut read = vec![files_folder()];
    let folders = [follower.cx.info().map(|info| info.folder), follower.process.folder.clone()];
    for folder in folders.into_iter().flatten().filter(|folder| !folder.is_empty()) {
        let folder = PathBuf::from(folder);
        for above in folder.ancestors().take(ABOVE) {
            read.extend(allow.above.iter().map(|name| above.join(name)));
        }
        read.push(folder);
    }
    read.extend(module::readable(allow, &configs(follower)));
    let program = (!allow.run.is_empty()).then(|| own_program(follower)).flatten();
    follower.reads.add(read);
    May {
        read: follower.reads.clone(),
        own: module::files(&follower.module().id),
        elsewhere: really::away,
        run: program,
        http: allow.http.then(|| {
            let process = &follower.process;
            module::serves(process.pid, Some(process.started))
        }),
    }
}

/// The program that the process runs, as it can be started once more.
fn own_program(follower: &Follower) -> Option<kr_engine::Program> {
    let process = &follower.process;
    let allow = &follower.module().manifest.allow;
    let lines = allow.run.clone();
    // It answers for the settings of this process, which need not be those of the main process. On
    // Windows only a hook brings them, and later.
    let known = |name: &String| Some((name.clone(), config(follower, name)?));
    let known: Vec<_> = allow.config.keys().filter_map(known).collect();
    lock(&follower.config).extend(known);
    let set = Arc::clone(&follower.config);
    if let Some(rules) = follower.module().manifest.stand_in.as_ref().filter(|_| process.stand_in) {
        let path = stand_in::real_program(&rules.command)?;
        return Some(kr_engine::Program { path, before: Vec::new(), set, lines });
    }
    let before = plugins::started_as(&process.path, &process.args)?;
    let before = before.iter().map(OsString::from).collect();
    Some(kr_engine::Program { path: PathBuf::from(&process.path), before, set, lines })
}
