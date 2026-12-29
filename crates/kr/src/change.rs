// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Changes to files that an agent asks about: what they add and remove, and whether a person has to
//! have seen all of one before they allow it.

use std::path::{Component, Path, PathBuf};

/// What an ask would change.
#[derive(Clone, Debug, Default)]
pub struct Files {
    /// The files, as the agent names them: in full, or from the session's folder on.
    pub paths: Vec<String>,
    /// Every place that has the old words changes, not only one.
    pub every_place: bool,
    /// Allow lets the agent change more than this later on.
    pub more: bool,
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
        } else if header {
            found.extend(line.strip_prefix("+++ ").map(Line::File));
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
pub fn size(diff: &str, every_place: bool) -> String {
    let lines = lines(diff);
    let added = lines.iter().filter(|line| matches!(line, Line::Added(_))).count();
    let removed = lines.iter().filter(|line| matches!(line, Line::Removed(_))).count();
    let some = |n| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    let mut size = match (added, removed) {
        (0, 0) => "No lines change".to_owned(),
        (added, 0) => format!("{} added", some(added)),
        (0, removed) => format!("{} removed", some(removed)),
        (added, removed) => format!("{} added, {removed} removed", some(added)),
    };
    if every_place {
        size.push_str(", in every place");
    }
    size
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
    let folder = Path::new(folder);
    let real_folder = real(folder);
    // A session inside ~/.ssh or ~/.config is where programs look by themselves.
    let from_home = real_folder.strip_prefix(real(home)).ok();
    let first = from_home.and_then(|rest| rest.components().next());
    if !folder.is_absolute() || first.is_some_and(|part| !plain(part)) {
        return true;
    }
    files.paths.iter().any(|path| {
        let path = folder.join(path);
        // By where it really leads, since a link can point anywhere, and by the name it has here.
        let leads_away = !real(&path).strip_prefix(&real_folder).is_ok_and(all_plain);
        leads_away || path.strip_prefix(folder).is_ok_and(|rest| !all_plain(rest))
    })
}

fn all_plain(path: &Path) -> bool {
    path.components().all(plain)
}

/// A name that doesn't start with a dot. ".." is no name.
fn plain(part: Component) -> bool {
    matches!(part, Component::Normal(name) if !name.as_encoded_bytes().starts_with(b"."))
}

/// Where a path leads, through links. What isn't there yet keeps its name, and a link that leads
/// nowhere yet leads we don't know where.
fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = at.canonicalize() {
            return rest.iter().rev().fold(found, |path, name| path.join(name));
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
    let inside = if file.is_relative() { Ok(file) } else { file.strip_prefix(folder) };
    if let (Ok(rest), Some(name)) = (inside, name) {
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
        assert_eq!(size("-a\n+b\n+c\n", false), "2 lines added, 1 removed");
        assert_eq!(size("+a\n", true), "1 line added, in every place");
        assert_eq!(size("-a\n-b\n", false), "2 lines removed");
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
        assert_eq!(size(diff, false), "2 lines added, 1 removed");
    }

    #[test]
    fn a_change_outside_the_folder_or_to_what_runs_by_itself_has_to_be_seen() {
        let home = std::env::temp_dir().join(format!("kr-change-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let folder = home.join("code/tides");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let full = |path: &str| folder.join(path).display().to_string();
        let seen = |path: &str| see_first(&files(&[path]), &full(""), &home);
        for ordinary in ["a.rs", "src/new/b.rs", "package.json", "./src/c", &full("src/d")] {
            assert!(!seen(ordinary), "{ordinary}");
        }
        let outside = home.join("notes.txt").display().to_string();
        for hidden in [
            ".zshrc",
            ".git/hooks/pre-commit",
            "src/.env",
            ".claude/settings.json",
            "../other/a",
            "src/../../a",
            "/etc/hosts",
            &outside,
            &full(".github/workflows/ci.yml"),
        ] {
            assert!(seen(hidden), "{hidden}");
        }
        // One file of several is enough, and so is a yes that lets more through later.
        assert!(see_first(&files(&["a.rs", ".zshrc"]), &full(""), &home));
        let more = Files { more: true, ..files(&["a.rs"]) };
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
        // A session in a hidden folder of the home folder.
        let config = home.join(".config/app");
        std::fs::create_dir_all(&config).unwrap();
        assert!(see_first(&files(&["init"]), &config.display().to_string(), &home));
        // A session in the home folder itself.
        let home_folder = &home.display().to_string();
        assert!(!see_first(&files(&["notes.txt"]), home_folder, &home));
        assert!(see_first(&files(&[".zshrc"]), home_folder, &home));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_named_with_its_folder() {
        let named = |path| named(path, "/Users/riley/code/tides", "/Users/riley");
        assert_eq!(named("/Users/riley/code/tides/src/a.rs"), "tides/src/a.rs");
        assert_eq!(named("tides.html"), "tides/tides.html");
        assert_eq!(named("/Users/riley/.zshrc"), "~/.zshrc");
        assert_eq!(named("/etc/hosts"), "/etc/hosts");
        let at_home = super::named("/Users/riley/a", "/Users/riley", "/Users/riley");
        assert_eq!(at_home, "~/a");
    }
}
