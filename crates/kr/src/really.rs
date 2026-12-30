// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Where a file that a card names really is. A link inside a folder hides where a change goes, so
//! the card says both: the name, and where it leads.

use crate::change::{Files, named};
use crate::system;
use kr_wire::AskWhat;
use std::collections::{HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// What a card says beside a file that couldn't be looked at.
pub const UNCHECKED: &str = ", and where it leads can't be checked";
/// As many links as a system follows before it gives up.
const MOST: usize = 40;

/// What to say beside the name of a file, in full, where the name alone would mislead: it leads
/// somewhere else through a link, or it has another name. `folder` is the session's.
pub fn really(path: &str, folder: &str, home: &Path) -> Option<String> {
    // To look at a file on another computer hands that computer the person's login (Windows).
    if system::elsewhere(Path::new(path)) {
        return Some(", which is on another computer".to_owned());
    }
    // A name from somewhere that we don't know, or one with a space at an end, which some programs
    // drop.
    if !Path::new(path).is_absolute() || path.trim() != path {
        return Some(UNCHECKED.to_owned());
    }
    let path = Path::new(path);
    // Programs take ".." out of a name before they open it, the system after it has followed
    // links: where the two lead elsewhere, we can't tell.
    if path.components().any(|part| part == Component::ParentDir) {
        let mut plain = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    plain.pop();
                }
                part => plain.push(part),
            }
        }
        if leads(&plain) != leads(path) {
            return Some(UNCHECKED.to_owned());
        }
    }
    // A session folder or a home folder that is itself reached through a link is no news, and nor
    // are the links that a system has at its top, such as /tmp and /var on a Mac.
    let first = match path.components().next() {
        Some(Component::Prefix(_)) => 3,
        _ => 2,
    };
    let top: PathBuf = path.components().take(first).collect();
    let known = [Path::new(folder), home]
        .into_iter()
        .filter(|known| known.is_absolute() && path.starts_with(known))
        .max_by_key(|known| known.components().count())
        .unwrap_or(&top);
    let (Some(led), Some(from)) = (leads(path), leads(known)) else {
        return Some(UNCHECKED.to_owned());
    };
    let mut said = String::new();
    if path.strip_prefix(known).is_ok_and(|rest| led != from.join(rest)) {
        let folder = leads(Path::new(folder)).unwrap_or_default();
        let home = leads(home).unwrap_or_default();
        let to = named(&led.display().to_string(), &text(&folder), &text(&home));
        said = format!(", which is {}", to.trim_start_matches(r"\\?\"));
    }
    if has_two_names(&led) {
        said.push_str(match said.is_empty() {
            true => ", which has another name on this computer",
            false => " and has another name",
        });
    }
    Some(said).filter(|said| !said.is_empty())
}

/// Whether a look at a file asks another computer, by its name or by a link on its way, which a
/// project can bring with it. Only Windows says who the person is to whoever it asks.
pub fn away(path: &Path) -> bool {
    cfg!(windows) && (system::elsewhere(path) || leads(path).is_none())
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

/// Where a path ends up through its links, also where nothing is there yet: a change then makes the
/// file at the end of them. Nothing where we can't tell.
pub(crate) fn leads(path: &Path) -> Option<PathBuf> {
    let parts = |path: &Path| -> Vec<PathBuf> {
        path.components().map(|part| PathBuf::from(part.as_os_str())).collect()
    };
    let mut rest = VecDeque::from(parts(path));
    let (mut found, mut links) = (PathBuf::new(), 0);
    while let Some(part) = rest.pop_front() {
        match part.components().next() {
            Some(Component::Normal(_)) => {}
            Some(Component::ParentDir) => {
                found.pop();
                continue;
            }
            Some(Component::CurDir) | None => continue,
            // A link to a name in full starts again from the top.
            Some(Component::Prefix(_) | Component::RootDir) => {
                // A link to another computer is not followed.
                if system::elsewhere(&part) {
                    return None;
                }
                found.push(part);
                continue;
            }
        }
        let next = found.join(&part);
        match std::fs::symlink_metadata(&next) {
            Ok(about) if about.is_symlink() => {
                links += 1;
                if links > MOST {
                    return None;
                }
                let to = std::fs::read_link(&next).ok()?;
                if system::elsewhere(&to) {
                    return None;
                }
                for part in parts(&to).into_iter().rev() {
                    rest.push_front(part);
                }
            }
            Ok(_) => found = next,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                found = next;
            }
            Err(_) => return None,
        }
    }
    Some(found)
}

/// Whether a file has another name somewhere, which we can't find.
fn has_two_names(path: &Path) -> bool {
    #[cfg(unix)]
    let two = std::fs::metadata(path)
        .is_ok_and(|about| about.is_file() && std::os::unix::fs::MetadataExt::nlink(&about) > 1);
    #[cfg(not(unix))]
    let two = {
        let _ = path;
        false
    };
    two
}

/// Puts the notes into the card. Says whether the card reads other than what it stands for, so
/// that there is to be no Allow.
pub fn noted(what: &mut AskWhat, files: &Files, notes: &[(String, String)]) -> bool {
    // A name with a line break or an arrow in it reads as two names, or as a file that moves.
    let mut names = files.paths.iter().chain(files.names.iter().map(|(name, _)| name));
    let odd = names.any(|name| name.contains(['\n', '\r']) || name.contains(" -> "));
    let AskWhat::Permission { detail, always, .. } = what else { return odd };
    if notes.is_empty() {
        return odd;
    }
    let mut placed = HashSet::new();
    *detail = told(detail, notes, &mut placed);
    for choice in always {
        choice.name = told(&choice.name, notes, &mut placed);
    }
    // One file can have two names here, in full and from the folder: what is said of it under one
    // is enough.
    let said: HashSet<&Path> = placed.iter().map(|name| in_full(files, name)).collect();
    odd || notes.iter().any(|(name, _)| !said.contains(in_full(files, name)))
}

/// The file that a card names: a name from the folder stands for the whole one.
fn in_full<'a>(files: &'a Files, name: &'a str) -> &'a Path {
    let other = files.names.iter().find(|(shown, _)| shown == name);
    Path::new(other.map_or(name, |(_, full)| full.as_str()))
}

/// A card's lines, or the words of a button, with what is to be said behind each file that they
/// name. `notes`: each name as the card has it, and what goes behind it. The names that the words
/// do have are added to `placed`.
pub fn told<'a>(
    words: &str,
    notes: &'a [(String, String)],
    placed: &mut HashSet<&'a str>,
) -> String {
    // A name starts a line or comes after a space, and ends a line, one side of a move, or one of
    // several in a list.
    let ends = |rest: &str| {
        rest.is_empty() || ["\n", " -> ", ", "].iter().any(|next| rest.starts_with(next))
    };
    let mut said = String::with_capacity(words.len());
    let mut rest = words;
    while let Some(first) = rest.chars().next() {
        let starts = said.is_empty() || said.ends_with([' ', '\n']);
        let here = notes.iter().filter(|(name, _)| {
            starts && !name.is_empty() && rest.strip_prefix(name.as_str()).is_some_and(ends)
        });
        match here.max_by_key(|(name, _)| name.len()) {
            Some((name, note)) => {
                placed.insert(name.as_str());
                said.push_str(name);
                said.push_str(note);
                rest = &rest[name.len()..];
            }
            None => {
                said.push(first);
                rest = &rest[first.len_utf8()..];
            }
        }
    }
    said
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_name_that_leads_elsewhere_is_said_with_where_it_leads() {
        let top = std::env::temp_dir().join(format!("kr-really-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        // The home folder and the session's folder are reached through links, which is no news.
        std::fs::create_dir_all(top.join("disk/riley/code/tides/docs")).unwrap();
        symlink(top.join("disk"), top.join("home")).unwrap();
        let home = top.join("home/riley");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let folder = home.join("code/tides");
        let full = |name: &str| folder.join(name).display().to_string();
        let ask = |name: &str| really(&full(name), &full(""), &home);
        std::fs::write(folder.join("docs/a.md"), "a").unwrap();
        assert_eq!(ask("docs/a.md"), None);
        assert_eq!(ask("docs/new.md"), None);
        // To a file that isn't there yet, which a change would make.
        symlink("../../../.ssh/authorized_keys", folder.join("docs/team-keys.md")).unwrap();
        assert_eq!(ask("docs/team-keys.md").unwrap(), ", which is ~/.ssh/authorized_keys");
        // Through a folder that is a link, and to a place in the same folder.
        symlink(home.join(".ssh"), folder.join("keys")).unwrap();
        assert_eq!(ask("keys/config").unwrap(), ", which is ~/.ssh/config");
        symlink("../.git/hooks/pre-commit", folder.join("docs/hook")).unwrap();
        assert_eq!(ask("docs/hook").unwrap(), ", which is tides/.git/hooks/pre-commit");
        // A second name can't be found, only said.
        std::fs::write(home.join(".ssh/rc"), "a").unwrap();
        std::fs::hard_link(home.join(".ssh/rc"), folder.join("notes")).unwrap();
        assert_eq!(ask("notes").unwrap(), ", which has another name on this computer");
        // A link to itself leads nowhere.
        symlink("loop", folder.join("loop")).unwrap();
        assert_eq!(ask("loop").unwrap(), UNCHECKED);
        // The system's own links at the top.
        assert_eq!(really("/tmp/kr-nothing", "", &home), None);
        assert_eq!(really("/etc/hosts", "", &home), None);
        for unsure in ["docs/team-keys.md", "~/a", "/etc/hosts "] {
            assert_eq!(really(unsure, "", &home).unwrap(), UNCHECKED, "{unsure}");
        }
        // ".." after a link leads elsewhere for the system than for a program that drops it first.
        std::fs::create_dir_all(folder.join("a/b")).unwrap();
        symlink("a/b", folder.join("deep")).unwrap();
        assert_eq!(ask("deep/../x").unwrap(), UNCHECKED);
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn what_is_said_goes_behind_the_name_that_it_is_about() {
        let notes = [("/a/x".to_owned(), ", which is ~/y".to_owned())];
        assert_eq!(
            told("/a/x\n/b/a/x\n/a/xy", &notes, &mut HashSet::new()),
            "/a/x, which is ~/y\n/b/a/x\n/a/xy"
        );
        assert_eq!(told("/a/x -> /a/z", &notes, &mut HashSet::new()), "/a/x, which is ~/y -> /a/z");
        assert_eq!(
            told("Write anywhere in /a/x", &notes, &mut HashSet::new()),
            "Write anywhere in /a/x, which is ~/y"
        );
        assert_eq!(
            told("Allow the folder /a/x, /b", &notes, &mut HashSet::new()),
            "Allow the folder /a/x, which is ~/y, /b"
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn a_file_on_another_computer_is_not_looked_at() {
        // Said from the name alone: no such computer is ever asked for.
        let said = really(r"\\kr-nothing\s\a", "", Path::new(r"C:\Users\x"));
        assert_eq!(said.unwrap(), ", which is on another computer");
    }

    /// Windows opens the same file by each of these, where this computer shares its own disk.
    #[test]
    fn every_way_to_name_another_computer_is_known() {
        let path = std::env::temp_dir().join(format!("kr-away-{}", std::process::id()));
        std::fs::write(&path, "abc").unwrap();
        assert!(!away(&path) && !away(&path.canonicalize().unwrap()));
        let shared = path.display().to_string().replacen(':', "$", 1);
        let shares = std::fs::metadata(format!(r"\\localhost\{shared}")).is_ok();
        for start in [
            r"\\localhost\",
            r"\\localhost\\",
            r"\\localhost\\\",
            "//localhost/",
            "//localhost//",
            r"/\localhost\",
            r"\\localhost/",
            r"\\?\UNC\localhost\",
            "//?/UNC/localhost/",
            r"\\.\UNC\localhost\",
            r"\\.\GLOBALROOT\??\UNC\localhost\",
            r"\??\UNC\localhost\",
            r"\??\\UNC\localhost\",
        ] {
            let name = format!("{start}{shared}");
            assert_eq!(std::fs::metadata(&name).is_ok(), shares, "{name}");
            assert!(away(Path::new(&name)), "{name}");
        }
        let _ = std::fs::remove_file(&path);
    }

    /// A link in a project can lead there too.
    #[test]
    fn a_link_to_another_computer_is_not_followed() {
        let link = std::env::temp_dir().join(format!("kr-away-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        // Not everybody may make one.
        if std::os::windows::fs::symlink_file(r"\\localhost\C$\Windows\win.ini", &link).is_ok() {
            assert!(away(&link));
            let _ = std::fs::remove_file(&link);
        }
    }
}
