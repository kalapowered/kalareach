// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an instance runs in. The engine keeps it from everything that isn't handed to it, and calls
//! this on the instance's own thread.

use super::{Follower, wants};
use crate::link::files_folder;
use crate::plugins::module;
use crate::{paths, stand_in, system};
use kr_engine::{Asked, Down, Instance, Level, Limits, May};
use kr_plugin_api::{self as api, Event, On, Program, Role, Start, Want};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The most memory that a manifest can ask for, in megabytes.
const MEMORY: u32 = 256;
/// Folders above the session's that are looked at.
const ABOVE: usize = 32;

struct Host(Arc<Follower>);

/// Starts the module for this process. None if the system has no thread left for it.
pub fn start(follower: &Arc<Follower>) -> Option<Instance> {
    let module = &follower.module;
    let mut limits = Limits::default();
    if let Some(memory) = module.manifest.allow.memory {
        limits.memory = (memory.min(MEMORY) as usize) << 20;
    }
    let host = Host(Arc::clone(follower));
    let (code, runtime) = (Arc::clone(&module.code), follower.runtime.clone());
    match Instance::new(&module.id, code, limits, may(follower), runtime, host) {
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
        self.0.state().wanted.remove(&id);
    }

    fn lasts(&self, on: &On) -> bool {
        self.0.lasts(on)
    }

    fn log(&self, level: Level, line: String) {
        let id = &self.0.module.id;
        match level {
            Level::Error => tracing::error!("{id}: {line}"),
            Level::Warn => tracing::warn!("{id}: {line}"),
            Level::Info => tracing::info!("{id}: {line}"),
        }
    }

    fn down(&self, down: Down) {
        let _runtime = self.0.runtime.enter();
        // We wanted a new one, which goes on where this one was. Nobody waited for it.
        if down.why.is_none() && down.again {
            return;
        }
        if let Some(why) = &down.why {
            tracing::warn!("the plugin {} ended: {why}", self.0.module.id);
        }
        {
            let mut state = self.0.state();
            (state.runs, state.down, state.hears) = (false, true, down.again);
        }
        match down.again {
            true => self.0.pauses(),
            false => self.0.closes(false),
        }
        self.0.shows_another_way();
    }
}

impl Follower {
    /// The first message of an instance, and what the last one saved.
    fn starts(self: &Arc<Self>, fresh: bool) -> (Start, Vec<u8>) {
        let info = self.cx.info();
        // From here on whoever wants something from it tells it, and this message has all from before.
        let mut state = self.state();
        let anew = !std::mem::replace(&mut state.runs, true);
        state.down = false;
        let saved = state.saved.clone().filter(|_| !fresh);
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
            folder: info.map(|info| info.folder).unwrap_or_default(),
            front,
            typed: self.cx.typed_word(),
            saved,
            known: known.unwrap_or_default(),
            waits: self.waits(),
            drawn: false,
            away: false,
            parcel,
        };
        let host = api::Host {
            os: match std::env::consts::OS {
                "macos" => api::Os::Mac,
                "windows" => api::Os::Windows,
                _ => api::Os::Linux,
            },
            version: kr_hold::VERSION.to_owned(),
            root: text(&paths::root()),
            program: std::env::current_exe().map(|path| text(&path)).unwrap_or_default(),
            home: text(&paths::home()),
            uploads: text(&files_folder()),
            off: false,
        };
        self.tells_all();
        if anew {
            self.tells_hooks();
            self.expects_asks();
        }
        self.shows_another_way();
        (Start { host, role: Role::Program(program), can: Vec::new() }, blob)
    }
}

impl Follower {
    /// All that a new instance sees and nothing else brings: the program may print nothing for hours.
    fn tells_all(&self) {
        let state = self.state();
        if let Some(number) = state.front {
            self.tell(Event::Front { number });
            if self.module.manifest.screen.events && state.picture.now().picture > 0 {
                self.tell(Event::Screen(state.picture.now().clone()));
            }
        }
        self.tell(Event::Desk(state.desk));
        self.tell(Event::Phones(state.phones));
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What the instance may reach, from its manifest, its process and its session.
fn may(follower: &Arc<Follower>) -> May {
    let allow = &follower.module.manifest.allow;
    let mut read = vec![files_folder()];
    let folders = [follower.cx.info().map(|info| info.folder), follower.process.folder.clone()];
    for folder in folders.into_iter().flatten().filter(|folder| !folder.is_empty()) {
        let folder = PathBuf::from(folder);
        for above in folder.ancestors().take(ABOVE) {
            read.extend(allow.above.iter().map(|name| above.join(name)));
        }
        read.push(folder);
    }
    for (variable, usual) in &allow.config {
        let set = system::variable(follower.process.pid, variable);
        let set = set.or_else(|| std::env::var(variable).ok()).filter(|set| !set.is_empty());
        let config = match (set, usual.strip_prefix("~/")) {
            (Some(set), _) => PathBuf::from(set),
            (None, Some(below)) => paths::home().join(below),
            (None, None) => PathBuf::from(usual),
        };
        match allow.read.as_slice() {
            [] => read.push(config),
            only => read.extend(only.iter().map(|name| config.join(name))),
        }
    }
    let program = (!allow.run.is_empty()).then(|| own_program(follower)).flatten();
    May {
        read,
        own: paths::root().join("plugin-files").join(&follower.module.id),
        elsewhere: system::elsewhere,
        run: program,
        http: allow.http.then(|| module::serves(follower.process.pid)).flatten(),
    }
}

/// The program that the process runs, as it can be started once more.
fn own_program(follower: &Follower) -> Option<kr_engine::Program> {
    let process = &follower.process;
    let lines = follower.module.manifest.allow.run.clone();
    if let Some(rules) = follower.module.manifest.stand_in.as_ref().filter(|_| process.stand_in) {
        let path = stand_in::real_program(&rules.command)?;
        return Some(kr_engine::Program { path, before: Vec::new(), lines });
    }
    let path = PathBuf::from(&process.path);
    let name = path.file_stem()?.to_string_lossy().into_owned();
    let commands = &follower.module.manifest.program.commands;
    // Something else runs it, which is told the script first: `node codex.js`.
    let script = process.args.get(1).filter(|_| !commands.contains(&name) && name == "node");
    let before = script.map(OsString::from).into_iter().collect();
    Some(kr_engine::Program { path, before, lines })
}
