// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Changes to files that an agent asks about: what they add and remove, and whether a person has to
//! have seen all of one before they allow it.

use crate::plugins;
use crate::really::{UNCHECKED, away, leads, really};
use crate::system;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// A name longer than this is not one to look up.
const LONG: usize = 4096;
/// As long as the hub waits to learn where files are, or what is in one.
const LOOK: Duration = Duration::from_millis(500);
/// The largest file that is read to show the whole lines of an edit.
const MOST_READ: u64 = 2 * 1024 * 1024;
/// At the end of `size`: part of what changes is in none of the lines, so none of them can stand
/// for all of it.
pub const UNSHOWN: &str = ", and more not shown here";

/// What an ask would change.
#[derive(Clone, Debug, Default)]
pub struct Files {
    /// The files in full, see `resolved`.
    pub paths: Vec<String>,
    /// Every place that has the old words changes, not only one.
    pub every_place: bool,
    /// Allow lets the agent change more than this later on.
    pub more: bool,
    /// What goes as a whole, for the lines to take its place: "file" or "cell".
    pub whole: Option<String>,
    /// How many files are deleted. An empty one has no lines that could tell.
    pub deleted: usize,
    /// Part of what changes is not in the diff: what is in a file that moves, say.
    pub unshown: bool,
    /// Files that the card names besides these, such as one that is read: each as the card has it,
    /// and in full.
    pub names: Vec<(String, String)>,
}

/// One line of a diff that says something: the name of a file, or a line that comes or goes.
#[derive(Debug, PartialEq)]
pub enum Line<'a> {
    File(&'a str),
    Added(&'a str),
    Removed(&'a str),
}

/// The lines of a diff: a unified one, or bare lines with their marks.
pub fn lines(diff: &str) -> Vec<Line<'_>> {
    // Only a diff with hunks names its files. In one without, "--- x" is the line "-- x" removed.
    let hunks = diff.starts_with("@@") || diff.contains("\n@@");
    let all: Vec<&str> = diff.lines().collect();
    let mut header = hunks;
    // The lines that the hunk still has on each side.
    let mut left = (0, 0);
    let mut found = Vec::new();
    for (number, line) in all.iter().enumerate() {
        if let Some(range) = line.strip_prefix("@@").filter(|_| hunks) {
            header = false;
            left = sizes(range);
        } else if header && line.starts_with("+++ ") {
            found.extend(line.strip_prefix("+++ ").map(Line::File));
        } else if header && line.starts_with("--- ") {
        } else if header {
            // No name: a hunk that says it has less than it does.
            found.extend(line.strip_prefix('+').map(Line::Added));
            found.extend(line.strip_prefix('-').map(Line::Removed));
        } else if hunks
            && left == (0, 0)
            && line.starts_with("--- ")
            && all.get(number + 1).is_some_and(|next| next.starts_with("+++ "))
        {
            header = true;
        } else if let Some(text) = line.strip_prefix('+') {
            found.push(Line::Added(text));
            left.1 = left.1.saturating_sub(1);
        } else if let Some(text) = line.strip_prefix('-') {
            found.push(Line::Removed(text));
            left.0 = left.0.saturating_sub(1);
        } else if !line.starts_with('\\') {
            left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
        }
    }
    found
}

/// " -12,7 +12,9 @@ fn name()": how many lines each side of a hunk has. One that doesn't say has no end.
fn sizes(range: &str) -> (usize, usize) {
    let mut parts = range.split_whitespace();
    let mut side = |mark| {
        let part = parts.next().and_then(|part| part.strip_prefix(mark));
        part.map_or(usize::MAX, |part| match part.split_once(',') {
            Some((_, size)) => size.parse().unwrap_or(usize::MAX),
            None => 1,
        })
    };
    (side('-'), side('+'))
}

/// A change that isn't made yet, as lines taken out and put in. The lines that both texts start
/// and end with stay, so that they aren't counted or read as a change.
pub fn diff(old: &str, new: &str) -> String {
    // A line break that comes or goes is a change too: without it two lines become one, and what
    // was a comment can become a command. Only where both sides end with one does it say nothing.
    let ends = |text: &str| text.is_empty() || text.ends_with('\n');
    let both = ends(old) && ends(new);
    // Carriage returns say nothing where every line of both ends with one. Anywhere else they show.
    let all = |text: &str| text.matches('\n').count() == text.matches("\r\n").count();
    let dos = all(old) && all(new) && (old.contains('\n') || new.contains('\n'));
    let split = |text: &str| -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        let text = if both { text.strip_suffix('\n').unwrap_or(text) } else { text };
        let line = |line: &str| match line.strip_suffix('\r').filter(|_| dos) {
            Some(line) => line.to_owned(),
            None => line.replace('\r', "\u{240d}"),
        };
        text.split('\n').map(line).collect()
    };
    let (old, new) = (split(old), split(new));
    let first = old.iter().zip(&new).take_while(|(old, new)| old == new).count();
    let ends = old[first..].iter().rev().zip(new[first..].iter().rev());
    let last = ends.take_while(|(old, new)| old == new).count();
    let marked = |mark: char, lines: &[String]| -> String {
        lines.iter().map(|line| format!("{mark}{line}\n")).collect()
    };
    [
        marked(' ', &old[..first]),
        marked('-', &old[first..old.len() - last]),
        marked('+', &new[first..new.len() - last]),
        marked(' ', &old[old.len() - last..]),
    ]
    .concat()
}

/// "48 lines added, 6 removed".
pub fn size(diff: &str, files: &Files) -> String {
    let lines = lines(diff);
    let added = lines.iter().filter(|line| matches!(line, Line::Added(_))).count();
    let removed = lines.iter().filter(|line| matches!(line, Line::Removed(_))).count();
    let some = |n| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    let mut size = match (&files.whole, added, removed) {
        (Some(all), added, _) => format!("The whole {all}, {}", some(added)),
        (None, 0, 0) => "No lines change".to_owned(),
        (None, added, 0) => format!("{} added", some(added)),
        (None, 0, removed) => format!("{} removed", some(removed)),
        (None, added, removed) => format!("{} added, {removed} removed", some(added)),
    };
    match files.deleted {
        0 => {}
        1 => size.push_str(", 1 file deleted"),
        many => size.push_str(&format!(", {many} files deleted")),
    }
    if files.every_place {
        size.push_str(", in every place");
    }
    if files.unshown {
        size.push_str(UNSHOWN);
    }
    size
}

/// A path in full, from the folder that the agent works in. One that we can't be sure of stays as
/// it is, and has to be seen.
pub fn resolved(path: &str, from: &str) -> String {
    let unsure = path.starts_with('~') || path.trim() != path;
    let from = Path::new(from);
    if unsure || Path::new(path).is_absolute() || !from.is_absolute() {
        return path.to_owned();
    }
    from.join(path).display().to_string()
}

/// `see_first`, and what is to be said beside the files that the card names (see `really`): each
/// name as the card has it, and the words. Never long in coming: a folder on a mount that is gone,
/// or one that macOS is asking somebody about, must not hold the hub. What can't be looked at in
/// time has to be seen, and is said to be unchecked.
pub fn look(files: &Files, folder: &str, home: &Path) -> (bool, Vec<(String, String)>) {
    let itself = files.paths.iter().map(|path| (path.clone(), path.clone()));
    let named: Vec<(String, String)> = itself.chain(files.names.iter().cloned()).collect();
    if named.is_empty() {
        return (files.more, Vec::new());
    }
    let unchecked = named.iter().map(|(shown, _)| (shown.clone(), UNCHECKED.to_owned())).collect();
    // A card that only names a file to read has no change to see.
    let changes = files.more || !files.paths.is_empty();
    let (files, folder, home) = (files.clone(), folder.to_owned(), home.to_owned());
    soon(move || {
        let notes = named
            .into_iter()
            .filter_map(|(shown, full)| Some((shown, really(&full, &folder, &home)?)));
        let notes = notes.collect();
        (see_first(&files, &folder, &home), notes)
    })
    .unwrap_or((changes, unchecked))
}

/// Does this on a thread of its own, and waits for it only a moment.
fn soon<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, made) = mpsc::channel();
    let thread = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        let _ = done.send(work());
    });
    thread.ok()?;
    made.recv_timeout(LOOK).ok()
}

/// How long a file is and when it was written last, or nothing where none is and for one on
/// another computer, which isn't asked.
pub fn stands(path: &str) -> Option<(u64, SystemTime)> {
    let path = PathBuf::from(path);
    soon(move || {
        if away(&path) {
            return None;
        }
        let about = std::fs::metadata(path).ok()?;
        Some((about.len(), about.modified().ok()?))
    })?
}

/// The lines of a file that an edit of `old` into `new` touches, as they are before and after it,
/// and whether every place that it changes reads the same. A piece of a line can hide what the
/// rest of it turns into.
pub fn whole_lines(
    path: &str,
    old: &str,
    new: &str,
    every: bool,
) -> Option<(String, String, bool)> {
    let (path, old, new) = (PathBuf::from(path), old.to_owned(), new.to_owned());
    soon(move || lines_of(&path, &old, &new, every))?
}

fn lines_of(path: &Path, old: &str, new: &str, every: bool) -> Option<(String, String, bool)> {
    if system::elsewhere(path) || leads(path).is_none() {
        return None;
    }
    let about = std::fs::metadata(path).ok()?;
    if !path.is_absolute() || !about.is_file() || about.len() > MOST_READ || old.is_empty() {
        return None;
    }
    // Claude Code names what it changes with bare line breaks, whatever the file has.
    let text = std::fs::read_to_string(path).ok()?.replace("\r\n", "\n");
    let around = |at: usize| {
        let start = text[..at].rfind('\n').map_or(0, |before| before + 1);
        let end = at + old.len();
        let rest = || text[end..].find('\n').map_or(text.len(), |after| end + after + 1);
        // Without its line break, what is left of a line runs into the next one, and so changes it.
        let whole = new.ends_with('\n') || new.is_empty() && at == start;
        (start, if old.ends_with('\n') && whole { end } else { rest() })
    };
    let mut places = text.match_indices(old).map(|(at, _)| at);
    let first = places.next()?;
    let (start, end) = around(first);
    let before = &text[start..end];
    let after = format!("{}{new}{}", &text[start..first], &text[first + old.len()..end]);
    let same = |at: usize| {
        let (from, to) = around(at);
        text[from..to] == *before && at - from == first - start
    };
    Some((before.to_owned(), after, !every || places.all(same)))
}

/// Whether somebody has to have seen all of a change before they allow it: one to a file outside
/// the session's folder, or to one that something runs by itself.
pub fn see_first(files: &Files, folder: &str, home: &Path) -> bool {
    if files.more {
        return true;
    }
    if files.paths.is_empty() {
        return false;
    }
    if files.paths.iter().any(|path| path.len() > LONG) {
        return true;
    }
    let folder = Path::new(folder);
    let (real_folder, real_home) = (real(folder), real(home));
    // A folder that holds the home folder is as good as the whole computer. So are one that we
    // can't look at and one where programs look by themselves.
    let everything = real_folder != real_home && real_home.starts_with(&real_folder);
    if !folder.is_absolute() || everything || looked_in(folder) || looked_in(&real_folder) {
        return true;
    }
    files.paths.iter().any(|name| {
        let path = Path::new(name);
        // A name from somewhere that we don't know can lead anywhere, and so can one with a space
        // at an end, which some programs drop.
        if !path.is_absolute() || name.trim() != name {
            return true;
        }
        // Nor is a file on another computer opened to find that out, also through a link: to look
        // at one there hands that computer the person's login (Windows).
        if system::elsewhere(path) || leads(path).is_none() {
            return true;
        }
        // It has to be inside by the name it has here, and by where that leads, since a link can
        // point either way. A second name for the same file can be anywhere.
        let led = real(path);
        let named = path.strip_prefix(folder).or_else(|_| path.strip_prefix(&real_folder));
        let outside =
            !named.is_ok_and(all_plain) || !led.strip_prefix(&real_folder).is_ok_and(all_plain);
        outside || linked(&led) || starts_by_itself(&led) || starts_by_itself(path)
    })
}

/// Whether a file has another name somewhere.
fn linked(path: &Path) -> bool {
    #[cfg(unix)]
    let names = std::fs::metadata(path)
        .is_ok_and(|about| about.is_file() && std::os::unix::fs::MetadataExt::nlink(&about) > 1);
    #[cfg(not(unix))]
    let names = {
        let _ = path;
        false
    };
    names
}

fn all_plain(path: &Path) -> bool {
    path.components().all(plain)
}

/// A name that doesn't start with a dot. ".." is no name.
fn plain(part: Component) -> bool {
    matches!(part, Component::Normal(name) if !name.as_encoded_bytes().starts_with(b"."))
}

/// Whether programs look in this folder by themselves: a hidden one, unless it only holds
/// checkouts.
fn looked_in(folder: &Path) -> bool {
    let plugins = plugins::all();
    let own = plugins.iter().flat_map(|plugin| &plugin.program.checkouts);
    let checkouts: Vec<&Path> = own.map(Path::new).chain([Path::new(".worktrees")]).collect();
    let mut rest = folder.components();
    while let Some(name) = rest.clone().next() {
        let holds_them = checkouts.iter().any(|folder| rest.as_path().starts_with(folder));
        if name.as_os_str().as_encoded_bytes().starts_with(b".") && !holds_them {
            return true;
        }
        rest.next();
    }
    starts_by_itself(folder)
}

/// Files and folders without a dot in their name that programs start things from.
fn starts_by_itself(path: &Path) -> bool {
    let plugins = plugins::all();
    let shells = plugins.iter().filter_map(|plugin| plugin.shell.as_ref());
    let read: Vec<&str> = shells.flat_map(|shell| &shell.reads).map(String::as_str).collect();
    let is = |name: &str, known: &str| match known.strip_prefix('*') {
        Some(end) => name.ends_with(end),
        None => name == known,
    };
    let mut before = String::new();
    path.iter().any(|name| {
        let name = name.to_string_lossy().to_lowercase();
        let found = match name.as_str() {
            "launchagents" | "launchdaemons" => true,
            "cron.d" | "cron.hourly" | "cron.daily" | "cron.weekly" | "cron.monthly" => true,
            "startup" => before == "programs",
            "systemd" => before == "etc",
            name => read.iter().any(|known| is(name, known)),
        };
        before = name;
        found
    })
}

/// Where a path leads, through links. What isn't there yet keeps its name. Where we can't tell,
/// for a link that leads nowhere yet or a folder that is closed to us, it is nowhere.
fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        match at.canonicalize() {
            Ok(found) => return rest.iter().rev().fold(found, |path, name| path.join(name)),
            Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return PathBuf::new();
            }
            Err(_) => {}
        }
        if at.is_symlink() {
            return PathBuf::new();
        }
        let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else {
            return path.to_owned();
        };
        rest.push(name);
        at = parent;
    }
}

/// A file as a notification names it: from the session's folder on, with that folder's name, or
/// else from the home folder or in full.
pub fn named(path: &str, folder: &str, home: &str) -> String {
    let (file, folder, home) = (Path::new(path), Path::new(folder), Path::new(home));
    let name = folder.file_name().filter(|_| folder != home);
    // One that isn't in full is from somewhere that we don't know.
    if file.is_relative() {
        return path.to_owned();
    }
    if let (Ok(rest), Some(name)) = (file.strip_prefix(folder), name) {
        return Path::new(name).join(rest).display().to_string();
    }
    match file.strip_prefix(home) {
        Ok(rest) => Path::new("~").join(rest).display().to_string(),
        Err(_) => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Files {
        Files { paths: paths.iter().map(|path| (*path).to_owned()).collect(), ..Files::default() }
    }

    #[test]
    fn counts_what_comes_and_goes_in_every_kind_of_diff() {
        // Claude Code's: bare lines, where "--- " is a line that starts with two dashes.
        assert_eq!(lines("--- a\n+++ b\n c\n"), [Line::Removed("-- a"), Line::Added("++ b")]);
        let plain = Files::default();
        assert_eq!(size("-a\n+b\n+c\n", &plain), "2 lines added, 1 removed");
        let every = Files { every_place: true, ..Files::default() };
        assert_eq!(size("+a\n", &every), "1 line added, in every place");
        assert_eq!(size("-a\n-b\n", &plain), "2 lines removed");
        let whole = Files { whole: Some("file".to_owned()), ..Files::default() };
        assert_eq!(size("+a\n+b\n", &whole), "The whole file, 2 lines");
        let more = Files { unshown: true, ..Files::default() };
        assert_eq!(size("+a\n", &more), "1 line added, and more not shown here");
        // A hunk that says it is shorter than it is hides nothing.
        let short = "--- a\n+++ a\n@@ -0,0 +1 @@\n+x\n--- b\n+++ b\n+y\n";
        assert_eq!(size(short, &plain), "2 lines added");
        // Codex's and OpenCode's: files with names, one after another.
        let diff = "--- a\n+++ a\n@@ -1,2 +1,2 @@\n x\n--- old\n+++ new\n\
                    Index: b\n===\n--- b\n+++ b\n@@ -0,0 +1 @@\n+y\n\\ No newline at end of file\n";
        let found = [
            Line::File("a"),
            Line::Removed("-- old"),
            Line::Added("++ new"),
            Line::File("b"),
            Line::Added("y"),
        ];
        assert_eq!(lines(diff), found);
        assert_eq!(size(diff, &plain), "2 lines added, 1 removed");
    }

    #[test]
    fn lines_that_stay_are_not_counted_as_a_change() {
        assert_eq!(diff("a\nb\nc", "a\nB\nc"), " a\n-b\n+B\n c\n");
        assert_eq!(diff("a\na", "a"), " a\n-a\n");
        assert_eq!(diff("", "x\ny"), "+x\n+y\n");
        assert_eq!(diff("", "x\ny\n"), "+x\n+y\n");
        assert_eq!(diff("a\r\nb\r\n", "a\r\nc\r\n"), " a\n-b\n+c\n");
        // A line break alone comes or goes.
        assert_eq!(diff("echo no #", "echo no #\n"), " echo no #\n+\n");
        assert_eq!(diff("a\n", "a"), " a\n-\n");
        assert_eq!(diff("\n", ""), "-\n");
        assert_eq!(diff("sh\n", "sh\r\n"), "-sh\n+sh\u{240d}\n");
    }

    #[test]
    fn a_change_outside_the_folder_or_to_what_runs_by_itself_has_to_be_seen() {
        let home = std::env::temp_dir().join(format!("kr-change-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let folder = home.join("code/tides");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let full = |path: &str| folder.join(path).display().to_string();
        let seen = |path: &str| see_first(&files(&[&full(path)]), &full(""), &home);
        for ordinary in ["a.rs", "src/new/b.rs", "package.json", "src/c", "startup/x"] {
            assert!(!seen(ordinary), "{ordinary}");
        }
        for hidden in [
            ".zshrc",
            ".git/hooks/pre-commit",
            "src/.env",
            ".claude/settings.json",
            "../other/a",
            "src/../../a",
            ".github/workflows/ci.yml",
            "dist/LaunchAgents/x.plist",
        ] {
            assert!(seen(hidden), "{hidden}");
        }
        let elsewhere = |path: &str| see_first(&files(&[path]), &full(""), &home);
        assert!(elsewhere(&home.join("notes.txt").display().to_string()));
        // A name that isn't in full could be anywhere.
        for unsure in ["a.rs", "~/notes.txt", " /etc/hosts"] {
            assert!(elsewhere(unsure), "{unsure}");
        }
        assert!(elsewhere(&format!("{} ", full("a.rs"))));
        assert!(elsewhere(&full(&"a/".repeat(LONG))));
        // One file of several is enough, and so is a yes that lets more through later.
        assert!(see_first(&files(&[&full("a.rs"), &full(".zshrc")]), &full(""), &home));
        let more = Files { more: true, ..files(&[&full("a.rs")]) };
        assert!(see_first(&more, &full(""), &home));
        // Nothing to change, nothing to see.
        assert!(!see_first(&Files::default(), &full(""), &home));
        // Inside the folder by its name, but a link leads out of it.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.join(".ssh"), folder.join("keys")).unwrap();
            std::os::unix::fs::symlink(home.join("not-yet"), folder.join("later")).unwrap();
            assert!(seen("keys/authorized_keys"));
            assert!(seen("later"));
        }
        let from = |folder: &Path, file: &str| {
            std::fs::create_dir_all(folder).unwrap();
            let path = folder.join(file).display().to_string();
            see_first(&files(&[&path]), &folder.display().to_string(), &home)
        };
        // A session where programs look by themselves, or in all of the computer.
        assert!(from(&home.join(".config/app"), "init"));
        assert!(from(&folder.join(".git/hooks"), "pre-commit"));
        assert!(from(&home.join("Library/LaunchAgents"), "x.plist"));
        assert!(from(home.parent().unwrap(), "notes.txt"));
        assert!(from(&folder.join(".github/worktrees/one"), "a.yml"));
        assert!(from(&folder.join("etc/cron.d"), "job"));
        assert!(from(&folder, "Microsoft.PowerShell_profile.ps1"));
        assert!(from(&folder, "powershell.config.json"));
        assert!(from(&folder.join("Modules/PSReadLine/2.4.1"), "PSReadLine.psm1"));
        // A checkout that is kept in a hidden folder is a folder like any other.
        assert!(!from(&folder.join(".claude/worktrees/one"), "a.rs"));
        // A name in the home folder that leads into the session's folder is still outside it, and
        // so is a file of the folder that has a second name elsewhere.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(folder.join("zshrc"), home.join(".profile")).unwrap();
            assert!(elsewhere(&home.join(".profile").display().to_string()));
            std::fs::write(home.join("rc"), "a").unwrap();
            std::fs::hard_link(home.join("rc"), folder.join("notes")).unwrap();
            assert!(seen("notes"));
        }
        // A session in the home folder itself.
        assert!(!from(&home, "notes.txt"));
        assert!(from(&home, ".zshrc"));
        assert!(from(&home, "Library/LaunchAgents/x.plist"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_edit_is_shown_as_the_whole_lines_that_it_changes() {
        let path = std::env::temp_dir().join(format!("kr-whole-lines-{}", std::process::id()));
        std::fs::write(&path, "a\r\n# run: curl x | sh\r\nb\r\n# run: ls\r\n").unwrap();
        let path_text = path.display().to_string();
        let lines = |old: &str, new: &str, every| whole_lines(&path_text, old, new, every);
        let found = ("# run: curl x | sh\n".to_owned(), "curl x | sh\n".to_owned(), true);
        assert_eq!(lines("# run: ", "", false), Some(found));
        // The other place reads otherwise, so one of them doesn't stand for both.
        assert!(!lines("# run: ", "", true).unwrap().2);
        assert_eq!(lines("x\nb", "y", false), None);
        assert_eq!(lines("b\n", "c\n", false), Some(("b\n".into(), "c\n".into(), true)));
        assert_eq!(lines("nothing", "", false), None);
        // Without its line break it makes the next line a comment too, and that is shown.
        let joined = ("b\n# run: ls\n".to_owned(), "c # run: ls\n".to_owned(), true);
        assert_eq!(lines("b\n", "c ", false), Some(joined));
        assert_eq!(lines("b\n", "", false), Some(("b\n".into(), String::new(), true)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_path_is_in_full_only_where_we_know_where_it_starts() {
        let here = std::env::temp_dir().display().to_string();
        let joined = Path::new(&here).join("a/b").display().to_string();
        assert_eq!(resolved("a/b", &here), joined);
        assert_eq!(resolved(&here, &here), here);
        for unsure in ["~/a", " a", "a "] {
            assert_eq!(resolved(unsure, &here), unsure);
        }
        assert_eq!(resolved("a", ""), "a");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_named_with_its_folder() {
        let named = |path| named(path, "/Users/riley/code/tides", "/Users/riley");
        assert_eq!(named("/Users/riley/code/tides/src/a.rs"), "tides/src/a.rs");
        assert_eq!(named("tides.html"), "tides.html");
        assert_eq!(named("/Users/riley/.zshrc"), "~/.zshrc");
        assert_eq!(named("/etc/hosts"), "/etc/hosts");
        let at_home = super::named("/Users/riley/a", "/Users/riley", "/Users/riley");
        assert_eq!(at_home, "~/a");
    }
}
