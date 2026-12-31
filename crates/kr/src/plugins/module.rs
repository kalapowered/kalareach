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
use kr_engine::{Code, Level, Limits, Local, Native};
use kr_plugin_api::call::{Answer, Call};
use kr_plugin_api::manifest::{Allow, Manifest, SECTION};
use kr_plugin_api::stand_in::{Act, StandIn};
use kr_plugin_api::{self as api, INTERFACE, Process, Program, Role, Start, Want};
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
struct Loaded {
    modules: BTreeMap<String, Option<Arc<Module>>>,
    /// How often the list was read, so that nobody puts one of an older list here.
    lists: u64,
}

static LOADED: Mutex<Loaded> = Mutex::new(Loaded { modules: BTreeMap::new(), lists: 0 });

fn loaded() -> MutexGuard<'static, Loaded> {
    LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The most memory that a manifest can ask for, in megabytes.
const MEMORY: u32 = 256;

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

    /// Whether the signed list brought it, so that it is newer than this `kr`.
    pub fn is_newer(&self) -> bool {
        self.listed.is_some()
    }

    /// Whether these words behind its command only set something, so that the words that open a
    /// conversation can follow them. `wrapped`: they go to a program that starts this one.
    pub fn only_sets(&self, words: &[&str], wrapped: bool) -> bool {
        let words = words.iter().map(|word| (*word).to_owned()).collect();
        matches!(ask(&self.id, &Call::OnlySets { words, wrapped }), Some(Answer::Yes { yes: true }))
    }

    /// What an instance of it may use.
    pub fn limits(&self) -> Limits {
        let mut limits = Limits::default();
        if let Some(memory) = self.manifest.allow.memory {
            limits.memory = (memory.min(MEMORY) as usize) << 20;
        }
        limits
    }

    /// Has it do something: that of a shell answers a few questions, and any other starts in each of
    /// its roles, with nobody who does what it asks for. The error is for its author.
    pub fn works(&self) -> Result<(), String> {
        if let Some(shell) = &self.manifest.shell {
            if shell.kinds.is_empty() {
                return Err("it names no shell".to_owned());
            }
            return shell.kinds.iter().try_for_each(|kind| self.answers_as(&kind.name));
        }
        if self.code.only_answers() {
            return Err("it can't follow its program".to_owned());
        }
        let host = host(&self.id, configs(&self.manifest.allow, |_| None));
        let starts = |role| {
            let start = Start { host: host.clone(), role, can: Vec::new() };
            self.code.starts(&start, &self.limits()).map_err(|why| why.to_string())
        };
        let program = |stand_in| Program {
            session: "selftest".to_owned(),
            process: Process {
                pid: std::process::id(),
                started: 0,
                group: 0,
                name: self.id.clone(),
                path: String::new(),
                args: Vec::new(),
                folder: None,
                elsewhere: false,
                stand_in,
            },
            folder: String::new(),
            front: None,
            typed: None,
            saved: None,
            known: Vec::new(),
            waits: Vec::new(),
            drawn: false,
            away: false,
            parcel: None,
        };
        starts(Role::Program(program(false)))?;
        let Some(rules) = self.manifest.stand_in.as_ref().filter(|rules| !rules.only_env) else {
            return Ok(());
        };
        starts(Role::Program(program(true)))?;
        let about = StandIn {
            args: Vec::new(),
            folders: BTreeMap::new(),
            folder: String::new(),
            session: None,
            terminal: true,
            env: BTreeMap::new(),
            program: rules.command.clone(),
            real: rules.command.clone(),
            screen: String::new(),
            proxy: rules.proxy.then(|| "http://127.0.0.1:1".to_owned()),
            group: 0,
        };
        // Otherwise it would leave its program to itself every time.
        let wants = starts(Role::StandIn(about))?;
        let plain = matches!(wants.first(), Some(Want::StandIn(Act::Plain)));
        match plain || wants.iter().all(|want| matches!(want, Want::Unknown)) {
            true => Err("it doesn't stand in".to_owned()),
            false => Ok(()),
        }
    }

    fn answers_as(&self, shell: &str) -> Result<(), String> {
        let shell = || shell.to_owned();
        let line = || "cd 'a b' && echo $HOME".to_owned();
        let quoted = answer(self, &Call::Quote { shell: shell(), word: "it's in $HOME".into() })?;
        if quoted == Answer::Unknown {
            return Err("it writes no words".to_owned());
        }
        let (session, path, env) = ("selftest".to_owned(), shell(), BTreeMap::new());
        for call in [
            Call::Launch { os: super::here(), session, path, login: false, env },
            Call::Open { shell: shell(), text: line() },
            Call::Split { shell: shell(), line: line() },
            Call::Aliases { shell: shell(), printed: String::new(), history: line() },
        ] {
            answer(self, &call)?;
        }
        Ok(())
    }

    /// The same program as a file without code says it: what the rest of `kr` knows of it.
    pub fn plugin(&self) -> Plugin {
        // What it has to offer it says while it runs.
        let manifest = Manifest { buttons: Vec::new(), ..self.manifest.clone() };
        Plugin { id: self.id.clone(), manifest, own: false }
    }
}

/// The module of the plugin with this id, if it has one.
pub fn with_id(id: &str) -> Option<Arc<Module>> {
    let lists = {
        let loaded = loaded();
        if let Some(known) = loaded.modules.get(id) {
            return known.clone();
        }
        loaded.lists
    };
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
                super::read_again();
                return with_id(id);
            }
        },
        (None, None) => inside(id),
    };
    let mut loaded = loaded();
    if loaded.lists != lists {
        drop(loaded);
        return with_id(id);
    }
    loaded.modules.entry(id.to_owned()).or_insert(module.map(Arc::new)).clone()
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

/// This one can't go on. One that the list brought gives way to the one in this `kr`, for whatever
/// comes next.
pub fn went_wrong(module: &Module, why: &str) {
    if let Some(hash) = &module.listed {
        list::leave_out(&module.id, hash, why);
        super::read_again();
    }
}

/// The module that counts now for what this one follows, if that is another one.
pub fn instead_of(module: &Module) -> Option<Arc<Module>> {
    follows(&module.id).filter(|now| now.listed != module.listed)
}

/// This one failed on what somebody sent it, which can happen to any. One that the list brought gives
/// way the second time.
pub fn stumbled(module: &Module, why: &str) {
    if let Some(hash) = &module.listed
        && list::failed_again(&module.id, hash, why)
    {
        went_wrong(module, why);
    }
}

/// This one didn't do in time what it is there for. A busy computer can hold it up too, so one that the
/// list brought gives way only if that happens twice within a day.
pub fn stalled(module: &Module, why: &str) {
    if let Some(hash) = &module.listed
        && list::slow_again(&module.id, hash, why)
    {
        went_wrong(module, why);
    }
}

/// Asks the plugin with this id. What a newer one can't answer goes to the one in this `kr`. If that
/// one can, the newer one was at fault, and not the question.
pub fn ask(id: &str, call: &Call) -> Option<Answer> {
    let module = with_id(id)?;
    let why = match answer(&module, call) {
        Ok(answer) => return Some(answer),
        Err(why) => why,
    };
    tracing::warn!("the plugin {id} can't answer: {why}");
    module.listed.as_ref()?;
    let answer = answer(&inside(id)?, call).ok()?;
    went_wrong(&module, &why);
    Some(answer)
}

/// The same, but only from the one in this `kr`: for what then runs without the engine around it, such
/// as the lines in a shell's start file.
pub fn ask_inside(id: &str, call: &Call) -> Option<Answer> {
    let answer = match with_id(id).filter(|module| module.listed.is_none()) {
        Some(module) => answer(&module, call),
        None => answer(&inside(id)?, call),
    };
    answer.inspect_err(|why| tracing::warn!("the plugin {id} can't answer: {why}")).ok()
}

fn answer(module: &Module, call: &Call) -> Result<Answer, String> {
    let answer = module.code.ask(call, &[]).map_err(|why| why.to_string())?;
    call.takes(&answer).then_some(answer).ok_or_else(|| "it answers something else".to_owned())
}

/// The hash of the module of each plugin that has one, by its id. None in a build that has them
/// linked in.
pub fn hashes() -> BTreeMap<String, String> {
    let list = super::list();
    let listed = list.iter().flat_map(|list| list.modules.keys().map(String::as_str));
    let ids = kr_plugins::CODED.iter().copied().chain(listed);
    let hash = |id: &str| {
        // As it is on the disk now.
        let listed = list.as_ref().and_then(|list| list::bytes(&list.module(id)?.sha256).ok());
        Some(list::hash_of(&listed.or_else(|| bytes_inside(id))?))
    };
    ids.filter_map(|id| Some((id.to_owned(), hash(id)?))).collect()
}

/// Forgets those that this list doesn't have, or has in another form. `counts` makes it the one that
/// counts: nobody who sees it still gets a module of the one before.
pub(super) fn forget(list: Option<&List>, counts: impl FnOnce()) {
    let of_list = |id: &str| list.and_then(|list| Some(list.module(id)?.sha256.as_str()));
    let mut loaded = loaded();
    counts();
    loaded.lists += 1;
    loaded.modules.retain(|id, module| match module {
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

/// For a test of what the host does by itself: one that hears everything and wants nothing.
#[cfg(test)]
pub fn silent() -> Arc<Module> {
    struct Silent;
    impl Native for Silent {
        fn start(&mut self, _: &[u8]) -> Vec<Vec<u8>> {
            Vec::new()
        }

        fn handle(&mut self, _: &[u8]) -> Vec<Vec<u8>> {
            Vec::new()
        }

        fn logged(&mut self) -> Vec<(Level, String)> {
            Vec::new()
        }
    }
    let manifest = "version = 2\ninterface = 1\nname = 'Silent'\n[program]\ncommands = ['silent']";
    Arc::new(Module {
        id: "silent".to_owned(),
        manifest: toml::from_str(manifest).expect("a manifest"),
        code: Arc::new(Code::native(|| Box::new(Silent), |_| Vec::new())),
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
    cfg!(debug_assertions).then(|| read_own(id))?.ok()
}

fn read_own(id: &str) -> Result<Module, String> {
    if !cfg!(debug_assertions) {
        return Err("this kr runs only plugins that KalaReach has signed".to_owned());
    }
    let file = own_folder().join(format!("{id}.wasm"));
    let bytes = std::fs::read(file).map_err(|error| error.to_string())?;
    Module::new(id, whole(&bytes)?)
}

/// The code of a module that somebody made, looked through from end to end.
pub(super) fn whole(bytes: &[u8]) -> Result<Code, String> {
    if !bytes.starts_with(b"\0asm") {
        return Err("this isn't a WebAssembly file, or it is damaged".to_owned());
    }
    Code::new(bytes).map_err(|why| format!("KalaReach can't run this: {why}"))
}

/// The ids of those in the person's own folder.
fn ids_of_own() -> Vec<String> {
    let files = super::files_in(&own_folder(), "wasm").unwrap_or_default();
    files.iter().map(|file| super::name_of(file)).collect()
}

/// Those that run, for their manifests.
pub(super) fn all_own() -> Vec<Module> {
    ids_of_own().iter().filter_map(|id| own(id)).collect()
}

/// Which of them don't, and why.
pub(super) fn unread() -> Vec<(String, String)> {
    let why = |id: String| Some((format!("{id}.wasm"), read_own(&id).err()?));
    ids_of_own().into_iter().filter_map(why).collect()
}

/// What the plugin of this id keeps on this computer.
pub fn files(id: &str) -> PathBuf {
    paths::root().join("plugin-files").join(id)
}

/// What every instance hears of this computer and this `kr`. `config` is from [`configs`].
pub fn host(id: &str, config: BTreeMap<String, String>) -> api::Host {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    api::Host {
        os: super::here(),
        version: kr_hold::VERSION.to_owned(),
        root: text(&paths::root()),
        program: std::env::current_exe().map(|path| text(&path)).unwrap_or_default(),
        home: text(&paths::home()),
        uploads: text(&files_folder()),
        own: text(&files(id)),
        config,
        off: false,
    }
}

/// What a plugin's program serves on this computer: wherever this process or one below it answers.
/// `started` is of the process, as another one can have its number later.
pub fn serves(pid: u32, started: Option<u64>) -> Local {
    let is_its = move |at| system::answers_at(pid, at) && kr_hold::started(pid) == started;
    Local::new(|| crate::web::to_program().ok(), is_its)
}
