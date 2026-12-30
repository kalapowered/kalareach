// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The code of the plugins that have some: a WebAssembly module each, with its manifest inside. This
//! `kr` has those that it was built with, and the signed list brings newer ones. A `kr` that was built
//! without modules has the same plugins linked in.
//!
//! A module is looked at when its plugin is needed, so whoever needs none of them loses no time.

use super::list::{self, List};
use super::{Plugin, own_folder};
use crate::link::files_folder;
use crate::{paths, system};
use flate2::read::ZlibDecoder;
use kr_engine::{Code, Level, Local, Native};
use kr_plugin_api::call::{Answer, Call};
use kr_plugin_api::manifest::{Allow, Manifest, SECTION};
use kr_plugin_api::{self as api, INTERFACE};
use kr_plugins::sdk;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub struct Module {
    /// The name of its file: "claude".
    pub id: String,
    pub manifest: Manifest,
    pub code: Arc<Code>,
    /// The hash of one that the signed list brought.
    listed: Option<String>,
}

/// Those that were asked for. An instance keeps the one that it began with.
static LOADED: Mutex<BTreeMap<String, Option<Arc<Module>>>> = Mutex::new(BTreeMap::new());

fn loaded() -> MutexGuard<'static, BTreeMap<String, Option<Arc<Module>>>> {
    LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Module {
    /// Reads what its code brings with it. What is wrong is in the words for its author.
    pub fn new(id: &str, code: Code) -> Result<Module, String> {
        let manifest = code.section(SECTION).ok_or("it has no manifest in it")?;
        let manifest = str::from_utf8(manifest).map_err(|error| error.to_string())?;
        let manifest: Manifest = toml::from_str(manifest).map_err(|error| error.to_string())?;
        if manifest.interface.is_none_or(|interface| interface > INTERFACE) {
            return Err("it is for a newer KalaReach".to_owned());
        }
        Ok(Module { id: id.to_owned(), manifest, code: Arc::new(code), listed: None })
    }

    /// "Claude Code"
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn is_agent(&self) -> bool {
        self.manifest.program.agent
    }

    /// Whether these words behind its command only set something, so that the words that open a
    /// conversation can follow them. `wrapped`: they go to a program that starts this one.
    pub fn only_sets(&self, words: &[&str], wrapped: bool) -> bool {
        let words = words.iter().map(|word| (*word).to_owned()).collect();
        matches!(ask(&self.id, &Call::OnlySets { words, wrapped }), Some(Answer::Yes { yes: true }))
    }

    /// The same program as a file without code says it: what the rest of `kr` knows of it.
    pub fn plugin(&self) -> Plugin {
        // What it has to offer it says while it runs.
        let manifest = Manifest { buttons: Vec::new(), ..self.manifest.clone() };
        Plugin { id: self.id.clone(), manifest }
    }
}

/// The module of the plugin with this id, if it has one.
pub fn with_id(id: &str) -> Option<Arc<Module>> {
    if let Some(known) = loaded().get(id) {
        return known.clone();
    }
    // The list first, which stands there also where nothing asked for the plugins yet.
    let list = super::list();
    let listed = list.as_ref().and_then(|list| list.module(id));
    let module = match (own(id), listed) {
        (Some(own), _) => Some(own),
        (None, Some(listed)) => match from_list(id, &listed.sha256) {
            Ok(module) => Some(module),
            // Its manifest came from the list too, so all of it goes back to the one in this `kr`. Its
            // file may only have been damaged since, and then it comes again.
            Err(error) => {
                tracing::warn!("the newer plugin {id} can't be read: {error}");
                list::pass_over(&listed.sha256);
                super::reload();
                return with_id(id);
            }
        },
        (None, None) => inside(id),
    };
    loaded().entry(id.to_owned()).or_insert(module.map(Arc::new)).clone()
}

/// The same, if an instance of it follows its program. A shell's only answers questions.
pub fn follows(id: &str) -> Option<Arc<Module>> {
    with_id(id).filter(|module| module.manifest.shell.is_none())
}

/// The folders that a manifest names in `allow.config`, by their variables. `set` says what one of
/// these is in the process that it is about.
pub fn configs(allow: &Allow, set: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let folder = |(variable, usual): (&String, &String)| {
        let folder = match (set(variable).filter(|set| !set.is_empty()), usual.strip_prefix("~/")) {
            (Some(set), _) => set,
            (None, Some(below)) => paths::home().join(below).to_string_lossy().into_owned(),
            (None, None) => usual.clone(),
        };
        (variable.clone(), folder)
    };
    allow.config.iter().map(folder).collect()
}

/// What of them an instance may read.
pub fn readable(allow: &Allow, configs: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let folders = configs.values().map(PathBuf::from);
    match allow.read.as_slice() {
        [] => folders.collect(),
        only => folders.flat_map(|folder| only.iter().map(move |name| folder.join(name))).collect(),
    }
}

/// This one failed for good. One that the list brought gives way to the one in this `kr`, for
/// whatever comes next. False if there is no other.
pub fn went_wrong(module: &Module) -> bool {
    let Some(hash) = &module.listed else { return false };
    tracing::warn!("the newer plugin {} is left out, because it failed", module.id);
    list::leave_out(hash);
    super::reload();
    true
}

/// Asks the plugin with this id.
pub fn ask(id: &str, call: &Call) -> Option<Answer> {
    loop {
        let module = with_id(id)?;
        match module.code.ask(call, &[]) {
            Ok(answer) => return Some(answer),
            Err(error) => tracing::warn!("the plugin {id} can't answer: {error}"),
        }
        if !went_wrong(&module) {
            return None;
        }
    }
}

/// The module of each plugin that has one, by its hash, and its id. None in a build that has them
/// linked in.
pub fn hashes() -> BTreeMap<String, String> {
    let list = super::list();
    let listed = list.iter().flat_map(|list| list.modules.keys().map(String::as_str));
    let ids = kr_plugins::CODED.iter().copied().chain(listed);
    let hash = |id: &str| {
        let listed = list.as_ref().and_then(|list| list.module(id));
        let inside = || Some(list::hash_of(&bytes_inside(id)?));
        listed.map(|listed| listed.sha256.clone()).or_else(inside)
    };
    ids.filter_map(|id| Some((id.to_owned(), hash(id)?))).collect()
}

/// Forgets those that this list doesn't have, or has in another form.
pub(super) fn forget(list: Option<&List>) {
    let of_list = |id: &str| list.and_then(|list| Some(list.module(id)?.sha256.as_str()));
    loaded().retain(|id, module| match module {
        Some(module) => module.listed.as_deref() == of_list(id) && !cfg!(debug_assertions),
        None => false,
    });
}

/// The module that this `kr` was built with, as `plugins/build.sh` made it. None in a build that has
/// them linked in.
pub fn bytes_inside(id: &str) -> Option<Vec<u8>> {
    let (_, packed) = kr_plugins::modules().iter().find(|(own, _)| *own == id)?;
    let mut module = Vec::new();
    ZlibDecoder::new(*packed).read_to_end(&mut module).ok()?;
    Some(module)
}

/// The same one, after all of it was looked at. That takes longer than a start may.
pub fn inside_in_full(id: &str) -> Result<Module, String> {
    let Some(bytes) = bytes_inside(id) else {
        return linked(id).ok_or_else(|| "it isn't there".to_owned());
    };
    let module = Module::new(id, Code::new(&bytes)?)?;
    // A list could never bring a newer one, because the two are compared for that.
    if !list::has_our_files(id, list::files_of(&module.code).as_ref()) {
        return Err("its files aren't the ones that this kr knows".to_owned());
    }
    Ok(module)
}

fn inside(id: &str) -> Option<Module> {
    // `kr` does its work itself until that has moved.
    if kr_plugins::WAITING.contains(&id) {
        return None;
    }
    let Some(bytes) = bytes_inside(id) else { return linked(id) };
    // It was looked at when this version was made, and a start has no time for more.
    let module = Code::quick(&bytes).and_then(|code| Module::new(id, code));
    module.inspect_err(|error| tracing::error!("the plugin {id} isn't loaded: {error}")).ok()
}

fn from_list(id: &str, hash: &str) -> Result<Module, String> {
    let bytes = list::bytes(hash).map_err(|error| error.to_string())?;
    let module = Module::new(id, Code::quick(&bytes)?)?;
    Ok(Module { listed: Some(hash.to_owned()), ..module })
}

/// One that is linked in, in a build without modules. It speaks the same messages.
fn linked(id: &str) -> Option<Module> {
    let plugin = kr_plugins::native(id)?;
    let (_, manifest) = kr_plugins::MANIFESTS.iter().find(|(own, _)| *own == id)?;
    let make = move || -> Box<dyn Native> { Box::new(Linked(sdk::native::Native::new(plugin))) };
    let call = move |message: &[u8]| sdk::native::call(&plugin, message);
    Some(Module {
        id: id.to_owned(),
        manifest: toml::from_str(manifest).ok()?,
        code: Arc::new(Code::native(make, call)),
        listed: None,
    })
}

struct Linked(sdk::native::Native);

impl Native for Linked {
    fn start(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        self.0.start(message)
    }

    fn handle(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        self.0.handle(message)
    }

    fn logged(&mut self) -> Vec<(Level, String)> {
        let level = |level| match level {
            sdk::log::Level::Error => Level::Error,
            sdk::log::Level::Warn => Level::Warn,
            sdk::log::Level::Info => Level::Info,
        };
        self.0.logged().into_iter().map(|(of, line)| (level(of), line)).collect()
    }
}

/// A module in the person's own folder. It runs only after they have allowed it, which nothing asks
/// yet, so a build that people have doesn't look for one.
fn own(id: &str) -> Option<Module> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let bytes = std::fs::read(own_folder().join(format!("{id}.wasm"))).ok()?;
    let module = Code::new(&bytes).and_then(|code| Module::new(id, code));
    module.inspect_err(|error| tracing::warn!("{id}.wasm isn't loaded: {error}")).ok()
}

/// Those in the person's own folder, for their manifests.
pub(super) fn all_own() -> Vec<Module> {
    let files = std::fs::read_dir(own_folder()).into_iter().flatten().flatten();
    let files = files.map(|entry| entry.path());
    let modules = files.filter(|path| path.extension().is_some_and(|end| end == "wasm"));
    modules.filter_map(|path| own(&super::name_of(&path))).collect()
}

/// What every instance hears of this computer and this `kr`. `config` is from [`configs`].
pub fn host(config: BTreeMap<String, String>) -> api::Host {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    api::Host {
        os: super::here(),
        version: kr_hold::VERSION.to_owned(),
        root: text(&paths::root()),
        program: std::env::current_exe().map(|path| text(&path)).unwrap_or_default(),
        home: text(&paths::home()),
        uploads: text(&files_folder()),
        config,
        off: false,
    }
}

/// What a plugin's program serves on this computer: whatever this process and all below it listen
/// on.
pub fn serves(pid: u32) -> Option<Local> {
    let client = crate::web::to_program().ok()?;
    Some(Local::new(client, move |port| system::ports_of(pid).contains(&port)))
}
