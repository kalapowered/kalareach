// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Runs the plugin of a program that stands in for it. It has the engine around it like every
//! plugin, and beyond files it can only ask for what [`drive`] does.

use super::drive::{Answer, Asks, Module as Driven, drive};
use super::{Place, Proxy, Wraps};
use crate::plugins::{Module, Plugin, module};
use crate::{plugins, really, system};
use kr_engine::{Asked, Down, Instance, Level, Limits, May};
use kr_plugin_api::manifest::StandInRules;
use kr_plugin_api::stand_in::StandIn;
use kr_plugin_api::{Error, Event, On, Reply, Role, Start, Want};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

/// Folders above the person's that are looked at.
const ABOVE: usize = 32;

/// The plugin that stands in for this command.
pub fn of(command: &str) -> Option<Arc<Module>> {
    let is = |rules: &StandInRules| rules.command == command && !rules.only_env;
    let here = |rules: &StandInRules| !rules.not_on.contains(&plugins::here());
    let stands =
        |one: &&Arc<Plugin>| one.stand_in.as_ref().is_some_and(|rules| is(rules) && here(rules));
    module::with_id(&plugins::all().iter().find(stands)?.id)
}

pub fn launch(module: &Arc<Module>, args: Vec<OsString>) -> ExitCode {
    let rules = module.manifest.stand_in.clone().unwrap_or_default();
    let packages = module.manifest.program.packages.clone();
    // The folders of installers are in that list too, and no name of a package ends like them.
    let packages = packages.into_iter().filter(|package| !package.ends_with('/')).collect();
    let wraps = Wraps { name: rules.command.clone(), packages };
    let given = args.clone();
    // On Linux its server may wait for ever for a place to watch files with.
    let blind = !rules.unwatched.is_empty() && !super::sys::can_watch_files();
    if blind {
        for (name, value) in &rules.unwatched {
            // SAFETY: no other thread runs yet.
            unsafe { std::env::set_var(name, value) };
        }
    }
    super::launch(
        wraps,
        &args,
        |args| (!plugins::leaves(&module.manifest.program, args)).then_some(()),
        |place, ()| {
            if blind {
                tracing::warn!(
                    "no inotify instance is left, so {} watches no files",
                    rules.command
                );
            }
            stand_in(place, module, rules, given)
        },
    )
}

/// So many seconds a request waits for its plugin's yes if the manifest doesn't say.
const PROXY_WAITS: u32 = 10;

/// The reason, when the program has to run plainly.
async fn stand_in(
    place: Place,
    module: &Arc<Module>,
    rules: StandInRules,
    args: Vec<OsString>,
) -> Result<ExitCode, String> {
    let folder = std::env::current_dir().map_err(|_| "its folder is gone")?;
    let waits = Duration::from_secs(rules.proxy_waits.unwrap_or(PROXY_WAITS).into());
    let proxy = match rules.proxy {
        true => Some(Proxy::listen(waits).await.ok_or("no port can be opened")?),
        false => None,
    };
    let mut about = place.about(&args, &folder, &rules.env).ok_or("one of the words isn't text")?;
    about.proxy = proxy.as_ref().map(|(proxy, _)| proxy.url());
    let (asks, asked) = mpsc::unbounded_channel();
    let set = |variable: &str| std::env::var(variable).ok();
    let config = module::configs(&module.manifest.allow, set);
    let may = may(module, &place, &folder, &config);
    let host = Host { module: Arc::clone(module), about, config, asks };
    // One that went wrong knows nothing any more of what it started, so it doesn't start again.
    let limits = Limits { again: &[], ..module.limits() };
    let runtime = Handle::current();
    let instance = Instance::new(&module.id, Arc::clone(&module.code), limits, may, runtime, host)
        .map_err(|why| why.to_string())?;
    let instance = Rc::new(instance);
    let told = Rc::clone(&instance);
    let id = module.id.clone();
    let tell = move |happened, tail: &[u8]| {
        // Messages come shortened, so this is one that no program sends.
        if !told.tell(&Event::StandIn(happened), tail) {
            tracing::warn!("{id}: {} bytes at once were too many for it, and are lost", tail.len());
        }
    };
    let keeps_up = Box::new(move || instance.keeps_up());
    // A busy computer can hold it up too, so the one in this `kr` takes over the second time.
    let of = Arc::clone(module);
    let stalled = Box::new(move |why: &str| module::stumbled(&of, why));
    let driven = Driven { tell: Box::new(tell), keeps_up, stalled, asks: asked };
    drive(&place, &folder, proxy, driven).await.map(ExitCode::from)
}

/// What the instance runs in. All of this is called on the instance's own thread.
struct Host {
    module: Arc<Module>,
    about: StandIn,
    config: BTreeMap<String, String>,
    asks: mpsc::UnboundedSender<Asks>,
}

impl kr_engine::Host for Host {
    fn start(&self, _fresh: bool) -> (Start, Vec<u8>) {
        let role = Role::StandIn(self.about.clone());
        let host = module::host(&self.module.id, self.config.clone());
        (Start { host, role, can: Vec::new() }, Vec::new())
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
        let (id, number) = (self.module.id.clone(), asked.id());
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
        let id = &self.module.id;
        match level {
            Level::Error => tracing::error!("{id}: {line}"),
            Level::Warn => tracing::warn!("{id}: {line}"),
            Level::Info => tracing::info!("{id}: {line}"),
        }
    }

    fn down(&self, down: Down) {
        if let Some(why) = &down.why {
            module::stumbled(&self.module, &why.to_string());
        }
        let why = down.why.map_or_else(|| "its plugin ended".to_owned(), |why| why.to_string());
        let _ = self.asks.send(Asks::Failed(why));
    }
}

/// What the instance may reach, from its manifest and the person's folder.
fn may(module: &Module, place: &Place, folder: &Path, config: &BTreeMap<String, String>) -> May {
    let allow = &module.manifest.allow;
    let mut read = vec![folder.to_owned()];
    for above in folder.ancestors().take(ABOVE) {
        read.extend(allow.above.iter().map(|name| above.join(name)));
    }
    read.extend(module::readable(allow, config));
    let own = module::files(&module.id);
    let lines = allow.run.clone();
    let path = place.program.clone();
    let program = || kr_engine::Program { path, before: Vec::new(), set: Vec::new(), lines };
    May {
        read: read.into(),
        own,
        elsewhere: really::away,
        run: (!allow.run.is_empty()).then(program),
        // The server that we start, and the way through us to it.
        http: allow.http.then(|| module::serves(std::process::id())).flatten(),
    }
}
