// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What KalaReach knows about programs, one plugin file each. The files come with `kr`
//! (`crates/kr/plugins`, a copy of the plugins repository), a signed list brings newer ones
//! between releases, and a person's own files in `~/.kalareach/plugins` win over both.
//!
//! - `file.rs`: what a plugin file says.
//! - `keys.rs`: how it writes keys.
//! - `list.rs`: the signed list.
//! - `module.rs`: the plugins that are code.

mod file;
mod keys;
pub mod list;
pub mod module;

pub use file::{Plugin, Submit};
pub use keys::bytes as key_bytes;
pub use module::Module;

use crate::{paths, update};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

// `EMBEDDED` and `SERIAL`, from `build.rs`.
include!(concat!(env!("OUT_DIR"), "/plugins.rs"));

/// The agents that KalaReach follows by itself. A command of theirs is theirs in every file.
const AGENTS: [&str; 3] = ["claude", "codex", "opencode"];
/// Those whose buttons are built into `kr`, which a file can't add to.
const OWN_BUTTONS: [&str; 4] = ["claude", "codex", "opencode", "nano"];
/// A plugin file is a page of text.
const LARGEST_FILE: u64 = 64 * 1024;

/// In the order of the buttons.
pub type All = Arc<Vec<Arc<Plugin>>>;

static LOADED: RwLock<Option<All>> = RwLock::new(None);

/// The plugins in use. They are read the first time and again by [`reload`].
pub fn all() -> All {
    let read = LOADED.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    read.unwrap_or_else(reload)
}

/// Reads them again.
pub fn reload() -> All {
    let all = Arc::new(load());
    *LOADED.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(all.clone());
    all
}

/// The plugin with this id.
pub fn with_id(id: &str) -> Option<Arc<Plugin>> {
    all().iter().find(|plugin| plugin.id == id).cloned()
}

/// The plugin for a program that runs under this name.
pub fn for_command(command: &str) -> Option<Arc<Plugin>> {
    all().iter().find(|plugin| plugin.commands.iter().any(|one| same(one, command))).cloned()
}

/// Windows doesn't mind how a program's name is written.
fn same(one: &str, other: &str) -> bool {
    one == other || cfg!(windows) && one.eq_ignore_ascii_case(other)
}

/// Changes when the signed list or a person's own file has.
pub fn stamp() -> Vec<(PathBuf, Option<SystemTime>)> {
    let mut files = toml_files(&own_folder()).unwrap_or_default();
    files.push(list::file());
    let modified = |path: &PathBuf| std::fs::metadata(path).and_then(|found| found.modified()).ok();
    files.into_iter().map(|path| (path.clone(), modified(&path))).collect()
}

/// Where a person puts their own.
pub fn own_folder() -> PathBuf {
    paths::root().join("plugins")
}

/// What is wrong in a folder of plugins, where every slip counts, and how many files it has.
pub fn check(folder: &Path) -> std::io::Result<(usize, Vec<(PathBuf, String)>)> {
    let files = toml_files(folder)?;
    let mut wrong = Vec::new();
    // Which file names each command.
    let mut taken: BTreeMap<String, String> = BTreeMap::new();
    for path in &files {
        let id = name_of(path);
        let checked = text_of(path).and_then(|text| {
            let plugin = file::read(&id, &text)?;
            let odd = file::unknown(&text);
            if !odd.is_empty() {
                return Err(format!("nothing reads {}", odd.join(", ")));
            }
            Ok(plugin)
        });
        let plugin = match checked {
            Ok(plugin) => plugin,
            Err(error) => {
                wrong.push((path.clone(), error));
                continue;
            }
        };
        if OWN_BUTTONS.contains(&id.as_str()) && !plugin.buttons.is_empty() {
            wrong.push((path.clone(), format!("KalaReach makes the buttons of {id} itself")));
        }
        for command in plugin.commands {
            if AGENTS.contains(&command.as_str()) && command != id {
                let error = format!("{command} belongs in {command}.toml");
                wrong.push((path.clone(), error));
            } else if let Some(other) = taken.insert(command.clone(), id.clone())
                && other != id
            {
                wrong.push((path.clone(), format!("{command} is in {other}.toml already")));
            }
        }
    }
    Ok((files.len(), wrong))
}

fn name_of(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn toml_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|end| end == "toml"))
        .collect();
    files.sort();
    Ok(files)
}

/// What a file says. Only a small, ordinary file is opened: reading a pipe would never end.
fn text_of(path: &Path) -> Result<String, String> {
    let couldnt = |error: std::io::Error| format!("it can't be read: {error}");
    let found = std::fs::metadata(path).map_err(couldnt)?;
    if !found.is_file() {
        return Err("it isn't a file".into());
    }
    if found.len() > LARGEST_FILE {
        return Err("it is larger than 64 KiB".into());
    }
    std::fs::read_to_string(path).map_err(couldnt)
}

fn load() -> Vec<Arc<Plugin>> {
    let mut all = read(EMBEDDED.iter().copied());
    // A newer list changes and adds. What it leaves out, or writes in a way that this `kr` can't
    // read, stays as it came with `kr`. A list of the other channel no longer counts.
    let channel = update::state::load().channel();
    let newer = |list: &list::List| list.serial > SERIAL && list.channel == channel;
    if let Some(list) = list::stored().filter(newer) {
        all.extend(read(list.plugins.iter().map(|(name, text)| (&**name, &**text))));
    }
    for module in module::all() {
        all.insert(module.id.clone(), module.plugin());
    }
    let own: Vec<(String, String)> = toml_files(&own_folder())
        .unwrap_or_default()
        .iter()
        .filter_map(|path| Some((format!("{}.toml", name_of(path)), text_of(path).ok()?)))
        .collect();
    let own = read(own.iter().map(|(name, text)| (&**name, &**text)));
    // A command that the person's own file names is that file's, whatever it is called.
    let theirs: BTreeSet<String> =
        own.values().flat_map(|plugin| plugin.commands.iter().cloned()).collect();
    for plugin in all.values_mut() {
        plugin.commands.retain(|command| !theirs.iter().any(|one| same(one, command)));
    }
    all.extend(own);
    // Without its command, or if it didn't stay, an agent's session would lose its Conversation.
    for plugin in all.values_mut() {
        let id = plugin.id.clone();
        let other = |command: &str| AGENTS.iter().any(|agent| *agent != id && same(command, agent));
        plugin.commands.retain(|command| !other(command));
        if AGENTS.contains(&id.as_str()) {
            (plugin.agent, plugin.stays) = (true, true);
            if !plugin.commands.contains(&id) {
                plugin.commands.push(id);
            }
        }
    }
    // One whose every command another file has taken has no program left.
    let left = all.into_values().filter(|plugin| !plugin.commands.is_empty());
    let mut all: Vec<Arc<Plugin>> = left.map(Arc::new).collect();
    all.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
    all
}

/// The plugins of some files, those that can be read, by id.
fn read<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> BTreeMap<String, Plugin> {
    files
        .filter_map(|(name, text)| {
            let id = name.strip_suffix(".toml")?;
            Some((id.to_owned(), file::read(id, text).ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every file that comes with kr, checked strictly: a slip in one must not reach a machine.
    #[test]
    fn every_file_that_comes_with_kr_reads() {
        assert!(SERIAL > 0 && !EMBEDDED.is_empty());
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins");
        let (count, wrong) = check(&folder).unwrap();
        assert_eq!((count, wrong), (EMBEDDED.len(), Vec::new()));
    }
}
