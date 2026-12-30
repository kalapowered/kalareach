// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The scripts that the line in a start file loads. All of them live in `kr`'s own folder.

use super::start::text;
use super::system;
use crate::paths;
use crate::plugins::{self, files::put};
use crate::shells::Shell;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The last try didn't write all of them.
static MISSING: AtomicBool = AtomicBool::new(false);

pub fn missing() -> bool {
    MISSING.load(Ordering::Relaxed)
}

/// Writes the files as this version of `kr` has them. Returns the shells whose plugin gave no
/// answer: those keep the files that they have.
pub fn write_files() -> io::Result<Vec<Shell>> {
    let silent = write();
    MISSING.store(!matches!(&silent, Ok(none) if none.is_empty()), Ordering::Relaxed);
    silent
}

fn write() -> io::Result<Vec<Shell>> {
    let root = paths::root();
    system::folder(&root.join("shell"))?;
    system::folder(&root.join("shims"))?;
    let (home, kr) = (text(&root)?, text(&paths::bin())?);
    let (mut set, mut silent) = (Vec::new(), Vec::new());
    for shell in Shell::one_of_each() {
        match scripts(&shell, &home, &kr) {
            Some(files) => {
                set.extend(files.into_iter().map(|(path, text)| (root.join(path), text)));
            }
            None => {
                // Once: it is tried again and again.
                if !missing() {
                    tracing::warn!("{}", super::start::no_answer(&shell));
                }
                silent.push(shell);
            }
        }
    }
    put(&set)?;
    system::shims(&root.join("shims"))?;
    Ok(silent)
}

fn scripts(shell: &Shell, root: &str, kr: &str) -> Option<Vec<(String, String)>> {
    let written = shell.scripts().into_iter().map(|(file, text)| {
        let text = filled(shell, text, root, kr)?;
        let text = file.ends.as_ref().map_or(text.clone(), |end| text.replace('\n', end));
        let mark = if file.bom { "\u{feff}" } else { "" };
        Some((file.path.clone(), format!("{mark}{text}")))
    });
    written.collect()
}

/// Each placeholder is a whole word of the script, written as its shell reads it. A folder can have
/// the name of one, so what was put in isn't looked at again.
fn filled(shell: &Shell, script: &str, root: &str, kr: &str) -> Option<String> {
    let mut words = Vec::new();
    let list = |all: Vec<String>| {
        let words: Option<Vec<_>> = all.iter().map(|it| shell.quote_in_script(it)).collect();
        Some(words?.join(" "))
    };
    let names = ["{root}", "{kr}", "{bin}", "{hides}", "{inside}"];
    for name in names.into_iter().filter(|&it| script.contains(it)) {
        let word = match name {
            "{root}" => shell.quote_in_script(root)?,
            "{kr}" => shell.quote_in_script(kr)?,
            "{bin}" => shell.quote_in_script(Path::new(kr).parent()?.to_str()?)?,
            "{hides}" => list(plugins::hides())?,
            _ => list(plugins::left_alone())?,
        };
        words.push((name, word));
    }
    let next = |rest: &str| {
        let found = words.iter().filter_map(|(name, word)| Some((rest.find(name)?, *name, word)));
        found.min_by_key(|(at, ..)| *at)
    };
    let (mut text, mut rest) = (String::new(), script);
    while let Some((at, name, word)) = next(rest) {
        text.extend([&rest[..at], word]);
        rest = &rest[at + name.len()..];
    }
    Some(text + rest)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::{Command, Stdio};

    #[test]
    fn each_shell_can_read_its_scripts_whatever_our_folder_is_called() {
        let root = "/home/it's \\ \u{a3} $(x) `y` {bin}/.kalareach";
        for shell in Shell::one_of_each() {
            let scripts = shell.scripts();
            let named = shell.facts().scripts.iter();
            let here = named.filter(|file| !file.not_on.contains(&crate::plugins::here()));
            assert_eq!(scripts.len(), here.count(), "{} lacks a script", shell.name());
            for (file, script) in scripts {
                let text = filled(&shell, script, root, &format!("{root}/bin/kr")).unwrap();
                // Each has the folder in its place, whose own name stays as it is.
                let count = |name| script.matches(name).count();
                let places = count("{root}") + count("{kr}") + count("{bin}");
                assert!(!text.contains("{root}") && !text.contains("{kr}"));
                assert_eq!(text.matches("{bin}").count(), places, "{}", file.path);
                let name = std::env::temp_dir().join(format!(
                    "kr-script-{}-{}",
                    std::process::id(),
                    Path::new(&file.path).file_name().unwrap().display()
                ));
                fs::write(&name, text).unwrap();
                // Without running it.
                let mut reads = Command::new(shell.kind());
                let read = reads.arg("-n").arg(&name).stdin(Stdio::null()).output();
                fs::remove_file(&name).unwrap();
                let Ok(read) = read else { continue };
                let said = String::from_utf8_lossy(&read.stderr);
                assert!(read.status.success() && said.is_empty(), "{}: {said}", file.path);
            }
        }
    }
}
