// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The files that a turn made for the person, such as a chart or a script, so that they open on a
//! phone. What an edit tool wrote shows as an edit already. Keys and `.env` files stay on the
//! computer.

use crate::hub::Cx;
use crate::really::away;
use crate::system;
use crate::{link, paths};
use kr_wire::What;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The most files of one turn.
const MOST: usize = 5;
/// The most entries of the folder that are looked at.
const ENTRIES: usize = 4000;
/// Some disks keep a file's time only to two seconds.
pub const COARSE: Duration = Duration::from_secs(2);

/// What a person opens to look at, taken also when only a command or the folder shows it. A file of
/// another kind, such as a script, is taken when the reply names it.
const WANTED: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "svg", "bmp", "tif", "tiff", "pdf", "html", "htm",
    "md", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "pages",
    "numbers", "epub", "csv", "tsv", "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "zst", "mp3",
    "wav", "m4a", "aac", "flac", "ogg", "opus", "aiff", "mp4", "mov", "m4v", "webm", "mkv", "avi",
];

/// Endings of files that hold keys or settings with keys.
const SECRET: &[&str] =
    &["env", "pem", "key", "p8", "p12", "pfx", "jks", "keystore", "ppk", "kdbx", "asc", "gpg"];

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
            let files = found(&made, true);
            files.iter().map(|path| link::file_ref(&path.to_string_lossy())).collect::<Vec<_>>()
        };
        let files = system::aside(found).await.unwrap_or_default();
        for (number, file) in files.into_iter().enumerate() {
            cx.put(format!("made-{turn}-{number}"), What::File { file });
        }
    });
}

/// The files that a turn made which is read back from a conversation: those that its reply and its
/// commands name and that were last changed before it was over, at `until`. What a turn only read
/// may have changed since, and what else is new in the folder says nothing about it.
pub fn named_in(turn: &Turn, until: SystemTime) -> Vec<PathBuf> {
    let mut files = found(turn, false);
    let changed = |path: &PathBuf| path.metadata().and_then(|found| found.modified());
    files.retain(|path| changed(path).is_ok_and(|at| at <= until + COARSE));
    files
}

/// The files that the reply names, then those that the commands name, then, with `look`, what is new
/// at the top of the folder after commands ran there.
fn found(turn: &Turn, look: bool) -> Vec<PathBuf> {
    let home = paths::home();
    let mut seen: HashSet<PathBuf> = turn.shown.iter().map(|path| real(path)).collect();
    let mut files = Vec::new();
    let mut add = |path: PathBuf, said: bool| {
        if files.len() < MOST && fresh(&path, turn, said) && seen.insert(real(&path)) {
            files.push(path);
        }
    };
    for name in named(&turn.reply) {
        add(resolve(name, &turn.folder, &home), true);
    }
    for target in links(&turn.reply) {
        add(resolve(&decoded(target), &turn.folder, &home), true);
    }
    for (command, folder) in &turn.ran {
        for word in words(command) {
            add(resolve(word, folder, &home), false);
        }
    }
    // A script writes files that its command doesn't name. In a home folder, others write too.
    if look && !turn.ran.is_empty() && !home.starts_with(&turn.folder) {
        for path in latest(&turn.folder, turn.since) {
            add(path, false);
        }
    }
    files
}

/// What may be a path in what was written: whole links and backquoted pieces, which may have
/// spaces, then single words.
fn named(reply: &str) -> impl Iterator<Item = &str> {
    let quoted = reply.split('`').skip(1).step_by(2).filter(|piece| !piece.contains('\n'));
    links(reply).chain(quoted).chain(words(reply))
}

/// Where the Markdown links of a reply point, as they are written.
fn links(reply: &str) -> impl Iterator<Item = &str> {
    reply.split("](").skip(1).filter_map(|rest| {
        let target = &rest[..rest.find(')')?];
        Some(target.trim_start_matches('<').trim_end_matches('>'))
    })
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

/// The same file has one name here, however it was written. One on another computer isn't asked.
fn real(path: &Path) -> PathBuf {
    let real = (!away(path)).then(|| std::fs::canonicalize(path));
    real.and_then(Result::ok).unwrap_or_else(|| path.to_owned())
}

/// Whether the file holds a key, going by its name or by what it begins with.
fn secret(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
    let name = name.unwrap_or_default();
    let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
    let ssh = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|key| name == *key);
    let mut start = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(8192).read_to_end(&mut start));
    ssh || SECRET.contains(&ending)
        || read.is_ok() && start.windows(16).any(|part| part == b"PRIVATE KEY-----")
}

/// A normal file that changed during the turn, isn't a tool's own and holds no key. `said`: the
/// reply names it, so it may be of any kind.
fn fresh(path: &Path, turn: &Turn, said: bool) -> bool {
    let hidden = |part: &std::ffi::OsStr| part.to_string_lossy().starts_with('.');
    let wanted = extension(path).is_some();
    if !(wanted || said) || path.file_name().is_none_or(hidden) || away(path) {
        return false;
    }
    // Only what lies below the folder: the folder itself may be in one of these.
    let below = path.strip_prefix(&turn.folder).unwrap_or(path);
    let tools = below.components().any(|part| SKIPPED.iter().any(|name| part.as_os_str() == *name));
    // Of other kinds, nothing that is kept out of sight: sign-ins live in hidden folders.
    let kept_away = !wanted && below.components().any(|part| hidden(part.as_os_str()));
    !tools
        && !kept_away
        && path.metadata().is_ok_and(|found| {
            found.is_file() && found.modified().is_ok_and(|at| at >= before(turn.since))
        })
        && !secret(path)
}

/// The earliest time a file may carry and count as changed since `since`. A file can carry any
/// time at all, so the start is moved back and nothing is added to the file's.
fn before(since: SystemTime) -> SystemTime {
    since.checked_sub(COARSE).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// What changed at the top of the folder since the turn began, oldest first.
fn latest(folder: &Path, since: SystemTime) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().take(ENTRIES).flatten();
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .map(|entry| entry.path())
        .filter(|path| extension(path).is_some())
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .filter(|(at, _)| *at >= before(since))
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
        let mut turn = turn(&folder, &reply);
        // An edit shows already.
        turn.shown.push(folder.join("main.rs"));
        let found = found(&turn, true);
        assert_eq!(names(&found), ["b.html", "my report.pdf", "a.png", "c d.csv", "e.zip"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn reads_an_encoded_link_and_outlives_a_file_from_the_end_of_time() {
        let folder = folder("odd");
        std::fs::write(folder.join("my report.pdf"), "x").expect("a file");
        std::fs::write(folder.join("later.png"), "x").expect("a file");
        let file = std::fs::File::options().write(true).open(folder.join("later.png"));
        let end = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(i64::MAX as u64));
        // Not every disk takes such a time.
        let _ = file.expect("opens").set_modified(end.unwrap_or_else(SystemTime::now));
        let mut turn = turn(&folder, "Here is [the report](my%20report.pdf).");
        turn.ran.push(("make later.png".into(), folder.clone()));
        assert_eq!(names(&found(&turn, true)), ["my report.pdf", "later.png"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn takes_any_kind_that_the_reply_names_but_no_key() {
        let folder = folder("kinds");
        std::fs::create_dir_all(folder.join(".aws")).expect("a folder");
        let files = ["wordcount.py", "sample.txt", "Makefile", "prod.env", ".env", "server.pem"];
        for file in files.into_iter().chain(["id_ed25519", ".aws/credentials"]) {
            std::fs::write(folder.join(file), "x").expect("a file");
        }
        let key = "-----BEGIN PRIVATE KEY-----\nx\n";
        std::fs::write(folder.join("account.json"), key).expect("a file");
        let reply = "I made wordcount.py, sample.txt and `Makefile`. Not for you: prod.env, .env, \
                     server.pem, id_ed25519, .aws/credentials and account.json.";
        let turn = turn(&folder, reply);
        assert_eq!(names(&found(&turn, true)), ["Makefile", "wordcount.py", "sample.txt"]);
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
        assert!(found(&turn, true).is_empty(), "no command ran");
        turn.ran.push(("python3 chart.py".into(), folder.clone()));
        turn.shown.push(folder.join("./edited.md"));
        assert_eq!(names(&found(&turn, true)), ["chart.png"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn leaves_out_of_a_past_turn_what_changed_after_it() {
        let folder = folder("past");
        std::fs::write(folder.join("report.md"), "x").expect("a file");
        std::fs::write(folder.join("read.md"), "x").expect("a file");
        std::fs::write(folder.join("new.png"), "x").expect("a file");
        let hour = Duration::from_secs(3600);
        let file = std::fs::File::options().write(true).open(folder.join("report.md"));
        file.expect("opens").set_modified(SystemTime::now() - hour).expect("older");
        let mut turn = turn(&folder, "I wrote report.md.");
        turn.since = SystemTime::now() - hour - Duration::from_secs(1);
        turn.ran.push(("cat read.md".into(), folder.clone()));
        let until = SystemTime::now() - hour + Duration::from_secs(1);
        assert_eq!(names(&named_in(&turn, until)), ["report.md"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }
}
