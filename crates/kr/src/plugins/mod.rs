// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What KalaReach knows about programs, one plugin file each. The files come with `kr`, through
//! the crate `kr-plugins`, a signed list brings newer ones between releases, and a person's own files
//! in `~/.kalareach/plugins` win over both.
//!
//! - `file.rs`: reads and checks a plugin file. `kr_plugin_api::manifest` says what one holds.
//! - `old.rs`: version 1 of such a file, as people have written some.
//! - `known.rs`: which program runs, and what it does with the terminal.
//! - `args.rs`: what the arguments of a program mean.
//! - `keys.rs`: how it writes keys.
//! - `files.rs`: the files and variables that a program finds of ours.
//! - `list.rs`: the signed list.
//! - `module.rs`: the code of those that have some.

pub mod apps;
mod args;
mod file;
pub mod files;
mod keys;
mod known;
pub mod list;
pub mod module;
mod old;

pub use file::Plugin;
pub use keys::bytes as key_bytes;
#[cfg(target_os = "linux")]
pub use known::is_parent;
pub use known::{
    Script, around, called, command_name, drawn_by, for_shell, has_panes, hides_agent, in_package,
    is_pager, is_shell, leaves, led, led_to, named_after, named_after_agent, panes_of, runs_shell,
    script_of, shows, slow, started_as, stays, stop_key, waits,
};
#[cfg(unix)]
pub use known::{is_editor, is_picker};
pub use module::Module;

use crate::paths;
use kr_plugin_api::Os;
use kr_plugin_api::manifest::{Manifest, Program, StandInRules, Where};
use kr_plugins::MANIFESTS;
use list::List;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

/// A plugin file is a page of text.
const LARGEST_FILE: u64 = 64 * 1024;

/// In the order of the buttons.
pub type All = Arc<Vec<Arc<Plugin>>>;

#[derive(Clone)]
struct Loaded {
    all: All,
    /// The signed list that counts besides what is in this `kr`.
    list: Option<Arc<List>>,
}

static LOADED: RwLock<Option<Loaded>> = RwLock::new(None);
/// One reads them at a time, so that what was read last also counts.
static READS: Mutex<()> = Mutex::new(());

fn loaded() -> Loaded {
    let read = LOADED.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    read.unwrap_or_else(read_again)
}

fn read_again() -> Loaded {
    let _turn = READS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let list = list::in_use().map(Arc::new);
    let new = Loaded { all: Arc::new(load(list.as_deref())), list };
    module::forget(new.list.as_deref(), || {
        *LOADED.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(new.clone());
    });
    new
}

/// The plugins in use. They are read the first time and again by [`reload`].
pub fn all() -> All {
    loaded().all
}

/// Reads them again after something changed, see [`stamp`].
pub fn reload() -> All {
    list::pass_over_none();
    read_again().all
}

fn list() -> Option<Arc<List>> {
    loaded().list
}

/// Newer modules that gave way to those in this `kr`, and why.
pub fn left_out() -> Vec<String> {
    list().map(|list| list.left_out()).unwrap_or_default()
}

/// The plugin with this id.
pub fn with_id(id: &str) -> Option<Arc<Plugin>> {
    all().iter().find(|plugin| plugin.id == id).cloned()
}

/// The plugin for a program that runs under this name.
pub fn for_command(command: &str) -> Option<Arc<Plugin>> {
    let has = |one: &&Arc<Plugin>| one.program.commands.iter().any(|name| same(name, command));
    all().iter().find(has).cloned()
}

/// The commands that `kr` stands in front of on this system, to connect them.
pub fn stand_ins() -> Vec<String> {
    let rules = |one: &Arc<Plugin>| one.stand_in.clone();
    let here = |rules: &StandInRules| !rules.not_on.contains(&here());
    all().iter().filter_map(rules).filter(here).map(|rules| rules.command).collect()
}

/// For the shells' scripts: each command that some variables are hidden from, with these behind it
/// as `NAME=value`, and nothing for the value if one is taken away.
pub fn hides() -> Vec<String> {
    let (root, mut said) = (paths::root(), Vec::new());
    for plugin in all().iter().filter(|plugin| !plugin.session.hide.is_empty()) {
        let hidden = files::filled(&plugin.session.hide, &root);
        let hidden: Vec<_> =
            hidden.into_iter().map(|(name, value)| format!("{name}={value}")).collect();
        for command in &plugin.program.commands {
            said.push(command.clone());
            said.extend(hidden.iter().cloned());
        }
    }
    said
}

/// For the shells' scripts: how a window is told that is left alone. The few rules that a shell could
/// read as more than text stay with `kr`, which looks once more.
pub fn left_alone() -> Vec<String> {
    let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let value = |c: char| name(c) || " .,:/-".contains(c);
    let simple = |rule: &&String| {
        let (named, is) = rule.split_once('=').unwrap_or((rule, "-"));
        named.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && named.chars().all(name)
            && !is.is_empty()
            && is.strip_suffix('*').unwrap_or(is).chars().all(value)
    };
    all().iter().flat_map(|one| &one.program.inside).filter(simple).cloned().collect()
}

/// `kr <word>` runs this program with `kr` in its place.
pub fn stands_in(word: &str) -> bool {
    let is_it = |rules: &StandInRules| rules.command == word && !rules.only_env;
    all().iter().any(|one| one.stand_in.as_ref().is_some_and(is_it))
}

/// What this program gives a terminal of its own to, if it does.
pub fn terminal_of(name: &str) -> Option<Where> {
    for_command(name)?.program.gives_terminal
}

/// This system, as the files name it.
pub fn here() -> Os {
    if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Mac
    } else {
        Os::Linux
    }
}

/// Windows doesn't mind how a program's name is written.
fn same(one: &str, other: &str) -> bool {
    one == other || cfg!(windows) && one.eq_ignore_ascii_case(other)
}

/// Changes when the signed list has, or a person's own file, or this computer's channel, or when a
/// newer plugin came or gave way.
pub fn stamp() -> Vec<(PathBuf, Option<SystemTime>)> {
    let mut files = files_in(&own_folder(), "toml").unwrap_or_default();
    files.extend(list::places());
    let modified = |path: &PathBuf| std::fs::metadata(path).and_then(|found| found.modified()).ok();
    files.into_iter().map(|path| (path.clone(), modified(&path))).collect()
}

/// Where a person puts their own.
pub fn own_folder() -> PathBuf {
    paths::root().join("plugins")
}

/// How many plugins a folder has, and what is wrong in which file. One that is code is a module,
/// `<id>.wasm`, with its plugin file inside.
pub fn check(folder: &Path) -> std::io::Result<(usize, Vec<(String, String)>)> {
    let files = files_in(folder, "toml")?;
    let own = std::fs::canonicalize(own_folder()).ok() == std::fs::canonicalize(folder).ok();
    let files = files.iter().map(|path| (format!("{}.toml", name_of(path)), text_of(path)));
    let mut texts: Vec<_> = files.collect();
    for path in files_in(folder, "wasm")? {
        let (id, module) = (name_of(&path), std::fs::read(&path)?);
        let about = list::About::of(&id, &module);
        texts.push((format!("{id}.wasm"), about.map(|about| about.manifest)));
    }
    let count = texts.len();
    Ok((count, slips(texts.into_iter(), if own { file::read_own } else { file::read })))
}

/// Every slip in these files counts, each with the name of its file.
fn slips(
    files: impl Iterator<Item = (String, Result<String, String>)>,
    read_one: fn(&str, &str) -> Result<Plugin, String>,
) -> Vec<(String, String)> {
    let mut wrong = Vec::new();
    let coded = coded(&shipped());
    // Which file names each command.
    let mut taken: BTreeMap<String, String> = BTreeMap::new();
    for (file, text) in files {
        let id = file.rsplit_once('.').map_or(&*file, |(id, _)| id);
        let checked = text.and_then(|text| {
            let plugin = read_one(id, &text)?;
            let odd = file::unknown(&text);
            if !odd.is_empty() {
                return Err(format!("nothing reads {}", odd.join(", ")));
            }
            Ok(plugin)
        });
        let plugin = match checked {
            Ok(plugin) => plugin,
            Err(error) => {
                wrong.push((file, error));
                continue;
            }
        };
        if coded.values().any(|owner| owner == id) && !plugin.buttons.is_empty() {
            wrong.push((file.clone(), format!("KalaReach makes the buttons of {id} itself")));
        }
        for command in &plugin.program.commands {
            if let Some(owner) = coded.get(command).filter(|owner| *owner != id) {
                wrong.push((file.clone(), theirs(command, owner)));
            } else if let Some(other) = taken.insert(command.clone(), file.clone())
                && other != file
            {
                wrong.push((file.clone(), format!("{command} is in {other} already")));
            }
        }
    }
    wrong
}

/// Why another file can't have this command.
fn theirs(command: &str, owner: &str) -> String {
    format!(
        "{command} has a plugin already. Name the file {owner}.toml to change its name or its \
         Start button"
    )
}

fn name_of(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn files_in(folder: &Path, ending: &str) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|end| end == ending))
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

fn load(list: Option<&List>) -> Vec<Arc<Plugin>> {
    let mut all = shipped();
    // The newer list changes and adds. What it leaves out, or writes in a way that this `kr` can't
    // read, stays as it came with `kr`. So does a plugin with code whose module this `kr` can't take.
    if let Some(list) = list {
        let files = list.plugins.iter();
        let read =
            read(files.filter_map(|(name, text)| Some((name.strip_suffix(".toml")?, &**text))));
        let fits =
            |(id, one): &(String, Plugin)| one.interface.is_none() || list.module(id).is_some();
        let newer = read.into_iter().filter(fits).map(|(id, one)| (id, over(&all, one)));
        let newer: Vec<_> = newer.collect();
        all.extend(newer);
    }
    for module in module::all_own() {
        all.insert(module.id.clone(), module.plugin());
    }
    let own = own().into_iter();
    let own = own.filter_map(|(_, read)| Some(own_over(&all, over(&all, read.ok()?))));
    let own: BTreeMap<_, _> = own.map(|one| (one.id.clone(), one)).collect();
    let coded = coded(&all);
    // A command that the person's own file names is that file's, whatever it is called.
    let theirs: BTreeSet<String> =
        own.values().flat_map(|plugin| plugin.program.commands.iter().cloned()).collect();
    for plugin in all.values_mut() {
        plugin.program.commands.retain(|command| !theirs.iter().any(|one| same(one, command)));
    }
    all.extend(own);
    // Without its commands, a session of a program that has code would lose what that code does.
    for plugin in all.values_mut() {
        let id = plugin.id.clone();
        let others =
            |command: &String| coded.iter().any(|(one, owner)| *owner != id && same(one, command));
        plugin.program.commands.retain(|command| !others(command));
        for (command, _) in coded.iter().filter(|(_, owner)| **owner == id) {
            if !plugin.program.commands.contains(command) {
                plugin.program.commands.push(command.clone());
            }
        }
    }
    // One whose every command another file has taken has no program left.
    let left = all.into_values().filter(|plugin| {
        let program = &plugin.program;
        let around = !program.inside.is_empty() || !program.parents.is_empty();
        !program.commands.is_empty() || around || plugin.shell.is_some()
    });
    let mut all: Vec<Arc<Plugin>> = left.map(Arc::new).collect();
    all.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
    all
}

/// The person's own files, by id.
fn own() -> Vec<(String, Result<Plugin, String>)> {
    let files = files_in(&own_folder(), "toml").unwrap_or_default();
    let read = |path: &PathBuf| {
        let id = name_of(path);
        let plugin = text_of(path).and_then(|text| file::read_own(&id, &text));
        (id, plugin)
    };
    files.iter().map(read).collect()
}

/// Which of the person's own files aren't used, and why.
pub fn unread() -> Vec<(String, String)> {
    let coded = coded(&shipped());
    let why = |(id, read): (String, Result<Plugin, String>)| {
        let taken = |command: &String| {
            coded.get(command).filter(|owner| **owner != id).map(|owner| theirs(command, owner))
        };
        let why = match &read {
            Ok(plugin) => plugin.program.commands.iter().find_map(taken)?,
            Err(why) => why.clone(),
        };
        Some((format!("{id}.toml"), why))
    };
    own().into_iter().filter_map(why).chain(module::unread()).collect()
}

/// The commands of the programs that have code of their own, each with the id of its file.
fn coded(all: &BTreeMap<String, Plugin>) -> BTreeMap<String, String> {
    let with = all.values().filter(|plugin| plugin.interface.is_some());
    with.flat_map(|plugin| {
        plugin.program.commands.iter().map(|command| (command.clone(), plugin.id.clone()))
    })
    .collect()
}

/// A newer file, together with what it leaves as it was. One for a program that has code changes
/// only how that is offered. One of version 1 can't say what kind of program it is for, so that
/// stays as the shipped file for the same program says it.
fn over(shipped: &BTreeMap<String, Plugin>, new: Plugin) -> Plugin {
    let commands = new.program.commands.clone();
    let same_program = |one: &&Plugin| {
        one.program.commands.iter().any(|name| commands.iter().any(|command| same(name, command)))
    };
    let of_its_id = shipped.get(&new.id);
    let Some(before) = of_its_id.or_else(|| shipped.values().find(same_program)) else {
        return new;
    };
    let same_file = of_its_id.is_some();
    let coded = before.interface.is_some();
    let Plugin { id, manifest: mut new, own } = new;
    if new.interface.is_some() {
        return Plugin { id, manifest: new, own };
    }
    if coded && same_file {
        // With other commands its code would follow another program. It is found as before, so it
        // counts as ours.
        let Manifest { name, icon, order, start, .. } = new;
        let manifest = Manifest { name, icon, order, start, ..before.manifest.clone() };
        return Plugin { id, manifest, own: false };
    }
    if own && same_file && !same_program(&before) {
        // It is for another program, which has the name of our file. Ours stays beside it.
        return over(shipped, Plugin { id: format!("own-{id}"), manifest: new, own });
    }
    let careful = |program: &mut Program| {
        let all = shipped.values().filter(same_program).filter(|_| own);
        all.for_each(|before| stays_careful(program, &before.program));
    };
    if new.version > 1 {
        careful(&mut new.program);
        return Plugin { id, manifest: new, own };
    }
    // Nothing of a program that has code is another file's.
    if coded {
        return Plugin { id, manifest: new, own };
    }
    let mut merged = match same_file {
        true => before.manifest.clone(),
        false => Manifest {
            program: kind_only(before.program.clone()),
            screen: before.screen.clone(),
            ..new.clone()
        },
    };
    (merged.name, merged.icon, merged.order) = (new.name, new.icon, new.order);
    (merged.start, merged.program.commands) = (new.start, new.program.commands);
    (merged.version, merged.interface) = (new.version, None);
    merged.buttons = new.buttons;
    (merged.program.agent, merged.program.stays) = (new.program.agent, new.program.stays);
    let screen = &mut merged.screen;
    (screen.text, screen.edits) = (new.screen.text, new.screen.edits);
    screen.cursor = new.screen.cursor;
    screen.quit = new.screen.quit.or(screen.quit.take());
    careful(&mut merged.program);
    Plugin { id, manifest: merged, own }
}

/// What kind of program this is, without where it is and what else it is called.
fn kind_only(program: Program) -> Program {
    Program {
        packages: Vec::new(),
        called: Vec::new(),
        folders: Vec::new(),
        skip: Vec::new(),
        inside: Vec::new(),
        parents: Vec::new(),
        checkouts: Vec::new(),
        ..program
    }
}

/// A person's own file for `sudo` that says nothing of passwords, or of the command behind it, leaves
/// that as it was: what a phone sends must not become the answer to such a question.
fn stays_careful(new: &mut Program, before: &Program) {
    new.asks_password |= before.asks_password;
    new.as_somebody |= before.as_somebody;
    new.panes |= before.panes;
    new.gives_terminal = new.gives_terminal.or(before.gives_terminal);
    if before.leads && !new.leads {
        new.leads = true;
        new.takes_value.extend(before.takes_value.iter().cloned());
        new.shows = new.shows.take().or_else(|| before.shows.clone());
        new.waits = new.waits.take().or_else(|| before.waits.clone());
    }
}

/// The plugins as they came with this `kr`, whatever the signed list and a person's own files say.
fn shipped() -> BTreeMap<String, Plugin> {
    read(MANIFESTS.iter().copied())
}

/// What a person's own file can't say stays as the file of the same program that came with `kr` says
/// it.
fn own_over(shipped: &BTreeMap<String, Plugin>, own: Plugin) -> Plugin {
    let Some(before) = shipped.get(&own.id) else { return own };
    let Plugin { id, manifest: own, .. } = own;
    let program = Program {
        checkouts: before.program.checkouts.clone(),
        inside: before.program.inside.clone(),
        parents: before.program.parents.clone(),
        ..own.program
    };
    let manifest = Manifest {
        version: own.version,
        name: own.name,
        icon: own.icon,
        order: own.order,
        program,
        start: own.start,
        buttons: own.buttons,
        screen: own.screen,
        ..before.manifest.clone()
    };
    // The names that a program with code is known by are ours.
    Plugin { id, manifest, own: before.interface.is_none() }
}

/// The plugins of some files, those that can be read, by id.
fn read<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> BTreeMap<String, Plugin> {
    files.filter_map(|(id, text)| Some((id.to_owned(), file::read(id, text).ok()?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every file that comes with kr, checked strictly: a slip in one must not reach a machine.
    #[test]
    fn every_file_that_comes_with_kr_reads() {
        assert!(!MANIFESTS.is_empty());
        let file = |(id, text): &(&str, &str)| (format!("{id}.toml"), Ok((*text).to_owned()));
        let texts = MANIFESTS.iter().map(file);
        assert_eq!(slips(texts, file::read), Vec::new());
    }

    // The shells' scripts know one list of variables for all programs. One that hides others needs a
    // list of its own in those scripts first.
    #[test]
    fn programs_that_hide_variables_hide_the_same_ones() {
        let shipped = read(MANIFESTS.iter().copied());
        let hides = shipped.values().map(|one| &one.session.hide).filter(|hide| !hide.is_empty());
        let hides: Vec<_> = hides.collect();
        assert!(hides.len() > 1 && hides.windows(2).all(|two| two[0] == two[1]));
    }

    #[test]
    fn a_person_s_own_file_changes_only_what_it_may() {
        let shipped = read(MANIFESTS.iter().copied());
        let own = |id: &str, text: &str| over(&shipped, file::read_own(id, text).unwrap());
        // Nothing of Claude Code is another file's, also where it names the command.
        let a = own("a", "version = 1\nname = 'A'\ncommands = ['claude', 'x']\n");
        assert!(a.program.packages.is_empty() && !a.program.agent && a.stand_in.is_none());
        assert_eq!(a.session.hide, BTreeMap::new());
        let claude = own("claude", "version = 1\nname = 'C'\ncommands = ['claude', 'sudo']\n");
        assert_eq!(
            (claude.name.as_str(), &claude.program.commands[..]),
            ("C", &["claude".into()][..])
        );
        assert!(!claude.program.packages.is_empty() && !claude.own);
        // What `sudo` asks for stays a password, in whatever words it is described.
        let sudo = own("s", "version = 2\nname = 'S'\n[program]\ncommands = ['sudo']\n");
        assert!(sudo.program.asks_password && sudo.program.leads && sudo.program.shows.is_some());
        // Also where our file has that id and is to be for something else, or two of ours are one.
        let other = own("sudo", "version = 2\nname = 'S'\n[program]\ncommands = ['x']\n");
        assert!(other.id != "sudo" && !other.program.asks_password);
        let both = own("d", "version = 2\nname = 'D'\n[program]\ncommands = ['doas', 'sudo']\n");
        assert_eq!(both.program.gives_terminal, Some(Where::Here));
        let tmux = own("tmux", "version = 2\nname = 'T'\n[program]\ncommands = ['tmux']\n");
        assert!(tmux.program.panes);
        let top = own("t", "version = 1\nname = 'T'\ncommands = ['top']\n");
        assert_eq!(top.screen.quit.as_deref(), Some("q"));
    }

    #[test]
    fn other_buttons_of_a_persons_own_leave_the_rest_of_a_program_alone() {
        let shipped = read(MANIFESTS.iter().copied());
        let text = "version = 2\nname = 'Mine'\n[program]\ncommands = ['tmux']";
        let own = file::read_own("tmux", text).unwrap();
        let both = own_over(&shipped, over(&shipped, own));
        assert_eq!((&*both.name, both.buttons.len()), ("Mine", 0));
        assert_eq!(both.program.inside, shipped["tmux"].program.inside);
    }
}
