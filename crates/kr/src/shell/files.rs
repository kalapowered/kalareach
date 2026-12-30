// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The scripts that the line in a start file loads. All of them live in `kr`'s own folder.

use super::system;
use crate::paths;
use crate::plugins;
use crate::shells::Shell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Every shell has sh or itself run it, to see whether a window is left alone.
const ALONE: (&str, &str) = ("shell/alone.sh", include_str!("scripts/alone.sh"));

/// Writes the files as this version of `kr` has them.
pub fn write_files() -> io::Result<()> {
    let root = paths::root();
    system::folder(&root.join("shell"))?;
    system::folder(&root.join("shims"))?;
    let mut set = vec![(root.join(ALONE.0), ALONE.1.to_owned())];
    for shell in Shell::one_of_each() {
        for (file, text) in shell.scripts() {
            let text = filled(&shell, text, &root, &paths::bin())?;
            let text = file.ends.as_ref().map_or(text.clone(), |end| text.replace('\n', end));
            let mark = if file.bom { "\u{feff}" } else { "" };
            set.push((root.join(&file.path), format!("{mark}{text}")));
        }
    }
    put(&set)?;
    system::shims(&root.join("shims"))
}

/// Each placeholder is a whole word of the script, written as its shell reads it.
fn filled(shell: &Shell, script: &str, root: &Path, kr: &Path) -> io::Result<String> {
    let bin = kr.parent().unwrap_or(kr);
    let mut text = script.to_owned();
    for (name, path) in [("{root}", root), ("{kr}", kr), ("{bin}", bin)] {
        if text.contains(name) {
            text = text.replace(name, &word(shell, &super::start::text(path)?)?);
        }
    }
    if text.contains("{hides}") {
        let words = plugins::hides().iter().map(|one| word(shell, one)).collect::<io::Result<_>>();
        text = text.replace("{hides}", &Vec::join(&words?, " "));
    }
    Ok(text)
}

fn word(shell: &Shell, text: &str) -> io::Result<String> {
    shell.quote(text).ok_or_else(|| super::start::no_answer(shell))
}

/// Writes what is new beside what is there, and then puts all of it in place at once, because
/// shells start while an update does this. One may be reading a file right now, so each is replaced
/// whole.
fn put(set: &[(PathBuf, String)]) -> io::Result<()> {
    let mut new = Vec::new();
    for (file, text) in set {
        if fs::read(file).is_ok_and(|old| old == text.as_bytes()) {
            continue;
        }
        let beside = beside(file);
        fs::write(&beside, text)?;
        new.push((beside, file));
    }
    new.into_iter().try_for_each(|(beside, file)| fs::rename(beside, file))
}

pub fn beside(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!(".{name}.{}", std::process::id()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn each_shell_can_read_its_scripts_whatever_our_folder_is_called() {
        let root = Path::new("/home/it's \\ \u{a3} $(x) `y`/.kalareach");
        for shell in Shell::one_of_each() {
            let scripts = shell.scripts();
            let named = shell.facts().scripts.iter();
            let here = named.filter(|file| !file.not_on.contains(&crate::plugins::here()));
            assert_eq!(scripts.len(), here.count(), "{} lacks a script", shell.name());
            for (file, text) in scripts {
                let text = filled(&shell, text, root, &root.join("bin/kr")).unwrap();
                assert!(!["{root}", "{kr}", "{bin}"].iter().any(|name| text.contains(name)));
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
