// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Plugins that are code: one WebAssembly module each, with its manifest inside.

use super::{Plugin, own_folder};
use kr_engine::Code;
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
    /// Reads and checks one. What is wrong with it is in the words for its author.
    pub fn new(id: &str, bytes: &[u8]) -> Result<Module, String> {
        let code = Code::new(bytes).map_err(|error| error.to_string())?;
        let manifest = code.section(SECTION).ok_or("it has no manifest in it")?;
        let manifest = str::from_utf8(manifest).map_err(|error| error.to_string())?;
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
        if cfg!(debug_assertions) { in_folder(&own_folder()) } else { Vec::new() }
    })
}

fn in_folder(folder: &Path) -> Vec<Arc<Module>> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let files = files.map(|entry| entry.path());
    let modules = files.filter(|path| path.extension().is_some_and(|end| end == "wasm"));
    let read = |path: std::path::PathBuf| {
        let bytes = std::fs::read(&path).ok()?;
        match Module::new(&super::name_of(&path), &bytes) {
            Ok(module) => Some(Arc::new(module)),
            Err(error) => {
                tracing::warn!("{} isn't loaded: {error}", path.display());
                None
            }
        }
    };
    modules.filter_map(read).collect()
}

/// The module of the plugin with this id, if it has one.
pub fn with_id(id: &str) -> Option<Arc<Module>> {
    all().iter().find(|module| module.id == id).cloned()
}
