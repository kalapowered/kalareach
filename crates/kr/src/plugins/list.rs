// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The signed list of plugins, which brings new and changed ones between releases. Like the list
//! of versions, its first line holds signatures of the release keys and the rest is JSON. It is
//! the whole set, never a change to one, and its number only grows. A program that it leaves out
//! stays as it came with `kr`.
//!
//! It is `plugins/<channel>.list` on the server. Versions from before plugins were code ask for
//! `<channel>.plugins`, which isn't there: they couldn't make sense of these files.
//!
//! A plugin that is code has its module beside the list. Every computer gets all that it doesn't have
//! yet, whatever is installed there: otherwise the server would learn what somebody uses.
//!
//! They lie in `~/.kalareach/modules`, by their hashes. What a version of `kr` found out about one is
//! in a file of its own beside it, `<hash>.<version>.<note>`: so no process writes over the note of
//! another one, and the next version finds out for itself.

use super::file::is_id;
use crate::update::{VERSION, fetch as download, manifest, versions};
use crate::{paths, system, update};
use anyhow::{Context, anyhow, ensure};
use data_encoding::HEXLOWER;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use kr_engine::Code;
use kr_plugin_api::INTERFACE;
use kr_plugin_api::manifest::SECTION;
use kr_plugins::SERIAL;
use ring::digest::{Context as Hash, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use toml::{Table, Value};

#[derive(Debug, Serialize, Deserialize)]
pub struct List {
    /// "stable" or "test".
    pub channel: String,
    /// Higher is newer. The plugins that come with `kr` have one too.
    pub serial: u64,
    /// The files by their path, such as "nano.toml". That of a plugin with code is in its module too.
    pub plugins: BTreeMap<String, String>,
    /// The plugins that are code, by id.
    pub modules: BTreeMap<String, Listed>,
}

/// A module on the list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Listed {
    /// Of a module, not of the file that is fetched. It is the name of its file here.
    pub sha256: String,
    /// What it needs of a `kr`. One that is for a newer `kr` waits for that.
    pub interface: u32,
    /// The hash of the files that it brings, such as the scripts of a shell, and of what its manifest
    /// says of them and of the shell. Those run without the engine around them, so they come only
    /// with `kr`: one with other ones waits for the next `kr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
    /// Compressed, below the downloads address.
    pub path: String,
    pub size: u64,
    pub unpacked: u64,
}

/// Text files of a few kilobytes each.
const LARGEST: usize = 1 << 20;
/// A module has some hundred kilobytes.
const LARGEST_MODULE: u64 = 16 << 20;
/// For each file.
const LONGEST: Duration = Duration::from_secs(60);

impl List {
    /// The module of this plugin, if there is one for this `kr` that is newer than its own.
    pub fn module(&self, id: &str) -> Option<&Listed> {
        self.modules.get(id).filter(|listed| suits(id, listed) && counts(&listed.sha256))
    }

    /// Those of its modules that gave way, and why.
    pub fn left_out(&self) -> Vec<String> {
        let why = |listed: &Listed| std::fs::read_to_string(note(&listed.sha256, LEFT_OUT)).ok();
        self.modules.values().filter_map(why).collect()
    }
}

/// Whether it fits this `kr`, by what the list says of it.
fn suits(id: &str, listed: &Listed) -> bool {
    listed.interface <= INTERFACE && has_our_files(id, listed.files.as_ref())
}

/// Whether this is the hash of what this `kr` has of a plugin outside of the engine.
pub fn has_our_files(id: &str, files: Option<&String>) -> bool {
    let ours = kr_plugins::MANIFESTS.iter().find(|(own, _)| *own == id);
    let ours = ours
        .and_then(|(_, manifest)| hash_of_files(kr_plugins::files(id).iter().copied(), manifest));
    files == ours.as_ref()
}

/// The list that was fetched last from this channel, if it is still ours.
fn stored(channel: &str) -> Option<List> {
    let bytes = read(&file(channel), LARGEST as u64).ok()?;
    open(&bytes, &kr_brand::RELEASE_KEYS).ok()
}

/// The list that this `kr` goes by: one that is newer than itself, from the channel that this
/// computer is on now.
pub fn in_use() -> Option<List> {
    let channel = update::state::load().channel();
    stored(channel).filter(|list| is_newer(list.serial) && list.channel == channel)
}

/// Than this `kr`. One that somebody built has no number and takes nothing from the list: whoever
/// changes a plugin wants to see that one.
fn is_newer(serial: u64) -> bool {
    SERIAL.is_some_and(|here| serial > here)
}

/// Where a channel's list is kept, as it came. Each has its own, so that an old one can't come back
/// after somebody went to the other channel and returned.
pub fn file(channel: &str) -> PathBuf {
    paths::root().join(format!("{channel}.plugins"))
}

/// What changes when the list or a module does, or what this `kr` thinks of one.
pub fn places() -> [PathBuf; 2] {
    [file(update::state::load().channel()), folder()]
}

fn open(bytes: &[u8], keys: &[&str]) -> anyhow::Result<List> {
    let body = manifest::signed(bytes, keys)?;
    serde_json::from_slice(body).context("this is no list of plugins")
}

/// A file of ours is an ordinary one and not larger than this.
fn read(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    let found = std::fs::metadata(path)?;
    if !found.is_file() || found.len() > most {
        return Err(io::Error::other("it is no file of KalaReach"));
    }
    std::fs::read(path)
}

/// Gets the channel's list and what it names, and keeps it if it is newer than what is here. Only
/// under the lock of the updates.
pub async fn fetch(client: &reqwest::Client, channel: &str) -> anyhow::Result<()> {
    let get = async |path: &str, most: usize| {
        let url = format!("{}/{path}", download::downloads());
        tokio::time::timeout(LONGEST, download::small(client, &url, most))
            .await
            .context("The download server takes too long to answer.")?
    };
    let Some(bytes) = get(&format!("plugins/{channel}.list"), LARGEST).await? else {
        return Ok(());
    };
    let list =
        open(&bytes, &kr_brand::RELEASE_KEYS).context("The list of plugins can't be trusted")?;
    ensure!(list.channel == channel, "The list of plugins is for another channel.");
    ensure!(!list.plugins.is_empty(), "The list of plugins is empty.");
    // An old list that is served again changes nothing, and nor does another one with the same number.
    let stored = stored(channel).map_or(0, |stored| stored.serial);
    let same = || read(&file(channel), LARGEST as u64).is_ok_and(|here| here == bytes);
    if list.serial < stored || !is_newer(list.serial) || list.serial == stored && !same() {
        return Ok(());
    }
    // Also if it is the one that is here: a module may have gone since.
    bring(&list, get).await?;
    if list.serial > stored {
        system::write_whole(&file(channel), &bytes).map_err(download::disk)?;
    }
    tidy(&list);
    Ok(())
}

/// Gets the modules that aren't here yet. All of them are here before the list counts, so a failure
/// leaves everything as it was.
async fn bring(
    list: &List,
    get: impl AsyncFn(&str, usize) -> anyhow::Result<Option<Vec<u8>>>,
) -> anyhow::Result<()> {
    ensure!(is_plain(list), "The list of plugins names an odd file.");
    for (id, listed) in &list.modules {
        let hash = &listed.sha256;
        // One that didn't change since this `kr` was made is in it.
        if !suits(id, listed) || note(hash, LEFT_OUT).exists() || is_inside(id, hash) {
            continue;
        }
        let module = match bytes(hash) {
            Ok(module) => module,
            Err(_) => {
                let packed = get(&listed.path, listed.size as usize).await?;
                let packed = packed.context("A plugin is missing on the download server.")?;
                let module = unpack(&packed, listed)?;
                std::fs::create_dir_all(folder()).map_err(download::disk)?;
                system::make_private(&folder())?;
                system::write_whole(&path(hash), &module).map_err(download::disk)?;
                module
            }
        };
        look_through(list, id, listed, &module)?;
    }
    Ok(())
}

/// Whether every computer can take what it says of its modules. Their hashes become names of files.
fn is_plain(list: &List) -> bool {
    list.modules.iter().all(|(id, listed)| {
        let hash = &listed.sha256;
        is_id(id)
            && hash.len() == 64
            && HEXLOWER.decode(hash.as_bytes()).is_ok()
            && manifest::is_plain_path(&listed.path)
            && listed.size.max(listed.unpacked) <= LARGEST_MODULE
    })
}

fn is_inside(id: &str, hash: &str) -> bool {
    super::module::bytes_inside(id).is_some_and(|inside| hash_of(&inside) == hash)
}

/// Each version of `kr` looks once through all of a module, which nothing does later. It is what was
/// signed. If this `kr` can't run it all the same, the one that it has stays.
fn look_through(list: &List, id: &str, listed: &Listed, module: &[u8]) -> anyhow::Result<()> {
    let hash = &listed.sha256;
    let text = list.plugins.get(&format!("{id}.toml"));
    // Another list can say something else of the same module, and that has to fit too.
    let said = hash_of(json!([id, listed, text]).to_string().as_bytes());
    if std::fs::read_to_string(note(hash, SOUND)).is_ok_and(|before| before == said) {
        return Ok(());
    }
    match check(id, listed, module, text) {
        Ok(()) => std::fs::write(note(hash, SOUND), said).map_err(download::disk)?,
        Err(why) => leave_out(id, hash, &why),
    }
    Ok(())
}

/// The same for modules that another version of `kr` brought. For the main process, which has the time.
pub fn look_through_stored() {
    let Some(list) = in_use().filter(is_plain) else { return };
    for (id, listed) in &list.modules {
        if suits(id, listed)
            && !note(&listed.sha256, LEFT_OUT).exists()
            && let Ok(module) = bytes(&listed.sha256)
            && let Err(error) = look_through(&list, id, listed, &module)
        {
            tracing::warn!("the newer plugin {id} has to wait: {error}");
        }
    }
}

fn unpack(packed: &[u8], listed: &Listed) -> anyhow::Result<Vec<u8>> {
    let mut module = Vec::new();
    // One byte more than it should have shows that it is longer.
    let read = GzDecoder::new(packed).take(listed.unpacked + 1).read_to_end(&mut module);
    let whole = read.is_ok() && module.len() as u64 == listed.unpacked;
    ensure!(
        whole && hash_of(&module) == listed.sha256,
        "A plugin doesn't match what was published."
    );
    Ok(module)
}

/// Whether it is what the list says of it, and works here.
fn check(id: &str, listed: &Listed, module: &[u8], text: Option<&String>) -> Result<(), String> {
    let about = About::of(id, module)?;
    if (about.interface, &about.files) != (listed.interface, &listed.files) {
        return Err("it isn't what the list says".into());
    }
    if text.map(String::as_str) != Some(&*about.manifest) {
        return Err("its plugin file on the list is another one".into());
    }
    about.module.works()
}

/// What the list says of a module, found out from the module.
pub struct About {
    pub interface: u32,
    pub files: Option<String>,
    /// Its plugin file.
    pub manifest: String,
    pub module: super::Module,
}

impl About {
    /// Reads all of a module.
    pub fn of(id: &str, module: &[u8]) -> Result<About, String> {
        let code = super::module::whole(module)?;
        let manifest = code.section(SECTION).unwrap_or_default();
        let manifest = String::from_utf8_lossy(manifest).into_owned();
        let files = files_of(&code);
        // It says what is wrong with the manifest.
        super::file::read(id, &manifest)?;
        let module = super::Module::new(id, code)?;
        let interface = module.manifest.interface.unwrap_or_default();
        Ok(About { interface, files, manifest, module })
    }
}

/// Makes what the list says of the plugins in a folder, an `<id>.wasm` or an `<id>.toml` for each, and
/// puts what every computer fetches for it into `out`. For release/plugins.sh.
pub fn pack(from: &Path, out: &Path) -> anyhow::Result<String> {
    let (mut plugins, mut modules) = (BTreeMap::new(), BTreeMap::new());
    for file in super::files_in(from, "toml")? {
        plugins.insert(format!("{}.toml", super::name_of(&file)), std::fs::read_to_string(&file)?);
    }
    for file in super::files_in(from, "wasm")? {
        let id = super::name_of(&file);
        let module = std::fs::read(&file)?;
        let about = About::of(&id, &module).map_err(|why| anyhow!("{id}.wasm: {why}"))?;
        let mut packed = GzEncoder::new(Vec::new(), Compression::best());
        packed.write_all(&module)?;
        let packed = packed.finish()?;
        let sha256 = hash_of(&module);
        let path = format!("plugins/{sha256}.wasm.gz");
        std::fs::create_dir_all(out.join("plugins"))?;
        std::fs::write(out.join(&path), &packed)?;
        let (size, unpacked) = (packed.len() as u64, module.len() as u64);
        about.module.works().map_err(|why| anyhow!("{id}.wasm: {why}"))?;
        let About { interface, files, manifest, .. } = about;
        let other = plugins.insert(format!("{id}.toml"), manifest);
        ensure!(other.is_none(), "there is an {id}.toml beside {id}.wasm");
        modules.insert(id, Listed { sha256, interface, files, path, size, unpacked });
    }
    let list = List { channel: String::new(), serial: 0, plugins, modules };
    let body = json!({ "plugins": list.plugins, "modules": list.modules }).to_string();
    ensure!(is_plain(&list) && body.len() < LARGEST - 1024, "no kr takes a list as large as this");
    Ok(body)
}

/// What the list doesn't name goes, and what a version noted that has gone. An instance that runs has
/// its own copy in memory.
fn tidy(list: &List) {
    let is_here = |version: &str| version == VERSION || versions::folder(version).is_dir();
    for file in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        let (hash, rest) = name.split_once('.').unwrap_or((&name, ""));
        let named = list.modules.values().any(|listed| listed.sha256 == hash);
        let version = rest.rsplit_once('.').map(|(version, _)| version);
        if !(named && (rest == "wasm" || version.is_some_and(is_here))) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

fn folder() -> PathBuf {
    #[cfg(test)]
    return tests::FOLDER.with_borrow(PathBuf::clone);
    #[cfg(not(test))]
    paths::root().join("modules")
}

fn path(hash: &str) -> PathBuf {
    folder().join(format!("{hash}.wasm"))
}

/// A module that is here, as it was signed. If its file has changed since, the next look at the list
/// brings it again.
pub fn bytes(hash: &str) -> io::Result<Vec<u8>> {
    let bytes = read(&path(hash), LARGEST_MODULE)?;
    if hash_of(&bytes) != hash {
        return Err(io::Error::other("its file has changed"));
    }
    Ok(bytes)
}

/// This version has looked through all of it.
const SOUND: &str = "sound";
/// It failed once, on what somebody sent it.
const FAILED: &str = "failed";
/// It was too slow once.
const SLOW: &str = "slow";
/// That counts for so long. Two starts on a busy computer, weeks apart, say nothing about it.
const SLOW_LATELY: Duration = Duration::from_secs(24 * 60 * 60);
/// Several that start in one busy moment, as when a computer comes up, count as one.
const SLOW_AT_ONCE: Duration = Duration::from_secs(2 * 60);
/// It gave way to the one in this version, and why.
const LEFT_OUT: &str = "left-out";

fn note(hash: &str, what: &str) -> PathBuf {
    folder().join(format!("{hash}.{VERSION}.{what}"))
}

/// Those that this process doesn't use any more.
static PASSED_OVER: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn passed_over() -> MutexGuard<'static, BTreeSet<String>> {
    PASSED_OVER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn pass_over(hash: &str) {
    passed_over().insert(hash.to_owned());
}

/// Something changed, so they get another try. Those with a note stay out.
pub fn pass_over_none() {
    passed_over().clear();
}

fn counts(hash: &str) -> bool {
    path(hash).is_file()
        && note(hash, SOUND).exists()
        && !note(hash, LEFT_OUT).exists()
        && !passed_over().contains(hash)
}

/// It failed on what somebody sent it. True if that is the second time, also where two processes say
/// so at the same time.
pub fn failed_again(id: &str, hash: &str, why: &str) -> bool {
    let first = std::fs::File::create_new(note(hash, FAILED));
    if first.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::AlreadyExists) {
        return true;
    }
    write_note(id, hash, FAILED, why);
    false
}

/// It was too slow. True if that is the second time within a day.
pub fn slow_again(id: &str, hash: &str, why: &str) -> bool {
    let before = std::fs::metadata(note(hash, SLOW)).and_then(|note| note.modified()).ok();
    let age = before.and_then(|at| at.elapsed().ok()).filter(|age| *age < SLOW_LATELY);
    if age.is_none() {
        write_note(id, hash, SLOW, why);
    }
    age.is_some_and(|age| age >= SLOW_AT_ONCE)
}

/// No process of this version of `kr` uses this module any more.
pub fn leave_out(id: &str, hash: &str, why: &str) {
    pass_over(hash);
    write_note(id, hash, LEFT_OUT, why);
}

fn write_note(id: &str, hash: &str, what: &str, why: &str) {
    let line = format!("{id}: {}", why.replace(['\r', '\n'], " "));
    if let Err(error) = std::fs::write(note(hash, what), line) {
        tracing::warn!("couldn't note what is wrong with the plugin {id}: {error}");
    }
}

pub fn hash_of(bytes: &[u8]) -> String {
    HEXLOWER.encode(ring::digest::digest(&SHA256, bytes).as_ref())
}

/// The hash of what of a module runs without the engine around it.
pub fn files_of(code: &Code) -> Option<String> {
    let manifest = String::from_utf8_lossy(code.section(SECTION).unwrap_or_default());
    hash_of_files(code.files().iter().map(|(name, text)| (&**name, &**text)), &manifest)
}

/// One hash for the files, in any order, and for what the manifest says of them and of the shell. None
/// if there is neither.
fn hash_of_files<'a>(
    files: impl Iterator<Item = (&'a str, &'a str)>,
    manifest: &str,
) -> Option<String> {
    let manifest: Table = toml::from_str(manifest).unwrap_or_default();
    let facts = manifest.into_iter().filter(|(key, _)| ["file", "shell"].contains(&&**key));
    let facts = Value::Table(facts.collect());
    let mut files: Vec<_> = files.collect();
    files.sort_unstable();
    let mut hash = Hash::new(&SHA256);
    for (name, text) in &files {
        add(&mut hash, name);
        add(&mut hash, text);
    }
    add_value(&mut hash, &facts);
    let none = files.is_empty() && facts.as_table().is_some_and(Table::is_empty);
    (!none).then(|| HEXLOWER.encode(hash.finish().as_ref()))
}

fn add(hash: &mut Hash, part: &str) {
    hash.update(&(part.len() as u64).to_le_bytes());
    hash.update(part.as_bytes());
}

/// As it is written there, so a key that only a newer `kr` knows counts too.
fn add_value(hash: &mut Hash, value: &Value) {
    match value {
        Value::Table(table) => {
            let mut all: Vec<_> = table.iter().collect();
            all.sort_unstable_by_key(|(key, _)| *key);
            add(hash, &format!("table {}", all.len()));
            for (key, value) in all {
                add(hash, key);
                add_value(hash, value);
            }
        }
        Value::Array(all) => {
            add(hash, &format!("array {}", all.len()));
            all.iter().for_each(|value| add_value(hash, value));
        }
        other => add(hash, &other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::cell::{Cell, RefCell};
    use std::time::SystemTime;

    thread_local! {
        pub static FOLDER: RefCell<PathBuf> = panic!("a test uses its own folder");
    }

    /// The smallest module that a plugin can be: it hears everything and wants nothing.
    fn module(name: &str, note: &str) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        let mut section = |id: u8, bytes: &[u8]| {
            module.extend([id, bytes.len() as u8 | 0x80, (bytes.len() >> 7) as u8]);
            module.extend(bytes);
        };
        let custom = |name: &str, text: &str| {
            [&[name.len() as u8], name.as_bytes(), text.as_bytes()].concat()
        };
        // Three types, (i32) -> i32, (i32, i32) -> i64 and (i32, i32), a function of each and one more
        // of the last, and a page of memory.
        section(1, b"\x03\x60\x01\x7f\x01\x7f\x60\x02\x7f\x7f\x01\x7e\x60\x02\x7f\x7f\x00");
        section(3, b"\x04\x00\x01\x02\x02");
        section(5, b"\x01\x00\x01");
        let calls =
            b"\x08kr_alloc\x00\x00\x07kr_call\x00\x01\x08kr_start\x00\x02\x09kr_handle\x00\x03";
        section(7, &[b"\x05\x06memory\x02\x00", &calls[..]].concat());
        section(10, b"\x04\x04\x00\x41\x00\x0b\x04\x00\x42\x00\x0b\x02\x00\x0b\x02\x00\x0b");
        section(0, &custom(SECTION, &manifest(name)));
        section(0, &custom("note", note));
        module
    }

    fn manifest(name: &str) -> String {
        format!("version = 2\ninterface = 1\nname = '{name}'\n\n[program]\ncommands = ['{name}']\n")
    }

    /// A list with these, and the files that a server would have for it.
    struct Served {
        list: List,
        files: BTreeMap<String, Vec<u8>>,
        asked: Cell<usize>,
    }

    impl Served {
        fn new(modules: &[(&str, Vec<u8>)]) -> Served {
            let folder = std::env::temp_dir().join(format!("kr-list-{:016x}", kr_hold::random()));
            FOLDER.set(folder.clone());
            let from = folder.join("from");
            std::fs::create_dir_all(&from).unwrap();
            for (id, module) in modules {
                std::fs::write(from.join(format!("{id}.wasm")), module).unwrap();
            }
            let mut list: serde_json::Value =
                serde_json::from_str(&pack(&from, &folder).unwrap()).unwrap();
            (list["channel"], list["serial"]) = ("test".into(), 9.into());
            let list: List = serde_json::from_value(list).unwrap();
            let read = |listed: &Listed| {
                (listed.path.clone(), std::fs::read(folder.join(&listed.path)).unwrap())
            };
            let files = list.modules.values().map(read).collect();
            std::fs::remove_dir_all(&folder).unwrap();
            Served { list, files, asked: Cell::new(0) }
        }

        /// The server has these bytes for one, and the list says so.
        fn change(&mut self, id: &str, module: &[u8]) {
            let mut packed = GzEncoder::new(Vec::new(), Compression::best());
            packed.write_all(module).unwrap();
            let packed = packed.finish().unwrap();
            let listed = self.list.modules.get_mut(id).unwrap();
            (listed.sha256, listed.unpacked) = (hash_of(module), module.len() as u64);
            listed.size = packed.len() as u64;
            self.files.insert(listed.path.clone(), packed);
        }

        async fn bring(&self) -> anyhow::Result<()> {
            let get = async |path: &str, most: usize| {
                self.asked.set(self.asked.get() + 1);
                let file = self.files.get(path).cloned();
                ensure!(file.as_ref().is_none_or(|file| file.len() <= most), "it is too big");
                Ok(file)
            };
            bring(&self.list, get).await
        }

        fn has(&self, id: &str) -> bool {
            self.list.module(id).is_some_and(|listed| bytes(&listed.sha256).is_ok())
        }
    }

    impl Drop for Served {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(folder());
        }
    }

    #[tokio::test]
    async fn every_module_is_fetched_once() {
        let served = Served::new(&[("one", module("one", "a")), ("two", module("two", "b"))]);
        assert!(!served.has("one"));
        served.bring().await.unwrap();
        assert!(served.has("one") && served.has("two"));
        served.bring().await.unwrap();
        assert_eq!(served.asked.get(), 2);

        // One whose file here was changed comes again.
        let hash = &served.list.modules["one"].sha256;
        std::fs::write(path(hash), "x").unwrap();
        assert!(!served.has("one"));
        served.bring().await.unwrap();
        assert!(served.has("one") && served.asked.get() == 3);

        // What a newer list doesn't name goes, and what a version noted that is gone.
        let old = "0".repeat(64);
        std::fs::write(path(&old), "x").unwrap();
        leave_out("bash", &old, "it\nfailed");
        std::fs::write(folder().join(format!("{hash}.0.0.1.{LEFT_OUT}")), "x").unwrap();
        tidy(&served.list);
        assert_eq!(std::fs::read_dir(folder()).unwrap().count(), 4);
        assert!(served.has("one") && served.has("two"));
    }

    #[tokio::test]
    async fn one_that_another_version_brought_is_looked_through_first() {
        let served = Served::new(&[("one", module("one", "g"))]);
        served.bring().await.unwrap();
        let hash = &served.list.modules["one"].sha256;
        std::fs::remove_file(note(hash, SOUND)).unwrap();
        assert!(!served.has("one"));
        served.bring().await.unwrap();
        assert!(served.has("one"));
        assert_eq!(served.asked.get(), 1);
    }

    #[tokio::test]
    async fn one_that_fails_gives_way_the_second_time() {
        let served = Served::new(&[("one", module("one", "h"))]);
        served.bring().await.unwrap();
        let hash = &served.list.modules["one"].sha256;
        assert!(!failed_again("one", hash, "an odd message"));
        assert!(served.has("one"));
        assert!(failed_again("one", hash, "an odd message"));
        leave_out("one", hash, "an odd\nmessage");
        assert!(!served.has("one"));
        assert_eq!(served.list.left_out(), ["one: an odd message"]);
        // Also for the next look, and for a process that begins later.
        pass_over_none();
        served.bring().await.unwrap();
        assert!(!served.has("one") && served.asked.get() == 1);
    }

    /// The next list names the same module, but its plugin file says something else.
    #[tokio::test]
    async fn one_that_was_sound_has_to_fit_the_next_list_too() {
        let mut served = Served::new(&[("one", module("one", "i")), ("two", module("two", "k"))]);
        served.bring().await.unwrap();
        served.bring().await.unwrap();
        assert!(served.has("one") && served.has("two"));
        let other = manifest("one").replace("['one']", "['another']");
        served.list.plugins.insert("one.toml".into(), other);
        served.bring().await.unwrap();
        assert!(!served.has("one") && served.has("two"));
        assert_eq!(served.list.left_out(), ["one: its plugin file on the list is another one"]);
        assert_eq!(served.asked.get(), 2);
    }

    #[tokio::test]
    async fn one_that_is_slow_gives_way_the_second_time_within_a_day() {
        let served = Served::new(&[("one", module("one", "s"))]);
        served.bring().await.unwrap();
        let hash = &served.list.modules["one"].sha256;
        let ago = |time: Duration| {
            let last = std::fs::File::options().write(true).open(note(hash, SLOW)).unwrap();
            last.set_modified(SystemTime::now() - time).unwrap();
        };
        // Two programs in the same busy moment are one time.
        assert!(!slow_again("one", hash, "it said nothing"));
        assert!(!slow_again("one", hash, "it said nothing"));
        ago(SLOW_LATELY);
        assert!(!slow_again("one", hash, "it said nothing"));
        ago(SLOW_AT_ONCE);
        // A fault is another matter, and has its own count.
        assert!(!failed_again("one", hash, "an odd message"));
        assert!(slow_again("one", hash, "it said nothing"));
    }

    #[tokio::test]
    async fn one_that_isnt_what_was_signed_stops_the_list() {
        let whole = module("one", "c");
        for change in 0..4 {
            let mut served = Served::new(&[("one", whole.clone())]);
            let signed = served.list.modules["one"].clone();
            match change {
                0 => served.change("one", &module("one", "z")),
                1 => served.change("one", &module("one", "longer than it should be")),
                2 => served.files.get_mut(&signed.path).unwrap().truncate(40),
                _ => served.files.clear(),
            }
            served.list.modules.insert("one".into(), signed);
            assert!(served.bring().await.is_err(), "{change}");
            assert!(!served.has("one"), "{change}");
        }
    }

    #[tokio::test]
    async fn one_that_doesnt_suit_this_kr_leaves_the_rest_alone() {
        let ids = ["one", "two", "three", "four", "five"];
        let mut served = Served::new(&ids.map(|id| (id, module(id, "d"))));
        served.list.modules.get_mut("one").unwrap().interface = INTERFACE + 1;
        served.list.modules.get_mut("two").unwrap().files = Some("0".repeat(64));
        served.change("three", &module("three", "e")[..60]);
        served.change("four", &module("another", "f"));
        // It stays out also when it is asked for again.
        for _ in 0..2 {
            served.bring().await.unwrap();
            assert_eq!(ids.map(|id| served.has(id)), [false, false, false, false, true]);
            // The first two weren't even fetched.
            assert_eq!(served.asked.get(), 3);
        }
    }

    #[test]
    fn the_plugins_in_this_kr_are_whole() {
        for id in kr_plugins::CODED {
            let works = super::super::module::inside_in_full(id).and_then(|module| module.works());
            works.map_err(|why| format!("{id}: {why}")).unwrap();
        }
    }

    #[test]
    fn files_have_one_hash_in_any_order() {
        let hash = |files: &[(&'static str, &'static str)], manifest| {
            hash_of_files(files.iter().copied(), manifest)
        };
        let (one, two) = (("a.sh", "x"), ("b.sh", "y"));
        assert_eq!(hash(&[one, two], ""), hash(&[two, one], ""));
        assert_ne!(hash(&[one, two], ""), hash(&[("a.sh", "xb.sh"), ("", "y")], ""));
        assert_eq!(hash(&[], "name = 'x'"), None);
    }

    /// Where they go and what the shell is told come only with `kr`. The rest of the file doesn't
    /// count.
    #[test]
    fn what_the_manifest_says_of_files_and_the_shell_counts_too() {
        let hash = |manifest: &str| hash_of_files([("a.sh", "x")].into_iter(), manifest);
        let file = "[[file]]\npath = 'shell/a.sh'\nfrom = 'a.sh'\n[shell]\nenv = ['HOME']\n";
        let ours = hash(file);
        assert_eq!(ours, hash(&format!("name = 'x'\n{file}[start]\noffer = false\n")));
        assert_ne!(ours, hash(&file.replace("shell/a.sh", "../a.sh")));
        assert_ne!(ours, hash(&file.replace("HOME", "PATH")));
        assert_ne!(ours, hash(&format!("{file}newer = true\n")));
    }
}
