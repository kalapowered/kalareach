// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The places that macOS asks about before a program may open them. What runs in a session that the
//! main process started counts as `kr`, so the question names `kr`, and the program waits until
//! somebody at the Mac answers it. Elsewhere nothing here does anything.

use crate::paths;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

/// The folders that nearly everybody has files in.
const USUAL: [&str; 3] = ["Documents", "Desktop", "Downloads"];

/// A file or folder that no question holds opens well before this.
const AT_ONCE: Duration = Duration::from_secs(2);

/// How many threads may be held at once, far more than a person causes. Somebody who asks again and
/// again while a question is on the screen mustn't use up every thread of the main process.
const MOST_HELD: usize = 256;
static HELD: AtomicUsize = AtomicUsize::new(0);

#[derive(PartialEq, Eq)]
enum Access {
    Open,
    /// The person said no.
    Refused,
    /// macOS has a question on the screen.
    Asking,
}

/// Has macOS ask about the usual folders, one after the other. Call it while the person is at the
/// computer. Says whether a question is on the screen now.
pub async fn ask_for_folders() -> bool {
    cfg!(target_os = "macos")
        && access(USUAL.map(|name| paths::home().join(name)).to_vec()).await == Access::Asking
}

/// Why a command waits or failed: it runs in, or names, a place that may not be opened. `failed`
/// says which of the two it is. In a terminal's window macOS asks about the terminal, and `ours` is
/// false: then only the folders that `kr` was asked about at pairing are tried, so that trying adds
/// no question of its own. While a question about one of them is up, `kr` waits for it too.
pub async fn why_no_folder(folder: &Path, line: &str, failed: bool, ours: bool) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // Looking for them reads the disk, and a disk on a server may not answer.
    let (folder, line) = (folder.to_path_buf(), line.to_owned());
    let places = aside(move || places(&paths::home(), &folder, &line)).await?;
    let asked = USUAL.map(|name| paths::home().join(name));
    for (place, name) in places.into_iter().filter(|(place, _)| ours || asked.contains(place)) {
        match access(vec![place]).await {
            Access::Asking if !failed => {
                return Some(format!(
                    "This waits to open {name}. Somebody has to click Allow on the computer's \
                     screen, once."
                ));
            }
            Access::Refused if failed => {
                return Some(format!(
                    "macOS doesn't let kr open {name}. To change that, on the Mac open System \
                     Settings, Privacy & Security, Files & Folders, and turn it on for kr."
                ));
            }
            _ => {}
        }
    }
    None
}

/// Does something with a file or folder on a thread of its own. A question can hold it for hours,
/// which the main process must neither wait for nor end late for. `None` while it is held: the
/// thread goes on when somebody answers.
pub async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if HELD.fetch_add(1, Ordering::Relaxed) >= MOST_HELD {
        HELD.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    let (done, made) = oneshot::channel();
    let thread = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        // Nobody may be left to take it, and closing it can hang too.
        let _ = done.send(work());
        HELD.fetch_sub(1, Ordering::Relaxed);
    });
    if thread.is_err() {
        HELD.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    timeout(AT_ONCE, made).await.ok()?.ok()
}

async fn access(folders: Vec<PathBuf>) -> Access {
    let refused = aside(move || {
        // EPERM is macOS saying no. A folder that its own permissions close says something else.
        folders
            .iter()
            .filter(|folder| std::fs::read_dir(folder).is_err_and(|e| e.raw_os_error() == Some(1)))
            .count()
    });
    match refused.await {
        Some(0) => Access::Open,
        Some(_) => Access::Refused,
        None => Access::Asking,
    }
}

/// The places that macOS asks about which a command reaches for, each with what to call it.
fn places(home: &Path, folder: &Path, line: &str) -> Vec<(PathBuf, String)> {
    let words = line.split([' ', '\t', ';', '|', '&', '<', '>', '(', ')', '=']);
    let named = words.filter_map(|word| {
        let word = word.trim_matches(['"', '\'']);
        let under_home = ["~", "$HOME", "${HOME}"].iter().find_map(|start| {
            let rest = word.strip_prefix(start)?;
            (rest.is_empty() || rest.starts_with('/'))
                .then(|| home.join(rest.trim_start_matches('/')))
        });
        (!word.is_empty() && !word.starts_with('-'))
            .then(|| under_home.unwrap_or_else(|| folder.join(word)))
    });
    let mut places: Vec<(PathBuf, String)> = Vec::new();
    for path in named.chain([folder.to_path_buf()]) {
        if let Some(place) = place(home, &resolved(&path))
            && !places.contains(&place)
        {
            places.push(place);
        }
    }
    places
}

/// The place that a path is in, if macOS asks about that one.
fn place(home: &Path, path: &Path) -> Option<(PathBuf, String)> {
    let part = |path: &Path, at: usize| {
        path.components().nth(at).map(|part| part.as_os_str().to_string_lossy().into_owned())
    };
    if let Ok(rest) = path.strip_prefix(home) {
        let first = part(rest, 0)?;
        if USUAL.contains(&first.as_str()) {
            return Some((home.join(&first), format!("your {first} folder")));
        }
        return match (first.as_str(), part(rest, 1)?.as_str()) {
            ("Library", "Mobile Documents") => {
                Some((home.join("Library/Mobile Documents"), "iCloud Drive".to_owned()))
            }
            ("Library", "CloudStorage") => {
                let name = part(rest, 2)?;
                let place = home.join("Library/CloudStorage").join(&name);
                Some((place, format!("the folder {name}")))
            }
            _ => None,
        };
    }
    let name = part(path.strip_prefix("/Volumes").ok()?, 0)?;
    let place = Path::new("/Volumes").join(&name);
    // The computer's own disk is there too, as a link.
    let disk = std::fs::symlink_metadata(&place).is_ok_and(|found| !found.is_symlink());
    disk.then(|| (place, format!("the disk {name}")))
}

/// Without `.` and `..`, and without looking at the disk, which could bring up the question.
fn resolved(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
    }
    resolved
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn finds_the_places_that_a_command_reaches_for() {
        let home = Path::new("/Users/riley");
        let named = |folder: &str, line: &str| {
            places(home, Path::new(folder), line).into_iter().map(|p| p.1).collect::<Vec<_>>()
        };
        assert_eq!(
            named("/Users/riley", "ls ~/Desktop 'Documents/a'"),
            ["your Desktop folder", "your Documents folder"]
        );
        assert_eq!(named("/Users/riley/Downloads/x", "make"), ["your Downloads folder"]);
        assert_eq!(named("/Users/riley/Documents", "cd .."), ["your Documents folder"]);
        assert!(named("/Users/riley", "git status -s").is_empty());
        assert!(named("/tmp", "cat ../Users/nobody/Desktop").is_empty());
    }
}
