//! The search path block that `kr setup` wrote into a profile file, and its removal.
//!
//! The block is the one that setup writes for the folder this `kr` runs from, in each file that
//! setup's record names. Setup's own functions give the block's text and say whether a file holds
//! exactly that block. Only that block goes; every other line of the file stays as it is, and so
//! does the file. A file whose block is not the one setup would write now, a profile that is not
//! inside the home folder, and a link that leads out of it are not touched.

use std::io::{Read as _, Write as _};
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
    /// The file is not there, or holds no block.
    Nothing,
    /// The file holds exactly the block that setup writes, and may be changed: its resolved path,
    /// its bytes and the block's text.
    Block(PathBuf, Vec<u8>, String),
    /// The file holds a block, or may, and is not changed, for this reason.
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

/// Looks at the profile files that setup's record names, without changing anything. `directory`
/// is the folder this `kr` runs from, which the block names.
pub(super) fn look(state_root: &Path, home: &Path, directory: Option<&Path>) -> Look {
    match Record::read(state_root) {
        Loaded::Absent => Look::NoRecord,
        Loaded::Newer(_) | Loaded::Large(_) | Loaded::Damaged(_) => Look::UnreadableRecord,
        Loaded::Found(record) if record.path_files.is_empty() => Look::NoRecord,
        Loaded::Found(record) => Look::Files(
            record
                .path_files
                .into_iter()
                .map(|file| {
                    let held = held_by(&file, home, directory);
                    (file, held)
                })
                .collect(),
        ),
    }
}

/// What `file` holds, and whether it may be changed. Every refusal is made here, before a byte is
/// written.
fn held_by(file: &Path, home: &Path, directory: Option<&Path>) -> Held {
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
    let Some(directory) = directory else {
        return Held::Refused(Shown::said(
            "the folder this kr runs from could not be found, so the block that setup writes for \
             it is not known and the profile file is left as it is",
        ));
    };
    let profile = path::Profile::recorded(file.to_path_buf());
    let Some(block) = path::block(profile.syntax, directory) else {
        return Held::Refused(shown!(
            "the folder {} has a character that a profile line cannot hold safely, so the block \
             that setup writes for it is not known and {} is left as it is",
            Shown::root(directory),
            Shown::root(file)
        ));
    };
    let mut bytes = Vec::new();
    let read = std::fs::File::open(&resolved)
        .and_then(|opened| opened.take(path::READ_LIMIT + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return Held::Refused(shown!(
            "{} could not be read, so it is left as it is",
            Shown::root(file)
        ));
    }
    if u64::try_from(bytes.len()).is_ok_and(|length| length > path::READ_LIMIT) {
        return Held::Refused(shown!(
            "{} is larger than setup reads, so it is left as it is",
            Shown::root(file)
        ));
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Held::Refused(shown!(
            "{} is not text, so it is left as it is",
            Shown::root(file)
        ));
    }
    match path::holds(&bytes, &profile, directory) {
        Ok(path::Held::Yes) => Held::Block(resolved, bytes, block),
        Ok(path::Held::No) => Held::Nothing,
        Ok(path::Held::Another(words)) => Held::Refused(words),
        Err(why) => Held::Refused(why),
    }
}

/// Takes the block out of each profile file that holds it, and nothing else, where the file may be
/// changed.
///
/// Each file is written whole beside itself and moved over the old one, with its mode, so a
/// failure leaves the profile as it was.
pub(super) fn take_out(state_root: &Path, home: &Path, directory: Option<&Path>) -> Vec<Taken> {
    let files = match look(state_root, home, directory) {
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
            Held::Block(resolved, bytes, block) => {
                let changed = match path::without_block(&bytes, &block) {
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
