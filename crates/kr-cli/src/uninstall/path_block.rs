//! The search path block that `kr setup` wrote into a profile file, and its removal.
//!
//! The block is found by its two marked lines in each file that setup's record names. Only
//! those lines go; every other line of the file stays as it is, and so does the file. A profile
//! that is not inside the home folder, or a link that leads out of it, is not touched.

use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;

use crate::setup::path;
use crate::setup::plan::{Loaded, Record};

/// What looking at the profile files found.
pub(super) enum Look {
    /// Setup recorded no profile file, so there is no block to look for.
    NoRecord,
    /// The record could not be read as setup wrote it, or is of a newer format.
    UnreadableRecord,
    /// Each recorded file, and what it holds.
    Files(Vec<(PathBuf, Held)>),
}

/// What the recorded profile file holds.
pub(super) enum Held {
    /// The file is not there, or holds no whole block.
    Nothing,
    /// The file holds the block, and may be changed: its resolved path and its bytes.
    Block(PathBuf, Vec<u8>),
    /// The file holds the block, or may, and is not changed, for this reason.
    Refused(Shown),
}

/// What the removal came to.
pub(super) enum Taken {
    /// Nothing was there to take out.
    Nothing,
    /// The block is out of the file.
    Out(PathBuf),
    /// The file stays as it was, for this reason.
    Stays(PathBuf, Shown),
}

/// Looks at the profile files that setup's record names, without changing anything.
pub(super) fn look(state_root: &Path, home: &Path) -> Look {
    match Record::read(state_root) {
        Loaded::Absent => Look::NoRecord,
        Loaded::Newer(_) | Loaded::Damaged(_) => Look::UnreadableRecord,
        Loaded::Found(record) if record.path_files.is_empty() => Look::NoRecord,
        Loaded::Found(record) => Look::Files(
            record
                .path_files
                .into_iter()
                .map(|file| {
                    let held = held_by(&file, home);
                    (file, held)
                })
                .collect(),
        ),
    }
}

/// What `file` holds, and whether it may be changed. Every refusal is made here, before a byte is
/// written.
fn held_by(file: &Path, home: &Path) -> Held {
    let outside = || {
        Held::Refused(shown!(
            "{} is not inside your home folder, or leads out of it, so it is left as it is",
            Shown::root(file)
        ))
    };
    let Ok(home_here) = std::fs::canonicalize(home) else {
        return Held::Refused(Shown::said(
            "your home folder could not be read, so no profile file is changed",
        ));
    };
    if !file.is_absolute() {
        return outside();
    }
    let resolved = match std::fs::canonicalize(file) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Held::Nothing,
        Err(error) => {
            return Held::Refused(shown!(
                "{} could not be looked at: {}",
                Shown::root(file),
                Shown::io(&error)
            ));
        }
    };
    if !resolved.starts_with(&home_here) {
        return outside();
    }
    if !std::fs::metadata(&resolved).is_ok_and(|metadata| metadata.is_file()) {
        return Held::Refused(shown!(
            "{} is not a regular file, so it is left as it is",
            Shown::root(file)
        ));
    }
    let Ok(bytes) = std::fs::read(&resolved) else {
        return Held::Refused(shown!(
            "{} could not be read, so it is left as it is",
            Shown::root(file)
        ));
    };
    if std::str::from_utf8(&bytes).is_err() {
        return Held::Refused(shown!(
            "{} is not text, so it is left as it is",
            Shown::root(file)
        ));
    }
    match path::holds(&bytes, file) {
        Ok(true) => Held::Block(resolved, bytes),
        Ok(false) => Held::Nothing,
        Err(why) => Held::Refused(why),
    }
}

/// The block as the file holds it: from the opening mark's line to the end of the closing mark's
/// line, with the line feed that ends it. Empty where the marks are not both there.
fn marked_block(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let Some(start) = text.find(path::BEGIN) else {
        return String::new();
    };
    let Some(close) = text[start..].find(path::END) else {
        return String::new();
    };
    let mut end = start + close + path::END.len();
    if text[end..].starts_with('\n') {
        end += 1;
    }
    text[start..end].to_owned()
}

/// Takes the block out of the profile file, and nothing else, where the file may be changed.
///
/// The file is written whole beside itself and moved over the old one, with its mode, so a failure
/// leaves the profile as it was.
pub(super) fn take_out(state_root: &Path, home: &Path) -> Vec<Taken> {
    let files = match look(state_root, home) {
        Look::NoRecord => return Vec::new(),
        Look::UnreadableRecord => {
            return vec![Taken::Stays(
                state_root.join(Record::FILE),
                Shown::said(
                    "the setup record could not be read, so the profile file that holds the \
                     search path block is not known",
                ),
            )];
        }
        Look::Files(files) => files,
    };
    files
        .into_iter()
        .map(|(file, held)| match held {
            Held::Nothing => Taken::Nothing,
            Held::Refused(why) => Taken::Stays(file, why),
            Held::Block(resolved, bytes) => {
                let changed = match path::without_block(&bytes, &marked_block(&bytes)) {
                    Ok(changed) => changed,
                    Err(why) => return Taken::Stays(file, why),
                };
                if changed == bytes {
                    return Taken::Nothing;
                }
                match replace(&resolved, &changed) {
                    Ok(()) => Taken::Out(file),
                    Err(why) => Taken::Stays(file, why),
                }
            }
        })
        .collect()
}

/// Writes `bytes` to a new file beside `target`, with its mode, and moves it over `target`.
fn replace(target: &Path, bytes: &[u8]) -> Result<(), Shown> {
    let failed = |error: &std::io::Error| {
        shown!(
            "{} could not be changed, and is as it was: {}",
            Shown::root(target),
            Shown::io(error)
        )
    };
    let metadata = std::fs::metadata(target).map_err(|error| failed(&error))?;
    let directory = target.parent().ok_or_else(|| {
        Shown::said("the profile file has no folder to be changed in, so it is left as it is")
    })?;
    let beside = directory.join(format!(".kr-uninstall-{}", kr_ipc::new_uuid()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(metadata.permissions().mode() & 0o777)
        .open(&beside)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&beside, target));
    if let Err(error) = written {
        // A copy that could not be moved is the one file this step made, by a name it made.
        let _ = std::fs::remove_file(&beside);
        return Err(failed(&error));
    }
    Ok(())
}
