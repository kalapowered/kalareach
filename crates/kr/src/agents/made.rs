// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The files that a turn made for the person, such as a chart or a report, so that they open on a
//! phone. What an edit tool wrote shows as an edit already.

use crate::hub::Cx;
use crate::system;
use crate::{link, paths};
use kr_wire::What;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The most files of one turn.
const MOST: usize = 5;
/// The most entries of the folder that are looked at.
const ENTRIES: usize = 4000;
/// Some disks keep a file's time only to two seconds.
const COARSE: Duration = Duration::from_secs(2);

/// What a person opens to look at. Code, logs and keys are not among them.
const WANTED: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "svg", "bmp", "tif", "tiff", "pdf", "html", "htm",
    "md", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "pages",
    "numbers", "epub", "csv", "tsv", "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "zst", "mp3",
    "wav", "m4a", "aac", "flac", "ogg", "opus", "aiff", "mp4", "mov", "m4v", "webm", "mkv", "avi",
];

/// Folders whose files are a tool's business.
const SKIPPED: &[&str] =
    &[".git", "node_modules", "target", "__pycache__", ".cache", "cache", "Caches"];

/// What a turn did, as far as its files go.
pub struct Turn {
    /// The conversation's folder.
    pub folder: PathBuf,
    /// When it began.
    pub since: SystemTime,
    /// What the agent wrote to the person.
    pub reply: String,
    /// The commands that it ran, each with the folder that it ran in.
    pub ran: Vec<(String, PathBuf)>,
    /// The files that the conversation shows already, by their edits and pictures.
    pub shown: Vec<PathBuf>,
}

/// Puts the turn's files into the conversation, under ids that begin with `turn`.
pub fn show(cx: &Cx, turn: &str, made: Turn) {
    let (cx, turn) = (cx.clone(), turn.to_owned());
    tokio::spawn(async move {
        // A disk on a server may not answer, and macOS may ask the person first.
        let found = move || {
            let files = found(&made);
            files.iter().map(|path| link::file_ref(&path.to_string_lossy())).collect::<Vec<_>>()
        };
        let files = system::aside(found).await.unwrap_or_default();
        for (number, file) in files.into_iter().enumerate() {
            cx.put(format!("made-{turn}-{number}"), What::File { file });
        }
    });
}

/// The files that the reply names, then those that the commands name, then what is new at the top of
/// the folder after commands ran there.
fn found(turn: &Turn) -> Vec<PathBuf> {
    let home = paths::home();
    let mut seen: HashSet<PathBuf> = turn.shown.iter().map(|path| real(path)).collect();
    let mut files = Vec::new();
    let mut add = |path: PathBuf| {
        if files.len() < MOST && fresh(&path, turn) && seen.insert(real(&path)) {
            files.push(path);
        }
    };
    for name in named(&turn.reply) {
        add(resolve(name, &turn.folder, &home));
    }
    for (command, folder) in &turn.ran {
        for word in words(command) {
            add(resolve(word, folder, &home));
        }
    }
    // A script writes files that its command doesn't name. In a home folder, others write too.
    if !turn.ran.is_empty() && !home.starts_with(&turn.folder) {
        for path in latest(&turn.folder, turn.since) {
            add(path);
        }
    }
    files
}

/// What may be a path in what was written: whole links and backquoted pieces, which may have
/// spaces, then single words.
fn named(reply: &str) -> impl Iterator<Item = &str> {
    let links = reply.split("](").skip(1).filter_map(|rest| {
        let target = &rest[..rest.find(')')?];
        Some(target.trim_start_matches('<').trim_end_matches('>'))
    });
    let quoted = reply.split('`').skip(1).step_by(2).filter(|piece| !piece.contains('\n'));
    links.chain(quoted).chain(words(reply))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "'\"`()[]{}<>|;&=,*".contains(c))
        .map(|word| word.trim_end_matches(['.', ':', '!', '?']))
        .filter(|word| !word.is_empty())
}

/// Where a name points, from `folder`. A web address points nowhere here.
fn resolve(name: &str, folder: &Path, home: &Path) -> PathBuf {
    let name = match name.strip_prefix("file://") {
        Some(address) => decoded(address.strip_prefix("localhost").unwrap_or(address)),
        None if name.contains("://") => return PathBuf::new(),
        None => name.to_owned(),
    };
    // "report.html:12" names a line of it.
    let mut name = name.as_str();
    while let Some((before, line)) = name.rsplit_once(':')
        && !line.is_empty()
        && line.bytes().all(|byte| byte.is_ascii_digit())
    {
        name = before;
    }
    let path = match name.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => folder.join(name),
    };
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
    }
    plain
}

/// `%20` and the like, as a `file://` address writes them.
fn decoded(address: &str) -> String {
    let mut bytes = Vec::with_capacity(address.len());
    let mut rest = address.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = (first == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|two| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok());
        bytes.push(code.unwrap_or(first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn extension(path: &Path) -> Option<&'static str> {
    let ending = path.extension()?.to_str()?.to_ascii_lowercase();
    WANTED.iter().find(|wanted| **wanted == ending).copied()
}

/// The same file has one name here, however it was written.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// A normal file of a wanted kind that changed during the turn and isn't a tool's own.
fn fresh(path: &Path, turn: &Turn) -> bool {
    let hidden = path.file_name().is_none_or(|name| name.to_string_lossy().starts_with('.'));
    if extension(path).is_none() || hidden || system::elsewhere(path) {
        return false;
    }
    // Only what lies below the folder: the folder itself may be in one of these.
    let below = path.strip_prefix(&turn.folder).unwrap_or(path);
    let tools = below.components().any(|part| SKIPPED.iter().any(|name| part.as_os_str() == *name));
    !tools
        && path.metadata().is_ok_and(|found| {
            found.is_file() && found.modified().is_ok_and(|at| at + COARSE >= turn.since)
        })
}

/// What changed at the top of the folder since the turn began, oldest first.
fn latest(folder: &Path, since: SystemTime) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().take(ENTRIES).flatten();
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .map(|entry| entry.path())
        .filter(|path| extension(path).is_some())
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .filter(|(at, _)| *at + COARSE >= since)
        .collect();
    files.sort();
    files.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kr-made-{name}-{}", std::process::id()));
        std::fs::create_dir_all(path.join("node_modules")).expect("a folder");
        path
    }

    fn turn(folder: &Path, reply: &str) -> Turn {
        Turn {
            folder: folder.to_owned(),
            since: SystemTime::now() - Duration::from_secs(1),
            reply: reply.to_owned(),
            ran: Vec::new(),
            shown: Vec::new(),
        }
    }

    fn names(files: &[PathBuf]) -> Vec<String> {
        let name =
            |path: &PathBuf| path.file_name().map(|name| name.to_string_lossy().into_owned());
        files.iter().filter_map(name).collect()
    }

    #[test]
    fn takes_what_the_reply_names() {
        let folder = folder("reply");
        let files = ["a.png", "my report.pdf", "b.html", "c d.csv", "e.zip", "main.rs"];
        for file in files.into_iter().chain(["node_modules/x.png"]) {
            std::fs::write(folder.join(file), "x").expect("a file");
        }
        let full = folder.join("e.zip");
        let reply = format!(
            "Saved **a.png**, `my report.pdf` and [the page](b.html:3).\nThe table is at \
             file://{}/c%20d.csv and the rest at {}. I changed main.rs, gone.png and \
             node_modules/x.png. See https://example.com/a.png",
            folder.display(),
            full.display()
        );
        let found = found(&turn(&folder, &reply));
        assert_eq!(names(&found), ["b.html", "my report.pdf", "a.png", "c d.csv", "e.zip"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn takes_what_commands_wrote_and_nothing_older_or_shown() {
        let folder = folder("ran");
        std::fs::write(folder.join("old.png"), "x").expect("a file");
        let old = std::fs::File::options().write(true).open(folder.join("old.png")).expect("opens");
        old.set_modified(SystemTime::now() - Duration::from_secs(60)).expect("older");
        std::fs::write(folder.join("chart.png"), "x").expect("a file");
        std::fs::write(folder.join("edited.md"), "x").expect("a file");
        let mut turn = turn(&folder, "Done: old.png.");
        assert!(found(&turn).is_empty(), "no command ran");
        turn.ran.push(("python3 chart.py".into(), folder.clone()));
        turn.shown.push(folder.join("./edited.md"));
        assert_eq!(names(&found(&turn)), ["chart.png"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }
}
