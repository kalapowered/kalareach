// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Changes to files that an agent asks about: what they add and remove, and whether a person has to
//! have seen all of one before they allow it.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// A name longer than this is not one to look up.
const LONG: usize = 4096;
/// As long as the hub waits to learn where files are.
const LOOK: Duration = Duration::from_millis(500);

/// What an ask would change.
#[derive(Clone, Debug, Default)]
pub struct Files {
    /// The files in full, see `resolved`.
    pub paths: Vec<String>,
    /// Every place that has the old words changes, not only one.
    pub every_place: bool,
    /// Allow lets the agent change more than this later on.
    pub more: bool,
    /// Whatever is in the file goes, and these words take its place.
    pub whole: bool,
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

/// "48 lines added, 6 removed".
pub fn size(diff: &str, files: &Files) -> String {
    let lines = lines(diff);
    let added = lines.iter().filter(|line| matches!(line, Line::Added(_))).count();
    let removed = lines.iter().filter(|line| matches!(line, Line::Removed(_))).count();
    let some = |n| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    if files.whole {
        return format!("The whole file, {}", some(added));
    }
    let mut size = match (added, removed) {
        (0, 0) => "No lines change".to_owned(),
        (added, 0) => format!("{} added", some(added)),
        (0, removed) => format!("{} removed", some(removed)),
        (added, removed) => format!("{} added, {removed} removed", some(added)),
    };
    if files.every_place {
        size.push_str(", in every place");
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

/// `see_first`, but never long in coming: a folder on a mount that is gone, or one that macOS is
/// asking somebody about, must not hold the hub. What can't be looked at in time has to be seen.
pub fn see_first_soon(files: &Files, folder: &str, home: &Path) -> bool {
    if files.paths.is_empty() {
        return files.more;
    }
    let (done, made) = mpsc::channel();
    let (files, folder, home) = (files.clone(), folder.to_owned(), home.to_owned());
    let look = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        let _ = done.send(see_first(&files, &folder, &home));
    });
    look.is_err() || made.recv_timeout(LOOK).unwrap_or(true)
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
    if !folder.is_absolute() || everything || looked_in(&real_folder) {
        return true;
    }
    files.paths.iter().any(|path| {
        let path = Path::new(path);
        // A name from somewhere that we don't know can lead anywhere.
        if !path.is_absolute() {
            return true;
        }
        // By where it really leads, since a link can point anywhere, and by the name it has here.
        let led = real(path);
        let leads_away = !led.strip_prefix(&real_folder).is_ok_and(all_plain);
        let hidden = path.strip_prefix(folder).is_ok_and(|rest| !all_plain(rest));
        leads_away || hidden || starts_by_itself(&led) || starts_by_itself(path)
    })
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
    let names: Vec<_> = folder.components().map(|part| part.as_os_str()).collect();
    let hidden = names.iter().enumerate().any(|(at, name)| {
        let checkouts = |name: &&std::ffi::OsStr| *name == "worktrees" || *name == "worktree";
        name.as_encoded_bytes().starts_with(b".")
            && *name != ".worktrees"
            && !names[at + 1..].iter().any(checkouts)
    });
    hidden || starts_by_itself(folder)
}

/// Folders without a dot in their name that the system starts things from.
fn starts_by_itself(path: &Path) -> bool {
    let mut before = None;
    path.components().any(|part| {
        let name = part.as_os_str();
        let is = |word: &str| name.eq_ignore_ascii_case(word);
        let programs = |last: &std::ffi::OsStr| last.eq_ignore_ascii_case("Programs");
        let found = is("LaunchAgents")
            || is("LaunchDaemons")
            || is("Startup") && before.is_some_and(programs);
        before = Some(name);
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
        let whole = Files { whole: true, ..Files::default() };
        assert_eq!(size("+a\n+b\n", &whole), "The whole file, 2 lines");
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
        // A checkout that is kept in a hidden folder is a folder like any other.
        assert!(!from(&folder.join(".claude/worktrees/one"), "a.rs"));
        // A session in the home folder itself.
        assert!(!from(&home, "notes.txt"));
        assert!(from(&home, ".zshrc"));
        assert!(from(&home, "Library/LaunchAgents/x.plist"));
        let _ = std::fs::remove_dir_all(&home);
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
