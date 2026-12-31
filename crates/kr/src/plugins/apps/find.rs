// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which of the known programs are installed, looked for where the person's own shell looks.

use crate::hub::Hub;
use crate::{paths, plugins, system};
use kr_plugin_api::manifest::Skip;
use kr_wire::InstalledApp;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use tokio::sync::Notify;

/// How often it looks by itself whether a folder has changed. A look costs one `stat` for each
/// folder. Nothing wakes a machine more often than this while no phone is there.
const EVERY: Duration = Duration::from_secs(60);

/// Something happened that may have installed a program, or a phone came to see them.
static AGAIN: Notify = Notify::const_new();

/// Where installers put programs without the folder always being in the PATH.
const EXTRA: &[&str] = &[
    ".local/bin",
    ".cargo/bin",
    ".bun/bin",
    ".deno/bin",
    ".npm-global/bin",
    // npm's own on Windows. Node's installer puts it in the PATH of the account that ran it only.
    #[cfg(windows)]
    "AppData/Roaming/npm",
    // Yarn's own there, which nothing puts in the PATH when Yarn came from npm.
    #[cfg(windows)]
    "AppData/Local/Yarn/bin",
    ".volta/bin",
    ".local/share/mise/shims",
    ".asdf/shims",
    "go/bin",
];
#[cfg(unix)]
const SYSTEM: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// What to type to start each program that was found, by id.
static COMMANDS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The programs that the person has been told about.
#[derive(Default, Serialize, Deserialize)]
struct Seen {
    seen: BTreeSet<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What to type for a program. Its name, or its whole path when the shell wouldn't find it.
pub fn command(id: &str) -> Option<String> {
    lock(&COMMANDS).get(id).cloned()
}

/// Looks which of them are installed, and again when asked to.
pub async fn follow(hub: Arc<Hub>) {
    // Once after an update. Until then the plugins in this `kr` are in use.
    let _ = tokio::task::spawn_blocking(plugins::list::look_through_stored).await;
    let mut before = None;
    let mut files = None;
    loop {
        // A newer list, or a file of the person's own, is taken up while everything runs.
        let now = plugins::stamp();
        let changed = files.as_ref() != Some(&now);
        if changed {
            plugins::reload();
            for which in plugins::left_out() {
                tracing::warn!("a newer plugin is left out, {which}");
            }
            before = None;
        }
        // The shells' scripts have something of these files in them. The first time they are
        // written once this version has shown that it runs. What can't be written is tried again.
        let again = crate::start_files::files_missing();
        if files.is_some()
            && (changed || again)
            && let Err(error) = crate::start_files::write_files()
            && !again
        {
            tracing::warn!("shell files: {error}");
        }
        files = Some(now);
        let path = path();
        let known = plugins::all();
        let own = known.iter().flat_map(|app| &app.program.folders);
        let all = folders(&path, own);
        let stamps: Vec<(PathBuf, Option<SystemTime>)> =
            all.iter().map(|dir| (dir.clone(), modified(dir))).collect();
        if before.as_ref() != Some(&stamps) {
            look(&hub, &path);
            before = Some(stamps);
        }
        if changed {
            hub.new_buttons();
        }
        tokio::select! {
            () = tokio::time::sleep(EVERY) => {}
            // Looked at whatever the folders say: a file can become runnable without them changing.
            () = AGAIN.notified() => before = None,
        }
    }
}

/// Looks now, without waiting for the next time.
pub fn look_again() {
    AGAIN.notify_one();
}

/// A phone has seen that this program is new.
pub fn seen(hub: &Hub, app: &str) {
    // One at a time, so that two phones don't write over each other.
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = lock(&WRITING);
    let mut seen = read_seen().unwrap_or_default();
    if seen.seen.insert(app.to_owned()) {
        write_seen(&seen);
    }
    let mut apps = hub.apps();
    apps.iter_mut().filter(|known| known.id == app).for_each(|known| known.new = false);
    hub.set_apps(apps);
}

fn look(hub: &Hub, path: &[PathBuf]) {
    let usual = folders(path, []);
    let mut commands = BTreeMap::new();
    let known = plugins::all();
    for app in known.iter().filter(|app| app.start.offer) {
        let skip = &app.program.skip;
        // Its own folders count for no other program.
        let own = &app.program.folders;
        let own = (!own.is_empty()).then(|| folders(path, own));
        let all = own.as_ref().unwrap_or(&usual);
        let found = app.program.commands.iter().find_map(|command| {
            let (dir, file) =
                all.iter().find_map(|dir| Some((dir, its_file(dir, command, skip)?)))?;
            Some(match path.contains(dir) {
                true => (*command).to_owned(),
                false => file.to_string_lossy().into_owned(),
            })
        });
        if let Some(found) = found {
            commands.insert(app.id.clone(), found);
        }
    }
    let stored = read_seen();
    // The first time, everything that is here has been here all along.
    let first = stored.is_none();
    let mut seen = stored.unwrap_or_default();
    if first {
        seen.seen = commands.keys().cloned().collect();
        write_seen(&seen);
    }
    let apps = known
        .iter()
        .filter(|app| commands.contains_key(&app.id))
        .map(|app| InstalledApp {
            id: app.id.clone(),
            name: app.name.clone(),
            new: !seen.seen.contains(&app.id),
            agent: app.program.agent,
            hint: String::new(),
        })
        .collect();
    *lock(&COMMANDS) = commands;
    hub.set_apps(apps);
}

/// Where this program is, looking in the person's own PATH and where installers put programs.
pub fn program(name: &str) -> Option<PathBuf> {
    let app = plugins::for_command(name);
    let all = folders(&path(), app.iter().flat_map(|app| &app.program.folders));
    let skip = app.as_ref().map_or(&[][..], |app| &app.program.skip);
    all.iter().find_map(|dir| its_file(dir, name, skip))
}

/// The folders of the PATH of the person's own shell. Services have a shorter one.
fn path() -> Vec<PathBuf> {
    let written = std::fs::read_to_string(paths::root().join("path")).ok();
    let text = written.map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH"));
    text.map(|text| std::env::split_paths(text.to_string_lossy().trim()).collect())
        .unwrap_or_default()
}

/// All the folders to look in: those of the PATH, and then the usual ones.
fn folders<'a>(path: &[PathBuf], own: impl IntoIterator<Item = &'a String>) -> Vec<PathBuf> {
    let mut all = Vec::new();
    // What stands in for a program there doesn't mean that the program is installed.
    let shims = paths::root().join("shims");
    for dir in path.iter().cloned().chain(usual_folders(own)) {
        if dir.is_absolute() && dir != shims && !all.contains(&dir) {
            all.push(dir);
        }
    }
    all
}

/// Where installers put programs without the folder always being in the PATH. `own`: where its
/// plugin says that this one is, from the home folder.
pub fn usual_folders<'a>(
    own: impl IntoIterator<Item = &'a String>,
) -> impl Iterator<Item = PathBuf> {
    let home = paths::home();
    let own: Vec<PathBuf> = own.into_iter().map(|dir| home.join(dir)).collect();
    let extra = EXTRA.iter().map(move |dir| home.join(dir)).chain(own);
    #[cfg(unix)]
    let system = SYSTEM.iter().map(PathBuf::from);
    // An installer adds its folder to the PATH, and only what starts after that has it.
    #[cfg(windows)]
    let system = system::environment()
        .into_iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .flat_map(|(_, path)| std::env::split_paths(&path).collect::<Vec<_>>())
        .filter(|folder| folder.is_absolute());
    extra.chain(system)
}

fn modified(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|found| found.modified()).ok()
}

/// The file that this command runs in this folder, if it is the program that its plugin means.
fn its_file(dir: &Path, command: &str, skip: &[Skip]) -> Option<PathBuf> {
    runnable(dir, command).filter(|_| !is_other(dir, skip))
}

#[cfg(unix)]
fn runnable(dir: &Path, command: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let file = dir.join(command);
    let found = std::fs::metadata(&file).ok()?;
    (found.is_file() && found.permissions().mode() & 0o111 != 0).then_some(file)
}

/// With its ending, without which nothing is a program on Windows: npm, pnpm and others put a script
/// for `sh` beside it that has none, and that is what a whole path without an ending would start.
#[cfg(windows)]
fn runnable(dir: &Path, command: &str) -> Option<PathBuf> {
    let mut all =
        ["exe", "cmd", "bat", "ps1"].iter().map(|end| dir.join(format!("{command}.{end}")));
    all.find(|file| file.is_file())
}

/// What lies in this folder by the name of a program isn't that one, as its plugin says.
fn is_other(dir: &Path, skip: &[Skip]) -> bool {
    let there = |start: &str| {
        let begins = |entry: std::io::Result<std::fs::DirEntry>| {
            entry.is_ok_and(|it| it.file_name().as_encoded_bytes().starts_with(start.as_bytes()))
        };
        std::fs::read_dir(dir).is_ok_and(|mut entries| entries.any(begins))
    };
    skip.iter().any(|skip| {
        skip.folder.as_ref().is_none_or(|folder| dir.ends_with(folder))
            && skip.beside.as_ref().is_none_or(|file| dir.join(file).is_file())
            && !skip.unless.as_deref().is_some_and(there)
    })
}

fn seen_file() -> PathBuf {
    paths::root().join("apps.json")
}

fn read_seen() -> Option<Seen> {
    serde_json::from_slice(&std::fs::read(seen_file()).ok()?).ok()
}

fn write_seen(seen: &Seen) {
    let file = seen_file();
    let Ok(bytes) = serde_json::to_vec(seen) else { return };
    if std::fs::write(&file, bytes).is_ok() {
        let _ = system::make_private(&file);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::its_file;
    use crate::plugins;
    use std::path::Path;

    fn runs(dir: &Path, command: &str) -> bool {
        let app = plugins::for_command(command).unwrap();
        its_file(dir, command, &app.program.skip).is_some()
    }

    #[test]
    fn a_whole_path_names_the_file_that_windows_can_run() {
        let npm = std::env::temp_dir().join(format!("kr-npm-{}", std::process::id()));
        std::fs::create_dir_all(&npm).unwrap();
        for name in ["claude", "claude.ps1", "claude.cmd"] {
            std::fs::write(npm.join(name), "").unwrap();
        }
        assert_eq!(its_file(&npm, "claude", &[]), Some(npm.join("claude.cmd")));
        std::fs::remove_dir_all(&npm).unwrap();
    }

    #[test]
    fn what_windows_and_git_bring_along_is_not_offered() {
        let root = std::env::temp_dir().join(format!("kr-store-{}", std::process::id()));
        let apps = root.join("WindowsApps");
        std::fs::create_dir_all(&apps).unwrap();
        for name in ["python3.exe", "nano.exe"] {
            std::fs::write(apps.join(name), "").unwrap();
        }
        assert!(runs(&apps, "nano") && !runs(&apps, "python3"));
        std::fs::create_dir(apps.join("PythonSoftwareFoundation.Python.3.13_qbz5n2kfra8p0"))
            .unwrap();
        assert!(runs(&apps, "python3"));
        std::fs::write(apps.join("tig.exe"), "").unwrap();
        assert!(runs(&apps, "tig"));
        std::fs::write(apps.join("git.exe"), "").unwrap();
        assert!(!runs(&apps, "tig"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
