// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin puts around its program: files of ours that the program reads, such as the hooks of
//! an agent, and the variables that lead it there. A program runs these files with no engine around
//! them, so their texts and their places come from this `kr` alone, never from the signed list or a
//! person's own file.
//!
//! The scripts of the shells are in `shell/files.rs`, because each shell is to read them its own way.

use crate::paths;
use kr_plugin_api::manifest::{Manifest, Session};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Writes the files of all programs, as this version of `kr` has them.
pub fn write() -> io::Result<()> {
    let root = paths::root();
    let mut set = Vec::new();
    for (id, manifest) in super::shipped() {
        for (path, text) in files(&id, &manifest, &paths::this_kr(), &root) {
            set.push((root.join(path), text));
        }
    }
    put(&set)
}

/// Where each file of this plugin goes on this system, and its text.
fn files(id: &str, manifest: &Manifest, kr: &Path, root: &Path) -> Vec<(PathBuf, String)> {
    if manifest.shell.is_some() {
        return Vec::new();
    }
    let texts = kr_plugins::files(id);
    let here = manifest.files.iter().filter(|file| !file.not_on.contains(&super::here()));
    let files = here.filter_map(|file| {
        let path = PathBuf::from(&file.path);
        // Below our folder and nowhere else.
        let below = path.components().all(|part| matches!(part, Component::Normal(_)));
        let (_, text) = texts.iter().find(|(name, _)| *name == file.from).filter(|_| below)?;
        Some((path, in_json(text, kr, root)))
    });
    files.collect()
}

/// Such files are JSON, where a placeholder is a whole string.
fn in_json(text: &str, kr: &Path, root: &Path) -> String {
    let bin = kr.parent().unwrap_or(kr);
    let places = [("\"{kr}\"", kr), ("\"{bin}\"", bin), ("\"{root}\"", root)];
    places.into_iter().fold(text.to_owned(), |text, (name, path)| {
        text.replace(name, &serde_json::Value::from(path.to_string_lossy()).to_string())
    })
}

/// Writes what is new beside what is there, and then puts all of it in place at once, because
/// programs start while an update does this. One may be reading a file right now, so each is replaced
/// whole.
pub fn put(set: &[(PathBuf, String)]) -> io::Result<()> {
    let mut new = Vec::new();
    for (file, text) in set {
        if std::fs::read(file).is_ok_and(|old| old == text.as_bytes()) {
            continue;
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let beside = beside(file);
        std::fs::write(&beside, text)?;
        new.push((beside, file));
    }
    new.into_iter().try_for_each(|(beside, file)| std::fs::rename(beside, file))
}

pub fn beside(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!(".{name}.{}", std::process::id()))
}

/// The variables that every new session gets for the programs that it may start.
pub fn surround(env: &mut Vec<(OsString, OsString)>) {
    let root = paths::root();
    for (_, manifest) in super::shipped() {
        add(env, &manifest.session, &root);
    }
}

fn add(env: &mut Vec<(OsString, OsString)>, session: &Session, root: &Path) {
    for (name, value) in filled(&session.set, root) {
        env.retain(|(old, _)| !is(old, &name));
        env.push((name.into(), value.into()));
    }
    // Ours comes after the person's own, and once, also in a session that is started from another.
    for (name, ours) in filled(&session.add, root) {
        let old = env.iter().position(|(old, _)| is(old, &name)).map(|at| env.remove(at).1);
        let old = old.unwrap_or_default();
        let theirs = std::env::split_paths(&old)
            .filter(|path| *path != Path::new(&ours) && !path.as_os_str().is_empty());
        let all: Vec<_> = theirs.chain([PathBuf::from(&ours)]).collect();
        if let Ok(all) = std::env::join_paths(all) {
            env.push((name.into(), all));
        }
    }
}

/// Takes from this process what the program that it is about to become isn't to have. Only while no
/// other thread runs.
pub fn hide(session: &Session) {
    for (name, value) in filled(&session.hide, &paths::root()) {
        // SAFETY: no other thread reads the variables, as whoever calls this has seen to.
        unsafe {
            match value.as_str() {
                "" => std::env::remove_var(name),
                value => std::env::set_var(name, value),
            }
        }
    }
}

/// The variables with their placeholders filled in. Nothing for the value: it is taken away.
pub(super) fn filled(all: &BTreeMap<String, String>, root: &Path) -> Vec<(String, String)> {
    let root = root.to_string_lossy();
    let fill = |value: &String| value.replace("{none}", "").replace("{root}", &root);
    all.iter().map(|(name, value)| (name.clone(), fill(value))).collect()
}

fn is(one: &OsString, name: &str) -> bool {
    one == name || cfg!(windows) && one.eq_ignore_ascii_case(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_is_whole_and_reads_whatever_our_folder_is_called() {
        let root = Path::new("/home/it's \\ \" \u{a3}/.kalareach");
        let kr = root.join("bin/kr");
        let mut found = 0;
        for (id, manifest) in super::super::shipped() {
            let named = manifest.files.iter().filter(|_| manifest.shell.is_none());
            let named = named.filter(|file| !file.not_on.contains(&crate::plugins::here())).count();
            let files = files(&id, &manifest, &kr, root);
            assert_eq!(files.len(), named, "{id} lacks a file");
            for (path, text) in files {
                let read: serde_json::Value = serde_json::from_str(&text).unwrap();
                let read = read.to_string();
                assert!(!["{kr}", "{root}", "{bin}"].iter().any(|name| read.contains(name)));
                if text.contains("hook") {
                    let whole = serde_json::Value::from(kr.to_string_lossy()).to_string();
                    assert!(read.contains(&whole), "{}", path.display());
                }
                found += 1;
            }
        }
        assert!(found > 0);
    }

    #[test]
    fn a_file_stays_below_our_folder() {
        for path in ["../x.json", "/etc/x.json", "a/../../x.json"] {
            let manifest = format!(
                "version = 2\ninterface = 1\nname = 'X'\n\
                 [[file]]\npath = '{path}'\nfrom = 'files/hooks.json'"
            );
            let manifest: Manifest = toml::from_str(&manifest).unwrap();
            let found = files("claude", &manifest, Path::new("kr"), Path::new("root"));
            assert!(found.is_empty(), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_session_keeps_what_the_person_has_in_a_list() {
        let session: Session =
            toml::from_str("[add]\nDIRS = '{root}/ours'\n[set]\nONE = '{root}'").unwrap();
        for (before, after) in [
            (None, "/r/ours"),
            (Some(""), "/r/ours"),
            (Some("/a:/b"), "/a:/b:/r/ours"),
            // A session from within a session.
            (Some("/a:/r/ours"), "/a:/r/ours"),
        ] {
            let mut env = vec![("ONE".into(), "theirs".into()), ("X".into(), "y".into())];
            env.extend(before.map(|before| ("DIRS".into(), before.into())));
            add(&mut env, &session, Path::new("/r"));
            env.sort();
            let new = [("DIRS", after), ("ONE", "/r"), ("X", "y")];
            assert_eq!(env, new.map(|(name, value)| (name.into(), value.into())));
        }
    }
}
