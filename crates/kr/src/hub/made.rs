// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The files that a turn made for the person, such as a chart or a script, so that they open on a
//! phone. What an edit tool wrote shows as an edit already. Keys and `.env` files stay on the
//! computer.

mod runs;

use crate::hub::Cx;
use crate::really::away;
use crate::system;
use crate::{link, paths, shells};
use aho_corasick::AhoCorasick;
use kr_wire::What;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc;

/// The most files of one turn, the newest.
const MOST: usize = 5;
/// Some disks keep a file's time only to two seconds.
pub const COARSE: Duration = Duration::from_secs(2);
/// How far a file's time may lie before the moment that it was written: the system's clock for
/// files goes in small steps. No agent names a file this soon after it has seen it. On a disk that
/// keeps whole seconds a file that was made at once can be lost, which is better than to show one
/// of somebody else's.
const STEP: Duration = Duration::from_millis(100);

/// What a person opens to look at, taken also when only a command or a script names it. A file of
/// another kind, such as a script, is taken when the reply names it.
const WANTED: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "svg", "bmp", "tif", "tiff", "pdf", "html", "htm",
    "md", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "pages",
    "numbers", "epub", "csv", "tsv", "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "zst", "mp3",
    "wav", "m4a", "aac", "flac", "ogg", "opus", "aiff", "mp4", "mov", "m4v", "webm", "mkv", "avi",
];

/// The longest script that is read for the names in it.
const SCRIPT: u64 = 256 * 1024;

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
    /// What its commands name, and what it wrote with an edit tool.
    pub named: Vec<Named>,
    /// The files that the conversation shows already, by their edits and pictures. A command runs
    /// scripts among them, so an edit is noted before the command that comes after it.
    pub shown: Vec<PathBuf>,
}

/// A name in a command or in a text that an edit tool wrote.
#[derive(Debug, PartialEq)]
pub struct Named {
    name: String,
    /// Where it points from.
    folder: PathBuf,
    /// When the agent gave the command or the text. What came of it changed later. A file that was
    /// there before is somebody else's, or was only read: `unzip -l photos.zip`.
    at: SystemTime,
    /// It is a script that the turn edited, and what counts are the names in it: "Make the bars
    /// blue" changes a line of plot.py that doesn't say chart.png.
    script: bool,
    /// The file whose text has the name. It counts once a command runs that file: a line of
    /// .gitignore makes nothing, and a program may be at work in another window.
    of: Option<PathBuf>,
}

/// The files that a turn edited. A long turn has thousands, and as many commands: so all are looked
/// for at once.
pub struct Edited<'a> {
    paths: &'a [PathBuf],
    names: AhoCorasick,
}

impl Edited<'_> {
    pub fn new(paths: &[PathBuf]) -> Edited<'_> {
        let names = AhoCorasick::new(paths.iter().map(|path| end(path)));
        Edited { paths, names: names.expect("the names of one message are not too many") }
    }

    /// Those whose name can be in this command, whatever quotes or backslashes stand in it.
    fn maybe_in(&self, command: &str) -> Vec<&PathBuf> {
        let found = self.names.find_overlapping_iter(command);
        let found: BTreeSet<_> = found.map(|name| name.pattern().as_usize()).collect();
        found.into_iter().map(|number| &self.paths[number]).collect()
    }
}

/// The end of a file's name, as far back as no shell needs quotes.
fn end(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let special = |c: char| c.is_ascii() && !shells::plain(c.encode_utf8(&mut [0; 4]));
    name.rsplit(special).next().unwrap_or_default().to_owned()
}

/// The names in a command that began `at` in `folder`, and the scripts that it runs among those
/// that the turn has `edited`. One that it only reads or commits may be at work in another window.
/// `shell` is the name of the one that ran it, where the agent says so.
pub fn in_command(
    command: &str,
    shell: Option<&str>,
    folder: &Path,
    at: SystemTime,
    edited: &Edited,
) -> Vec<Named> {
    // The shell cuts a command into words, which takes longer than to see that none is meant.
    let edited = edited.maybe_in(command);
    let ran = if edited.is_empty() { Vec::new() } else { runs::scripts(command, shell) };
    let scripts = edited.into_iter().filter(|path| runs::is_one(&ran, path));
    let scripts = scripts.map(|path| Named::new(&path.to_string_lossy(), folder, at, true));
    wanted(command).map(|name| Named::new(name, folder, at, false)).chain(scripts).collect()
}

impl Named {
    fn new(name: &str, folder: &Path, at: SystemTime, script: bool) -> Named {
        let (name, folder) = (name.to_owned(), folder.to_owned());
        Named { name, folder, at, script, of: None }
    }
}

/// The names in a script that is written `at`, such as "chart.png" in plot.py. They point from
/// `folder`, where it is likely to run, or from its own. A page or a table is opened and not run,
/// so what it names it hasn't made.
pub fn in_text(path: &Path, text: &str, folder: &Path, at: SystemTime) -> Vec<Named> {
    if extension(path).is_some() {
        return Vec::new();
    }
    let path = folder.join(path);
    let mut once = HashSet::new();
    let names: Vec<_> = wanted(text).filter(|name| once.insert(*name)).collect();
    let from =
        |folder: &Path| names.iter().map(|name| Named::new(name, folder, at, false)).collect();
    let mut named: Vec<Named> = from(folder);
    if let Some(own) = path.parent().filter(|own| *own != folder) {
        named.extend::<Vec<_>>(from(own));
    }
    named.iter_mut().for_each(|named| named.of = Some(path.clone()));
    named
}

/// Puts the turn's files into the conversation, under ids that begin with `turn`, and says when they
/// are there. `made` may take its time.
pub fn show(
    cx: &Cx,
    turn: &str,
    made: impl FnOnce() -> Turn + Send + 'static,
    done: impl FnOnce() + Send + 'static,
) {
    let (cx, turn) = (cx.clone(), turn.to_owned());
    tokio::spawn(async move {
        let (one, mut found) = mpsc::unbounded_channel();
        // A disk on a server may not answer, and macOS may ask the person first.
        let all = system::aside(move || {
            find(&made(), |path, at| {
                let _ = one.send((at, link::file_ref(&path.to_string_lossy())));
            });
        });
        if all.await.is_none() {
            tracing::warn!("couldn't look for all files that a turn made: the newest count");
        }
        let mut files: Vec<_> = std::iter::from_fn(|| found.try_recv().ok()).collect();
        files.sort_by_key(|(at, _)| *at);
        for (number, (_, file)) in files.into_iter().enumerate() {
            cx.put(format!("made-{turn}-{number}"), What::File { file });
        }
        done();
    });
}

/// The files that a turn made which is read back from a conversation: those that it names and that
/// were last changed before it was over, at `until`. What a turn only read may have changed since.
pub fn named_in(turn: &Turn, until: SystemTime) -> Vec<PathBuf> {
    let mut files = found(turn);
    let changed = |path: &PathBuf| path.metadata().and_then(|found| found.modified());
    files.retain(|path| changed(path).is_ok_and(|at| at <= until + COARSE));
    files
}

/// All of them, in the order in which the turn named them, those of its reply first.
fn found(turn: &Turn) -> Vec<PathBuf> {
    let mut files = Vec::new();
    find(turn, |path, at| files.push((at, path)));
    files.sort_by_key(|(at, _)| *at);
    files.into_iter().map(|(_, path)| path).collect()
}

/// Finds the files that the reply names, then those that the commands and scripts name, the newest
/// first, and says when they were named. What else is new in the folder says nothing: the person and
/// other programs write there too. What a command printed doesn't count either: a listing, or the
/// log of another program, names their files in the same words as "Saved chart.png".
fn find(turn: &Turn, mut is: impl FnMut(PathBuf, Option<SystemTime>)) {
    let home = paths::home();
    let mut seen: HashSet<PathBuf> = turn.shown.iter().map(|path| real(path)).collect();
    let mut left = MOST;
    let mut add = |path: PathBuf, named: Option<SystemTime>| {
        if left > 0 && fresh(&path, turn, named) && seen.insert(real(&path)) {
            left -= 1;
            is(path, named);
        }
    };
    for name in named(&turn.reply) {
        add(resolve(name, &turn.folder, &home), None);
    }
    for target in links(&turn.reply) {
        add(resolve(&decoded(target), &turn.folder, &home), None);
    }
    let mut all: Vec<_> = turn.named.iter().collect();
    all.sort_by_key(|named| Reverse(named.at));
    let (scripts, plain): (Vec<_>, Vec<_>) = all.into_iter().partition(|named| named.script);
    // A long turn names the same files thousands of times.
    let mut known = HashMap::new();
    let mut real_once =
        |path| known.entry(path).or_insert_with_key(|path: &PathBuf| real(path)).clone();
    let (mut first_run, mut last_run) = (HashMap::new(), HashMap::new());
    for run in &scripts {
        last_run.entry(real_once(turn.folder.join(&run.name))).or_insert(run.at);
        first_run.insert((&run.name, &run.folder), run.at);
    }
    let mut run_since =
        |path: &PathBuf, at| last_run.get(&real_once(path.clone())).is_some_and(|run| *run >= at);
    for named in plain {
        if named.of.as_ref().is_none_or(|path| run_since(path, named.at)) {
            add(resolve(&named.name, &named.folder, &home), Some(named.at));
        }
    }
    // Run again and again, it is read once: what came of a later run came after the first, too.
    for Named { name, folder, .. } in scripts {
        let Some(at) = first_run.remove(&(name, folder)) else { continue };
        let path = turn.folder.join(name);
        for Named { name, folder, at, .. } in
            in_text(&path, &script(&path, &turn.folder), folder, at)
        {
            add(resolve(&name, &folder, &home), Some(at));
        }
    }
}

/// What a script in the conversation's folder says now.
fn script(path: &Path, folder: &Path) -> String {
    let near = !away(path) && real(path).starts_with(real(folder));
    let short = |path: &Path| path.metadata().is_ok_and(|is| is.is_file() && is.len() <= SCRIPT);
    let text = (near && short(path)).then(|| std::fs::read(path).ok()).flatten();
    String::from_utf8_lossy(&text.unwrap_or_default()).into_owned()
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

/// What may name a file of a wanted kind: single words, then what stands in quotes, which may have
/// spaces.
fn wanted(text: &str) -> impl Iterator<Item = &str> {
    let quoted = text.lines().flat_map(|line| line.split(['"', '\'', '`']).skip(1));
    // In `python3 -c "save(\"chart.png\")"` a name ends before the backslash of its quote.
    let names = words(text).chain(quoted).map(|name| name.trim_end_matches('\\'));
    names.filter(|name| extension(Path::new(name)).is_some())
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

/// A normal file that changed during the turn, isn't a tool's own and holds no key. `named`: when
/// a command or a script named it. Where the reply names it, it may be of any kind.
fn fresh(path: &Path, turn: &Turn, named: Option<SystemTime>) -> bool {
    let hidden = |part: &std::ffi::OsStr| part.to_string_lossy().starts_with('.');
    let wanted = extension(path).is_some();
    if !(wanted || named.is_none()) || path.file_name().is_none_or(hidden) || away(path) {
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
            found.is_file()
                && found.modified().is_ok_and(|changed| {
                    changed >= before(turn.since, COARSE)
                        && named.is_none_or(|at| changed >= before(at, STEP))
                })
        })
        && !secret(path)
}

/// The earliest time a file may carry and count as changed since `since`. A file can carry any
/// time at all, so the start is moved back and nothing is added to the file's.
fn before(since: SystemTime, by: Duration) -> SystemTime {
    since.checked_sub(by).unwrap_or(SystemTime::UNIX_EPOCH)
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
            named: Vec::new(),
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
        let found = found(&turn);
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
        turn.named = in_command("make later.png", None, &folder, turn.since, &Edited::new(&[]));
        assert_eq!(names(&found(&turn)), ["my report.pdf", "later.png"]);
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
        assert_eq!(names(&found(&turn)), ["Makefile", "wordcount.py", "sample.txt"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn takes_what_commands_name_and_nothing_older_or_shown() {
        let folder = folder("ran");
        std::fs::write(folder.join("old.png"), "x").expect("a file");
        let old = std::fs::File::options().write(true).open(folder.join("old.png")).expect("opens");
        old.set_modified(SystemTime::now() - Duration::from_secs(60)).expect("older");
        std::fs::write(folder.join("chart.png"), "x").expect("a file");
        std::fs::write(folder.join("edited.md"), "x").expect("a file");
        let mut turn = turn(&folder, "Done: old.png.");
        assert!(found(&turn).is_empty(), "no command ran");
        let command = r#"python3 -c "save(\"chart.png\")" old.png edited.md"#;
        turn.named = in_command(command, None, &folder, turn.since, &Edited::new(&[]));
        turn.shown.push(folder.join("./edited.md"));
        assert_eq!(names(&found(&turn)), ["chart.png"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn leaves_out_what_somebody_else_puts_into_the_folder() {
        let folder = folder("others");
        let mut turn = turn(&folder, "I made tides.html.");
        turn.named = in_command("python3 tides.py", None, &folder, turn.since, &Edited::new(&[]));
        std::fs::write(folder.join("tides.html"), "x").expect("a file");
        std::fs::write(folder.join("holiday.7z"), "x").expect("a file");
        assert_eq!(names(&found(&turn)), ["tides.html"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn takes_what_a_script_of_the_turn_names() {
        let folder = folder("script");
        let mut turn = turn(&folder, "The chart is ready.");
        let script = "plt.savefig('chart.png')\nrows.to_csv(\"by month.csv\")\nopen('data.csv')";
        let (path, at) = (folder.join("scripts/plot.py"), SystemTime::now());
        std::fs::create_dir_all(folder.join("scripts")).expect("a folder");
        for file in ["chart.png", "scripts/data.csv", "by month.csv", "holiday.7z"] {
            std::fs::write(folder.join(file), "x").expect("a file");
        }
        let run = |command: &str, at| {
            in_command(command, None, &folder, at, &Edited::new(std::slice::from_ref(&path)))
        };
        turn.named = run("python3 scripts/plot.py", at - STEP);
        turn.named.extend(in_text(&path, script, &folder, at));
        turn.named.extend(run("git add scripts/plot.py", at));
        assert!(found(&turn).is_empty(), "what it says now has not run");
        // The script itself may be gone by now.
        turn.named.extend(run("python3 scripts/plot.py && rm scripts/plot.py", at));
        assert_eq!(names(&found(&turn)), ["chart.png", "by month.csv", "data.csv"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    /// "Make the bars blue": the edit doesn't say chart.png, the script does.
    #[test]
    fn takes_what_an_edited_script_names_once_a_command_runs_it() {
        let folder = folder("edited");
        let mut turn = turn(&folder, "The bars are blue now.");
        std::fs::write(folder.join("plot.py"), "blue\nsave('chart.png')").expect("a script");
        std::fs::write(folder.join("fetch.py"), "get('holiday.7z')").expect("a script");
        std::fs::write(folder.join("fetch.txt"), "holiday.7z").expect("a list");
        turn.shown = ["plot.py", "fetch.py", "fetch.txt"].map(|name| folder.join(name)).into();
        for file in ["chart.png", "holiday.7z", "photos.zip"] {
            std::fs::write(folder.join(file), "x").expect("a file");
        }
        let run =
            |command: &str, at| in_command(command, None, &folder, at, &Edited::new(&turn.shown));
        let early = run("git add fetch.py fetch.txt && cat fetch.py plot.py", turn.since);
        let late = run("python3 plot.py", SystemTime::now() + STEP * 2);
        let now = run("cd . && python3 ./plot.py", turn.since);
        for (named, files) in [(early, &[][..]), (late, &[]), (now, &["chart.png"])] {
            turn.named = named;
            assert_eq!(names(&found(&turn)), files);
        }
        // One that is too long, or lies elsewhere.
        std::fs::write(folder.join("plot.py"), format!("'chart.png'{}", " ".repeat(300_000)))
            .expect("a long script");
        assert!(found(&turn).is_empty());
        std::fs::write(folder.join("plot.py"), "'chart.png'").expect("a script");
        assert_eq!(script(&folder.join("plot.py"), &folder.join("node_modules")), "");
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn leaves_out_what_was_there_before_the_agent_named_it() {
        let folder = folder("before");
        let mut turn = turn(&folder, "Here is the list.");
        for file in ["holiday.7z", "invoice.pdf"] {
            std::fs::write(folder.join(file), "x").expect("a file");
        }
        // The least that an agent needs to see a file and to name it.
        let at = SystemTime::now() + STEP * 2;
        turn.named =
            in_command("7z l holiday.7z; file invoice.pdf", None, &folder, at, &Edited::new(&[]));
        let list = "holiday.7z\ninvoice.pdf";
        turn.named.extend(in_text(Path::new("list.txt"), list, &folder, turn.since));
        assert!(names(&found(&turn)).is_empty());
        // One that is still being written when a page names it.
        let page = "<a href=\"holiday.7z\">";
        turn.named.extend(in_text(Path::new("index.html"), page, &folder, turn.since));
        assert!(names(&found(&turn)).is_empty());
        std::fs::remove_dir_all(&folder).expect("gone");
    }

    #[test]
    fn takes_the_newest_of_many_and_finds_those_first() {
        let folder = folder("many");
        let mut turn = turn(&folder, "All charts are there.");
        for number in 0..8 {
            std::fs::write(folder.join(format!("{number}.png")), "x").expect("a file");
            let at = turn.since + Duration::from_millis(number);
            let command = format!("python3 plot.py {number}.png");
            turn.named.extend(in_command(&command, None, &folder, at, &Edited::new(&[])));
        }
        let mut first = Vec::new();
        find(&turn, |path, _| first.push(path));
        assert_eq!(names(&first), ["7.png", "6.png", "5.png", "4.png", "3.png"]);
        assert_eq!(names(&found(&turn)), ["3.png", "4.png", "5.png", "6.png", "7.png"]);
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
        turn.named = in_command("cat read.md", None, &folder, turn.since, &Edited::new(&[]));
        let until = SystemTime::now() - hour + Duration::from_secs(1);
        assert_eq!(names(&named_in(&turn, until)), ["report.md"]);
        std::fs::remove_dir_all(&folder).expect("gone");
    }
}
