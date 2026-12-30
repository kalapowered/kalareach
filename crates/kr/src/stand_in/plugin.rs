// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Runs the plugin of a program that stands in for it. It has the engine around it like every
//! plugin, and beyond files it can only ask for what [`drive`] does.

use super::drive::{Answer, Asks, Module as Driven, drive};
use super::{Place, Proxy, Wraps};
use crate::link::files;
use crate::plugins::{Module, Plugin};
use crate::{paths, plugins, system};
use kr_engine::{Asked, Down, Instance, Level, Limits, May};
use kr_plugin_api::manifest::StandInRules;
use kr_plugin_api::stand_in::StandIn;
use kr_plugin_api::{self as api, Error, Event, On, Reply, Role, Start, Want};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

/// Folders above the person's that are looked at.
const ABOVE: usize = 32;

/// The plugin that stands in for this command.
pub fn of(command: &str) -> Option<Arc<Module>> {
    let is = |rules: &StandInRules| rules.command == command && !rules.only_env;
    let here = |rules: &StandInRules| !rules.not_on.contains(&os());
    let all = plugins::all();
    let stands = |one: &&Arc<Plugin>| {
        one.stand_in.as_ref().is_some_and(|rules| is(rules) && here(rules))
    };
    plugins::module::with_id(&all.iter().find(stands)?.id)
}

pub fn launch(module: &Arc<Module>, args: Vec<OsString>) -> ExitCode {
    let rules = module.manifest.stand_in.clone().unwrap_or_default();
    let packages = module.manifest.program.packages.clone();
    // The folders of installers are in that list too, and no name of a package ends like them.
    let packages = packages.into_iter().filter(|package| !package.ends_with('/')).collect();
    let wraps = Wraps { name: rules.command.clone(), packages };
    let given = args.clone();
    super::launch(wraps, &args, |_| Some(()), |place, ()| stand_in(place, module, rules, given))
}

/// The reason, when the program has to run plainly.
async fn stand_in(
    place: Place,
    module: &Module,
    rules: StandInRules,
    args: Vec<OsString>,
) -> Result<ExitCode, String> {
    let folder = std::env::current_dir().map_err(|_| "its folder is gone")?;
    let proxy = match rules.proxy {
        true => Some(Proxy::listen().await.ok_or("no port can be opened")?),
        false => None,
    };
    let mut about = place.about(&args, &folder, &rules.env).ok_or("one of the words isn't text")?;
    about.proxy = proxy.as_ref().map(|(proxy, _)| proxy.url());
    let (asks, asked) = mpsc::unbounded_channel();
    let host = Host { id: module.id.clone(), about, asks };
    // One that went wrong knows nothing any more of what it started, so it doesn't start again.
    let mut limits = Limits { again: &[], ..Limits::default() };
    if let Some(memory) = module.manifest.allow.memory {
        limits.memory = (memory.min(256) as usize) << 20;
    }
    let may = may(module, &place, &folder);
    let runtime = Handle::current();
    let instance = Instance::new(&module.id, Arc::clone(&module.code), limits, may, runtime, host)
        .map_err(|why| why.to_string())?;
    let instance = Rc::new(instance);
    let told = Rc::clone(&instance);
    let tell = move |happened, tail: &[u8]| told.tell(&Event::StandIn(happened), tail);
    let keeps_up = Box::new(move || instance.keeps_up());
    let driven = Driven { tell: Box::new(tell), keeps_up, asks: asked };
    drive(&place, &folder, proxy, driven).await.map(ExitCode::from)
}

/// What the instance runs in. All of this is called on the instance's own thread.
struct Host {
    id: String,
    about: StandIn,
    asks: mpsc::UnboundedSender<Asks>,
}

impl kr_engine::Host for Host {
    fn start(&self, _fresh: bool) -> (Start, Vec<u8>) {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let host = api::Host {
            os: os(),
            version: kr_hold::VERSION.to_owned(),
            root: text(&paths::root()),
            program: std::env::current_exe().map(|path| text(&path)).unwrap_or_default(),
            home: text(&paths::home()),
            uploads: text(&files::base()),
            off: false,
        };
        let start = Start { host, role: Role::StandIn(self.about.clone()), can: Vec::new() };
        (start, Vec::new())
    }

    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>) {
        let act = match want {
            Want::StandIn(act) => act,
            // Whether one of its earlier selves is still there, and nothing about anybody else.
            Want::Process { pid } if !system::alive(pid) => {
                return asked.reply(Reply::Process { process: None }, Vec::new());
            }
            Want::Process { .. } => {
                return asked.failed(Error::NotAllowed, "a stand-in hears of nobody who is there");
            }
            _ => return asked.failed(Error::NotAllowed, "there is no session to a stand-in"),
        };
        let (id, number) = (self.id.clone(), asked.id());
        let answer: Answer = Box::new(move |done| match done {
            Ok(()) => asked.done(),
            Err((error, words)) => {
                // Somebody who has just gone is no mistake.
                if error != Error::Gone {
                    tracing::warn!("{id}: {words}");
                }
                asked.failed(error, words);
            }
        });
        // Once the terminal is over, nobody is there, and the answer is that it failed.
        let _ = self.asks.send(Asks::Act(number, act, tail, answer));
    }

    fn cancelled(&self, _id: u64) {}

    fn lasts(&self, on: &On) -> bool {
        matches!(on, On::Nobody) // the main process has the people
    }

    fn log(&self, level: Level, line: String) {
        let id = &self.id;
        match level {
            Level::Error => tracing::error!("{id}: {line}"),
            Level::Warn => tracing::warn!("{id}: {line}"),
            Level::Info => tracing::info!("{id}: {line}"),
        }
    }

    fn down(&self, down: Down) {
        let why = down.why.map_or_else(|| "its plugin ended".to_owned(), |why| why.to_string());
        let _ = self.asks.send(Asks::Failed(why));
    }
}

fn os() -> api::Os {
    match std::env::consts::OS {
        "macos" => api::Os::Mac,
        "windows" => api::Os::Windows,
        _ => api::Os::Linux,
    }
}

/// What the instance may reach, from its manifest and the person's folder.
fn may(module: &Module, place: &Place, folder: &Path) -> May {
    let allow = &module.manifest.allow;
    let mut read = vec![folder.to_owned()];
    for above in folder.ancestors().take(ABOVE) {
        read.extend(allow.above.iter().map(|name| above.join(name)));
    }
    for (variable, usual) in &allow.config {
        let set = std::env::var_os(variable).filter(|set| !set.is_empty());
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
    let own = paths::root().join("plugin-files").join(&module.id);
    let lines = allow.run.clone();
    let program = || kr_engine::Program { path: place.program.clone(), before: Vec::new(), lines };
    May {
        read,
        own,
        elsewhere: system::elsewhere,
        run: (!allow.run.is_empty()).then(program),
        // The server that we start, and the way through us to it.
        http: allow.http.then(|| module::serves(std::process::id())).flatten(),
    }
}
