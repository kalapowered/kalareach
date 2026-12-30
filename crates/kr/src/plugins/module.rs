// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Plugins that are code: one WebAssembly module each, with its manifest inside.

use super::{Plugin, embedded, own_folder};
use crate::system;
use kr_engine::{Code, Local};
use kr_plugin_api::manifest::{Manifest, SECTION};
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub struct Module {
    /// The name of its file: "claude".
    pub id: String,
    pub manifest: Manifest,
    pub code: Arc<Code>,
}

/// Those that this `kr` runs. An instance keeps the one that it began with.
static LOADED: OnceLock<Vec<Arc<Module>>> = OnceLock::new();

impl Module {
    /// Reads what its code brings with it. What is wrong is in the words for its author.
    pub fn new(id: &str, code: Code) -> Result<Module, String> {
        let manifest = code.section(SECTION).ok_or("it has no manifest in it")?;
        let manifest = str::from_utf8(manifest).map_err(|error| error.to_string())?.to_owned();
        Module::with(id, &manifest, code)
    }

    fn with(id: &str, manifest: &str, code: Code) -> Result<Module, String> {
        let manifest: Manifest = toml::from_str(manifest).map_err(|error| error.to_string())?;
        if manifest.interface.is_none_or(|interface| interface > kr_plugin_api::INTERFACE) {
            return Err("it is for a newer KalaReach".to_owned());
        }
        Ok(Module { id: id.to_owned(), manifest, code: Arc::new(code) })
    }

    /// "Claude Code"
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn is_agent(&self) -> bool {
        self.manifest.program.agent
    }

    /// The same program as a file without code says it: what the rest of `kr` knows of it.
    pub fn plugin(&self) -> Plugin {
        // What it has to offer it says while it runs.
        let manifest = Manifest { buttons: Vec::new(), ..self.manifest.clone() };
        Plugin { id: self.id.clone(), manifest }
    }
}

pub fn all() -> &'static [Arc<Module>] {
    LOADED.get_or_init(|| {
        // A person's own code runs only after they have allowed it, which nothing asks yet.
        let own = if cfg!(debug_assertions) { in_folder(&own_folder()) } else { Vec::new() };
        let own = own.into_iter().map(|(id, bytes)| {
            let module = Code::new(&bytes).and_then(|code| Module::new(&id, code));
            (id, module)
        });
        let ours = embedded::all().map(|one| {
            let module = one.code.and_then(|code| Module::with(one.id, one.manifest, code));
            (one.id.to_owned(), module)
        });
        let loaded = |(id, module): (String, Result<Module, String>)| {
            module.inspect_err(|error| tracing::warn!("{id}.wasm isn't loaded: {error}")).ok()
        };
        own.chain(ours).filter_map(loaded).map(Arc::new).collect()
    })
}

/// The ids and the bytes of the modules there.
fn in_folder(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let files = files.map(|entry| entry.path());
    let modules = files.filter(|path| path.extension().is_some_and(|end| end == "wasm"));
    modules.filter_map(|path| Some((super::name_of(&path), std::fs::read(&path).ok()?))).collect()
}

/// The module of the plugin with this id, if it has one.
pub fn with_id(id: &str) -> Option<Arc<Module>> {
    all().iter().find(|module| module.id == id).cloned()
}

/// The same, if an instance of it follows its program. A shell's only answers questions.
pub fn follows(id: &str) -> Option<Arc<Module>> {
    with_id(id).filter(|module| module.manifest.shell.is_none())
}

/// What a plugin's program serves on this computer: whatever this process and all below it listen
/// on.
pub fn serves(pid: u32) -> Option<Local> {
    let client = crate::web::to_program().ok()?;
    Some(Local::new(client, move |port| system::ports_of(pid).contains(&port)))
}
