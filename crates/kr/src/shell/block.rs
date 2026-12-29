// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A few marked lines at the top of a start file. The rest of the file stays as it was, byte for
//! byte, a link stays a link, and the file keeps its mode and owner.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown};
use std::path::{Path, PathBuf};

const FIRST: &[u8] = b"# >>> KalaReach";
const LAST: &[u8] = b"# <<< KalaReach";
/// In the first line when the file didn't exist before.
const MADE: &[u8] = b"(made for these lines)";
/// The byte order mark that some editors put at the start of a file.
const BOM: &[u8] = b"\xef\xbb\xbf";

/// Where the lines are in a file, and whether the file was made for them.
struct Found {
    from: usize,
    to: usize,
    made: bool,
}

pub fn add(file: &Path, lines: &[u8]) -> io::Result<()> {
    let old = match fs::read(file) {
        Ok(old) => Some(old),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let made = old.is_none();
    let old = old.unwrap_or_default();
    let found = find(&old, file)?;
    let made = found.as_ref().map_or(made, |found| found.made);
    let mut block =
        [FIRST, b": new terminal windows join by themselves. Delete these lines to stop."].concat();
    if made {
        block.push(b' ');
        block.extend(MADE);
    }
    for part in [b"\n", lines, b"\n", LAST, b"\n"] {
        block.extend(part);
    }
    let (from, to) = found.map_or_else(|| (top(&old), top(&old)), |found| (found.from, found.to));
    let new = [&old[..from], &block, &old[to..]].concat();
    if new == old && !made {
        return Ok(());
    }
    write(file, &new)
}

pub fn remove(file: &Path) -> io::Result<()> {
    let old = match fs::read(file) {
        Ok(old) => old,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(found) = find(&old, file)? else { return Ok(()) };
    let new = [&old[..found.from], &old[found.to..]].concat();
    if new.is_empty() && found.made {
        // What was made is where the links end. The links were there before.
        return fs::remove_file(follow(file)?);
    }
    write(file, &new)
}

fn find(content: &[u8], file: &Path) -> io::Result<Option<Found>> {
    let mut at = 0;
    let mut first: Option<(usize, bool)> = None;
    for line in content.split_inclusive(|&byte| byte == b'\n') {
        let next = at + line.len();
        let (at_text, line) = match line.strip_prefix(BOM) {
            Some(text) if at == 0 => (BOM.len(), text),
            _ => (at, line),
        };
        match first {
            None if line.starts_with(FIRST) => {
                let made = line.windows(MADE.len()).any(|part| part == MADE);
                first = Some((at_text, made));
            }
            Some((from, made)) if line.starts_with(LAST) => {
                return Ok(Some(Found { from, to: next, made }));
            }
            _ => {}
        }
        at = next;
    }
    if first.is_some() {
        // Somebody has been at them. Guessing where they end could lose their lines.
        let why =
            format!("the KalaReach lines in {} have no end. Delete them by hand", file.display());
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    Ok(None)
}

/// The place for new lines: the start of the file, after a byte order mark or a `#!` line.
fn top(content: &[u8]) -> usize {
    let mark = if content.starts_with(BOM) { BOM.len() } else { 0 };
    if content[mark..].starts_with(b"#!")
        && let Some(end) = content.iter().position(|&byte| byte == b'\n')
    {
        return end + 1;
    }
    mark
}

fn write(file: &Path, content: &[u8]) -> io::Result<()> {
    let target = follow(file)?;
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    let found = match fs::metadata(&target) {
        Ok(found) => Some(found),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    // SAFETY: takes no pointer.
    let me = unsafe { libc::geteuid() };
    // Replaced whole, so that a full disk can't leave half a start file.
    match found {
        Some(found) if found.uid() == me && found.nlink() == 1 => {
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            let new = target.with_file_name(format!(".{name}.kr-{}", std::process::id()));
            let _ = fs::remove_file(&new);
            let written = (|| {
                let mut out =
                    OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
                out.write_all(content)?;
                // The group first: changing it can clear bits of the mode.
                let _ = fchown(&out, None, Some(found.gid()));
                out.set_permissions(found.permissions())?;
                out.sync_all()?;
                fs::rename(&new, &target)
            })();
            if written.is_err() {
                let _ = fs::remove_file(&new);
            }
            written
        }
        // Writing into the file itself keeps another owner and a second name of it.
        Some(_) => in_place(&target, content),
        None => fs::write(&target, content).inspect_err(|_| {
            let _ = fs::remove_file(&target);
        }),
    }
}

/// The old content is kept beside the file until the new one is all there.
fn in_place(target: &Path, content: &[u8]) -> io::Result<()> {
    let put = |content: &[u8]| {
        let mut file = OpenOptions::new().write(true).truncate(true).open(target)?;
        file.write_all(content)?;
        file.sync_all()
    };
    // Fails here if the file can't be written at all.
    OpenOptions::new().write(true).open(target)?;
    let old = fs::read(target)?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let kept = target.with_file_name(format!("{name}.before-kalareach"));
    let mut backup = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&kept)?;
    if let Err(e) = backup.write_all(&old).and_then(|()| backup.sync_all()) {
        let _ = fs::remove_file(&kept);
        return Err(e);
    }
    if let Err(e) = put(content) {
        if put(&old).is_err() {
            let why = format!("{e}. What {} held is in {}", target.display(), kept.display());
            return Err(io::Error::new(e.kind(), why));
        }
        let _ = fs::remove_file(&kept);
        return Err(e);
    }
    fs::remove_file(&kept)
}

/// The file that a chain of links ends at, whether it is there yet or not.
fn follow(file: &Path) -> io::Result<PathBuf> {
    let mut at = file.to_path_buf();
    for _ in 0..32 {
        match fs::read_link(&at) {
            Ok(to) => at = at.parent().map_or_else(|| to.clone(), |folder| folder.join(&to)),
            Err(_) => return Ok(at),
        }
    }
    Err(io::Error::other(format!("{} is a link to itself", file.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn leaves_the_rest_of_a_start_file_exactly_as_it_was() {
        let folder = std::env::temp_dir().join(format!("kr-block-{}", std::process::id()));
        fs::create_dir_all(folder.join("dotfiles")).unwrap();
        let real = folder.join("dotfiles/rc");
        let link = folder.join(".zshrc");
        let original = b"#!/bin/zsh\nalias a=b\r\n\xff no newline at the end";
        fs::write(&real, original).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("dotfiles/rc", &link).unwrap();

        add(&link, b". x").unwrap();
        add(&link, b". y").unwrap();
        let with = fs::read(&real).unwrap();
        assert!(with.starts_with(b"#!/bin/zsh\n# >>> KalaReach"));
        assert_eq!(with.windows(3).filter(|part| part == b". y").count(), 1);
        assert!(!with.windows(3).any(|part| part == b". x"));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().mode() & 0o777, 0o640);
        remove(&link).unwrap();
        assert_eq!(fs::read(&real).unwrap(), original);

        // A file that didn't exist is gone again, and an empty one stays.
        let new = folder.join("new");
        add(&new, b". x").unwrap();
        remove(&new).unwrap();
        assert!(!new.exists());
        fs::write(&new, b"").unwrap();
        add(&new, b". x").unwrap();
        remove(&new).unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"");

        // A byte order mark stays first, and the lines behind it are found again.
        let marked = folder.join("marked");
        fs::write(&marked, b"\xef\xbb\xbfa\n").unwrap();
        add(&marked, b". x").unwrap();
        add(&marked, b". y").unwrap();
        remove(&marked).unwrap();
        assert_eq!(fs::read(&marked).unwrap(), b"\xef\xbb\xbfa\n");

        // A link to nothing is a link to nothing again, and two names of one file stay one file.
        let dangling = folder.join("dangling");
        symlink("dotfiles/later", &dangling).unwrap();
        add(&dangling, b". x").unwrap();
        remove(&dangling).unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink() && !dangling.exists());
        let other = folder.join("other");
        fs::hard_link(&marked, &other).unwrap();
        add(&marked, b". x").unwrap();
        assert_eq!(fs::read(&other).unwrap(), fs::read(&marked).unwrap());
        remove(&marked).unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"\xef\xbb\xbfa\n");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 6);
        fs::remove_dir_all(&folder).unwrap();
    }
}
