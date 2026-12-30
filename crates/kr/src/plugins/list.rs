// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The signed list of plugins, which brings new and changed ones between releases. Like the list
//! of versions, its first line holds signatures of the release keys and the rest is JSON. It is
//! the whole set, never a change to one, and its number only grows. A program that it leaves out
//! stays as it came with `kr`.
//!
//! A plugin that is code has its module beside the list. Every computer gets all that it doesn't have
//! yet, whatever is installed there: otherwise the server would learn what somebody uses.

use super::file::is_id;
use crate::update::{VERSION, fetch as download, manifest};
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
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
pub struct List {
    /// "stable" or "test".
    pub channel: String,
    /// Higher is newer. The plugins that come with `kr` have one too.
    pub serial: u64,
    /// The files by their path, such as "nano.toml". That of a plugin with code is in its module too.
    pub plugins: BTreeMap<String, String>,
    /// The plugins that are code, by id. Versions from before there were any don't look here.
    #[serde(default)]
    pub modules: BTreeMap<String, Listed>,
}

/// A module on the list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Listed {
    /// Of a module, not of the file that is fetched. It is the name of its file here.
    pub sha256: String,
    /// What it needs of a `kr`. One that is for a newer `kr` waits for that.
    pub interface: u32,
    /// The hash of the files that it brings, such as the scripts of a shell. Those run without the
    /// engine around them, so they come only with `kr`: other ones wait for the next `kr`.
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
        self.modules.get(id).filter(|listed| {
            suits(id, listed) && !is_left_out(&listed.sha256) && path(&listed.sha256).is_file()
        })
    }
}

/// Whether it fits this `kr`, by what the list says of it.
fn suits(id: &str, listed: &Listed) -> bool {
    listed.interface <= INTERFACE
        && has_our_files(id, listed.files.as_ref())
        && !kr_plugins::WAITING.contains(&id)
}

/// Whether these files of a plugin are the ones that came with this `kr`.
pub fn has_our_files(id: &str, files: Option<&String>) -> bool {
    files == hash_of_files(kr_plugins::files(id).iter().copied()).as_ref()
}

/// The list that was fetched last, if it is still ours.
pub fn stored() -> Option<List> {
    let bytes = std::fs::read(file()).ok()?;
    open(&bytes, &kr_brand::RELEASE_KEYS).ok()
}

/// The list that this `kr` goes by: one that is newer than itself, from the channel that this
/// computer is on now.
pub fn in_use() -> Option<List> {
    let channel = update::state::load().channel();
    stored().filter(|list| is_newer(list.serial) && list.channel == channel)
}

/// Than this `kr`. One that somebody built has no number and takes nothing from the list: whoever
/// changes a plugin wants to see that one.
fn is_newer(serial: u64) -> bool {
    SERIAL.is_some_and(|here| serial > here)
}

/// Where it is kept, as it came.
pub fn file() -> PathBuf {
    paths::root().join("plugins.list")
}

fn open(bytes: &[u8], keys: &[&str]) -> anyhow::Result<List> {
    let body = manifest::signed(bytes, keys)?;
    serde_json::from_slice(body).context("this is no list of plugins")
}

/// Gets the channel's list and what it names, and keeps it if it is newer than what is here. Only
/// under the lock of the updates.
pub async fn fetch(client: &reqwest::Client, channel: &str) -> anyhow::Result<()> {
    // After a change of channel, the other one's list no longer counts.
    if stored().is_some_and(|list| list.channel != channel) {
        std::fs::remove_file(file()).map_err(download::disk)?;
    }
    let get = async |path: &str, most: usize| {
        let url = format!("{}/{path}", download::downloads());
        tokio::time::timeout(LONGEST, download::small(client, &url, most))
            .await
            .context("The download server takes too long to answer.")?
    };
    let Some(bytes) = get(&format!("{channel}.plugins"), LARGEST).await? else { return Ok(()) };
    let list =
        open(&bytes, &kr_brand::RELEASE_KEYS).context("The list of plugins can't be trusted")?;
    ensure!(list.channel == channel, "The list of plugins is for another channel.");
    ensure!(!list.plugins.is_empty(), "The list of plugins is empty.");
    // An old list that is served again changes nothing.
    let stored = stored().map_or(0, |stored| stored.serial);
    if list.serial < stored || !is_newer(list.serial) {
        return Ok(());
    }
    // Also if it is the one that is here: a module may have gone since.
    bring(&list, get).await?;
    if list.serial > stored {
        keep(&file(), &bytes)?;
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
    for (id, listed) in &list.modules {
        let hash = &listed.sha256;
        let plain = is_id(id)
            && hash.len() == 64
            && HEXLOWER.decode(hash.as_bytes()).is_ok()
            && manifest::is_plain_path(&listed.path)
            && listed.size.max(listed.unpacked) <= LARGEST_MODULE;
        ensure!(plain, "The list of plugins names an odd file.");
        if !suits(id, listed) || is_left_out(hash) || bytes(hash).is_ok() {
            continue;
        }
        // It didn't change since this `kr` was made.
        if super::module::bytes_inside(id).is_some_and(|inside| hash_of(&inside) == *hash) {
            continue;
        }
        let packed = get(&listed.path, listed.size as usize).await?;
        let packed = packed.context("A plugin is missing on the download server.")?;
        let module = unpack(&packed, listed)?;
        // It is what was signed. If this `kr` can't run it all the same, the one that it has stays.
        if let Err(why) = check(id, listed, &module, list.plugins.get(&format!("{id}.toml"))) {
            leave_out(id, hash, &why);
            continue;
        }
        std::fs::create_dir_all(folder()).map_err(download::disk)?;
        system::make_private(&folder())?;
        keep(&path(hash), &module)?;
    }
    Ok(())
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

/// Reads all of a module, as nothing does later, and compares it with what the list says of it.
fn check(id: &str, listed: &Listed, module: &[u8], text: Option<&String>) -> Result<(), String> {
    let about = About::of(id, module)?;
    if (about.interface, &about.files) != (listed.interface, &listed.files) {
        return Err("it isn't what the list says".into());
    }
    if text.map(String::as_str) != Some(&*about.manifest) {
        return Err("its plugin file on the list is another one".into());
    }
    Ok(())
}

/// What the list says of a module, found out from the module.
pub struct About {
    pub interface: u32,
    pub files: Option<String>,
    /// Its plugin file.
    pub manifest: String,
}

impl About {
    pub fn of(id: &str, module: &[u8]) -> Result<About, String> {
        let code = Code::new(module)?;
        let files = files_of(&code);
        let manifest = code.section(SECTION).unwrap_or_default();
        let manifest = String::from_utf8_lossy(manifest).into_owned();
        // It says what is wrong with the manifest.
        super::file::read(id, &manifest)?;
        let module = super::Module::new(id, code)?;
        Ok(About { interface: module.manifest.interface.unwrap_or_default(), files, manifest })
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
        let About { interface, files, manifest } = about;
        plugins.insert(format!("{id}.toml"), manifest);
        modules.insert(id, Listed { sha256, interface, files, path, size, unpacked });
    }
    Ok(json!({ "plugins": plugins, "modules": modules }).to_string())
}

/// Written whole and then put in its place.
fn keep(file: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let new = file.with_extension("new");
    let mut out = std::fs::File::create(&new).map_err(download::disk)?;
    out.write_all(bytes).map_err(download::disk)?;
    out.sync_all().map_err(download::disk)?;
    system::make_private(&new)?;
    system::replace(&new, file)?;
    Ok(())
}

/// What the list doesn't name goes. An instance that runs has its own copy in memory.
fn tidy(list: &List) {
    let named: BTreeSet<_> = list.modules.values().map(|listed| path(&listed.sha256)).collect();
    for file in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        if !named.contains(&file.path()) && file.path() != left_out_file() {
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

/// A module that is here, as it was signed.
pub fn bytes(hash: &str) -> std::io::Result<Vec<u8>> {
    let bytes = std::fs::read(path(hash))?;
    if hash_of(&bytes) != hash {
        // It comes anew with the next look at the list.
        let _ = std::fs::remove_file(path(hash));
        return Err(std::io::Error::other("its file has changed"));
    }
    Ok(bytes)
}

/// Those that didn't work with this version of `kr`. Another version tries them again.
static LEFT_OUT: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub fn left_out_file() -> PathBuf {
    folder().join("left-out")
}

/// This process doesn't use this module any more.
pub fn pass_over(hash: &str) {
    LEFT_OUT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(hash.to_owned());
}

/// No process of this version of `kr` uses this module any more.
pub fn leave_out(id: &str, hash: &str, why: &str) {
    pass_over(hash);
    let before = std::fs::read_to_string(left_out_file()).unwrap_or_default();
    let ours = before.lines().filter(|line| line.starts_with(&format!("{VERSION} ")));
    let mut lines: String = ours.map(|line| format!("{line}\n")).collect();
    let why = why.replace(['\r', '\n'], " ");
    lines.push_str(&format!("{VERSION} {hash} {id}: {why}\n"));
    let _ = std::fs::create_dir_all(folder());
    if let Err(error) = keep(&left_out_file(), lines.as_bytes()) {
        tracing::warn!("couldn't note which plugin is left out: {error}");
    }
}

fn is_left_out(hash: &str) -> bool {
    LEFT_OUT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(hash)
        || std::fs::read_to_string(left_out_file())
            .is_ok_and(|lines| lines.lines().any(|line| noted(line, hash).is_some()))
}

/// Which plugin and why, if the line is about this module and this version of `kr`.
fn noted<'a>(line: &'a str, hash: &str) -> Option<&'a str> {
    line.strip_prefix(VERSION)?.strip_prefix(' ')?.strip_prefix(hash)?.strip_prefix(' ')
}

impl List {
    /// Those of its modules that gave way, and why.
    pub fn left_out(&self) -> Vec<String> {
        let lines = std::fs::read_to_string(left_out_file()).unwrap_or_default();
        let noted = |listed: &Listed| lines.lines().find_map(|line| noted(line, &listed.sha256));
        self.modules.values().filter_map(noted).map(str::to_owned).collect()
    }
}

pub fn hash_of(bytes: &[u8]) -> String {
    HEXLOWER.encode(ring::digest::digest(&SHA256, bytes).as_ref())
}

/// The hash of the files that a module brings.
pub fn files_of(code: &Code) -> Option<String> {
    hash_of_files(code.files().iter().map(|(name, text)| (&**name, &**text)))
}

/// One hash for all of them, in any order. None if there are none.
fn hash_of_files<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Option<String> {
    let mut files: Vec<_> = files.collect();
    files.sort_unstable();
    let mut hash = Hash::new(&SHA256);
    for part in files.iter().flat_map(|(name, text)| [name, text]) {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    (!files.is_empty()).then(|| HEXLOWER.encode(hash.finish().as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub static FOLDER: RefCell<PathBuf> = panic!("a test uses its own folder");
    }

    /// The smallest module that a shell's plugin can be: it is asked and has no answer.
    fn module(name: &str, note: &str) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        let mut section = |id: u8, bytes: &[u8]| {
            module.extend([id, bytes.len() as u8 | 0x80, (bytes.len() >> 7) as u8]);
            module.extend(bytes);
        };
        let custom = |name: &str, text: &str| {
            [&[name.len() as u8], name.as_bytes(), text.as_bytes()].concat()
        };
        // Two types, (i32) -> i32 and (i32, i32) -> i64, a function of each, and a page of memory.
        section(1, b"\x02\x60\x01\x7f\x01\x7f\x60\x02\x7f\x7f\x01\x7e");
        section(3, b"\x02\x00\x01");
        section(5, b"\x01\x00\x01");
        section(7, b"\x03\x06memory\x02\x00\x08kr_alloc\x00\x00\x07kr_call\x00\x01");
        section(10, b"\x02\x04\x00\x41\x00\x0b\x04\x00\x42\x00\x0b");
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

        // What a newer list doesn't name goes.
        std::fs::write(folder().join("old.wasm"), "x").unwrap();
        leave_out("bash", &"0".repeat(64), "it\nfailed");
        tidy(&served.list);
        assert_eq!(std::fs::read_dir(folder()).unwrap().count(), 3);
        assert!(!folder().join("old.wasm").exists() && served.has("two"));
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
            super::super::module::inside_in_full(id).map_err(|why| format!("{id}: {why}")).unwrap();
        }
    }

    #[test]
    fn files_have_one_hash_in_any_order() {
        let hash = |files: &[(&'static str, &'static str)]| hash_of_files(files.iter().copied());
        let (one, two) = (("a.sh", "x"), ("b.sh", "y"));
        assert_eq!(hash(&[one, two]), hash(&[two, one]));
        assert_ne!(hash(&[one, two]), hash(&[("a.sh", "xb.sh"), ("", "y")]));
        assert_eq!(hash(&[]), None);
    }
}
