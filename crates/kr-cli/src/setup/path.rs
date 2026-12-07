//! The search path block of `kr setup`: which files it goes in, what it says, and how it is
//! written and taken out again.
//!
//! Setup writes ONE marked block into each file that the person's shell reads, and writes it once.
//! It only ever appends: no other byte of the file changes, the file keeps its mode, owner and
//! inode, and nothing is removed. The marks are what a removal finds the block by.
//!
//! A startup file is opened once, without following a link at its last name, and that open file is
//! the one that is checked, locked, read and appended to.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kr_client::shown;
use kr_client::shown::Shown;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::startup::HomeLayout;

/// The line that opens the block.
pub const BEGIN: &str = "# >>> kalareach: kr on the search path >>>";
/// The line that closes the block.
pub const END: &str = "# <<< kalareach: kr on the search path <<<";

/// The most of a startup file that setup reads. A larger file is refused.
pub const READ_LIMIT: u64 = 1 << 20;

/// How often, and how long apart, setup tries the lock of a startup file before it says that
/// another run holds it.
const LOCK_TRIES: u32 = 100;
const LOCK_PAUSE: Duration = Duration::from_millis(50);

/// The language the profile is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    /// `bash` and `zsh`.
    Posix,
    /// `fish`.
    Fish,
}

/// A file that holds the block, and the language it is read in.
#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    /// The profile file.
    pub file: PathBuf,
    /// How its lines are written.
    pub syntax: Syntax,
}

kr_client::debug_as_name!(Profile);

/// Where the block goes.
#[derive(Clone, PartialEq, Eq)]
pub enum Choice {
    /// The block goes into each of these files: every file that a new terminal of the shell reads.
    Files(Vec<Profile>),
    /// The shell reads no profile that setup writes: setup writes nothing and says what to add.
    ByHand,
}

kr_client::debug_as_name!(Choice);

/// What a block write came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// The block was appended.
    Written,
    /// The file already holds the block, and was not touched.
    Already,
}

/// The files of the person's shell, named by the file name of `$SHELL`. They are the files that
/// `kr shell install` writes, so a new terminal reads them: the interactive file of zsh, inside
/// `ZDOTDIR` where that is set; for bash on a Mac the login file that bash reads now (Terminal
/// starts login shells), and elsewhere that file and `.bashrc`; fish's `config.fish`, under
/// `XDG_CONFIG_HOME` where that is set. A shell that reads none of these gets nothing written.
#[must_use]
pub fn choose(layout: &HomeLayout, shell: Option<&str>, macos: bool) -> Choice {
    let posix = |kind: ShellKind| -> Vec<Profile> {
        layout
            .targets(kind)
            .into_iter()
            .map(|target| Profile {
                file: target.path,
                syntax: Syntax::Posix,
            })
            .collect()
    };
    let files = match shell {
        Some("zsh") => posix(ShellKind::Zsh),
        Some("bash") => {
            let mut files = posix(ShellKind::Bash);
            if macos {
                // The login file is the last of the two, and the only one a Terminal window reads.
                files = files.pop().into_iter().collect();
            }
            files
        }
        Some("fish") => vec![Profile {
            file: layout
                .xdg_config_home
                .clone()
                .unwrap_or_else(|| layout.home.join(".config"))
                .join("fish")
                .join("config.fish"),
            syntax: Syntax::Fish,
        }],
        _ => Vec::new(),
    };
    if files.is_empty() {
        Choice::ByHand
    } else {
        Choice::Files(files)
    }
}

/// The block that puts `directory` on the search path, or nothing where the directory's name has
/// a character that a quoted profile line cannot hold safely. The line leaves the directory alone
/// where the path already names it, so that a shell that reads two of the files has it once.
#[must_use]
pub fn block(syntax: Syntax, directory: &Path) -> Option<String> {
    let text = directory.to_str()?;
    let unsafe_character = |character: char| {
        matches!(
            character,
            '"' | '$' | '`' | '\\' | '!' | ':' | '\n' | '\r' | '\0'
        )
    };
    if text.is_empty() || !directory.is_absolute() || text.chars().any(unsafe_character) {
        return None;
    }
    let line = match syntax {
        Syntax::Posix => format!(
            "case \":$PATH:\" in *\":{text}:\"*) ;; *) export PATH=\"{text}:$PATH\" ;; esac"
        ),
        // `set -gx` holds for the session only, and `contains` and `set` are in every fish.
        Syntax::Fish => format!("contains -- \"{text}\" $PATH; or set -gx PATH \"{text}\" $PATH"),
    };
    Some(format!("{BEGIN}\n{line}\n{END}\n"))
}

/// Where the lines of `bytes` that are one of the two marks stand.
struct Marks {
    begin: Vec<usize>,
    end: Vec<usize>,
}

fn marks(bytes: &[u8]) -> Marks {
    let mut found = Marks {
        begin: Vec::new(),
        end: Vec::new(),
    };
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line == BEGIN.as_bytes() {
            found.begin.push(index);
        } else if line == END.as_bytes() {
            found.end.push(index);
        }
    }
    found
}

/// Whether `bytes` hold a whole block: one opening line and, after it, one closing line.
///
/// # Errors
///
/// Says why a file whose marks do not make one block is left alone: a mark that stands alone, a
/// doubled mark or marks in the wrong order.
pub fn holds(bytes: &[u8], file: &Path) -> Result<bool, Shown> {
    let found = marks(bytes);
    match (found.begin.as_slice(), found.end.as_slice()) {
        ([], []) => Ok(false),
        ([begin], [end]) if begin < end => Ok(true),
        _ => Err(shown!(
            "{} has a mark of setup's block that stands alone, twice or out of order, so setup \
             writes nothing there: take the marked lines out by hand, then run setup again",
            Shown::root(file)
        )),
    }
}

/// What is appended to `bytes` to give them `block`: one line feed to set the block apart, unless
/// the file is empty, and the block. A removal takes out that line feed with the block.
#[must_use]
pub fn addition(bytes: &[u8], block: &str) -> String {
    if bytes.is_empty() {
        block.to_owned()
    } else {
        format!("\n{block}")
    }
}

/// `bytes` with the block that [`addition`] wrote taken out, with the line feed that set it apart:
/// what the file was before. Bytes that hold no mark come back as they were.
///
/// # Errors
///
/// Refuses, and says so, any other form of the marks: a mark alone, a mark twice, or lines between
/// the marks that are not the block's own.
pub fn without_block(bytes: &[u8], block: &str) -> Result<Vec<u8>, Shown> {
    let found = marks(bytes);
    if found.begin.is_empty() && found.end.is_empty() {
        return Ok(bytes.to_vec());
    }
    let needle = block.as_bytes();
    let at_a_line_start = |start: &usize| *start == 0 || bytes[*start - 1] == b'\n';
    let whole: Vec<usize> = if bytes.len() < needle.len() {
        Vec::new()
    } else {
        (0..=bytes.len() - needle.len())
            .filter(|start| bytes[*start..].starts_with(needle) && at_a_line_start(start))
            .collect()
    };
    let [start] = whole.as_slice() else {
        return Err(Shown::said(
            "the marked lines are not the block that setup writes, so setup does not take them \
             out: remove them by hand",
        ));
    };
    if found.begin.len() != 1 || found.end.len() != 1 {
        return Err(Shown::said(
            "the marks of setup's block stand more than once, so setup does not take them out: \
             remove them by hand",
        ));
    }
    let first = start.saturating_sub(1);
    Ok([&bytes[..first], &bytes[start + needle.len()..]].concat())
}

fn failed(profile: &Profile, error: &std::io::Error) -> Shown {
    shown!(
        "{} could not be changed: {}",
        Shown::root(&profile.file),
        Shown::io(error)
    )
}

fn leaves_home(profile: &Profile) -> Shown {
    shown!(
        "{} leads out of your home folder, so setup does not write it",
        Shown::root(&profile.file)
    )
}

fn not_regular(profile: &Profile) -> Shown {
    shown!(
        "{} is not a regular file, so setup does not write it",
        Shown::root(&profile.file)
    )
}

/// How a startup file is opened: a read, or the write that appends the block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Read,
    Append,
}

/// Opens the profile file and checks the file that was opened.
///
/// The name's own metadata is read first: a link whose target is not there is refused, a link
/// that leaves the home folder is refused, and a file that is not there is made exclusively (for
/// an append) or is not a file at all (for a read, which gives `None`). A file that is there is
/// opened without following a link at its last name. The OPENED file must be a regular file, the
/// same one that the name leads to now, and inside the home folder by its real path.
fn open(profile: &Profile, home: &Path, how: Open) -> Result<Option<File>, Shown> {
    let home_here = std::fs::canonicalize(home).map_err(|error| failed(profile, &error))?;
    let (Some(name), Some(parent)) = (profile.file.file_name(), profile.file.parent()) else {
        return Err(leaves_home(profile));
    };
    if how == Open::Append {
        // The deepest name that is there decides where the write lands: nothing is created below
        // a folder that leads out of the home folder, or below a link whose target is not there.
        let mut ancestor = parent;
        while matches!(
            std::fs::symlink_metadata(ancestor),
            Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            ancestor = ancestor.parent().ok_or_else(|| leaves_home(profile))?;
        }
        let ancestor_here = dangling_or(profile, std::fs::canonicalize(ancestor))?;
        if !ancestor_here.starts_with(&home_here) {
            return Err(leaves_home(profile));
        }
        std::fs::create_dir_all(parent).map_err(|error| failed(profile, &error))?;
    }
    let parent_here = match std::fs::canonicalize(parent) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && how == Open::Read => {
            return Ok(None);
        }
        Err(error) => return Err(failed(profile, &error)),
    };
    if !parent_here.starts_with(&home_here) {
        return Err(leaves_home(profile));
    }
    let target = parent_here.join(name);
    let existing = match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(failed(profile, &error)),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let resolved = dangling_or(profile, std::fs::canonicalize(&target))?;
            if !resolved.starts_with(&home_here) {
                return Err(leaves_home(profile));
            }
            Some(resolved)
        }
        Ok(_) => Some(target.clone()),
    };
    let file = match existing {
        Some(path) => {
            let metadata = std::fs::metadata(&path).map_err(|error| failed(profile, &error))?;
            if !metadata.is_file() {
                return Err(not_regular(profile));
            }
            open_existing(&path, how).map_err(|error| failed(profile, &error))?
        }
        None if how == Open::Append => {
            create_new(&target).map_err(|error| failed(profile, &error))?
        }
        None => return Ok(None),
    };
    check_opened(profile, &file, &target, &home_here)?;
    Ok(Some(file))
}

/// A canonical path, or the words for a link whose target is missing.
fn dangling_or(profile: &Profile, resolved: std::io::Result<PathBuf>) -> Result<PathBuf, Shown> {
    resolved.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            shown!(
                "{} leads through a link whose target is not there, so setup does not write it",
                Shown::root(&profile.file)
            )
        } else {
            failed(profile, &error)
        }
    })
}

#[cfg(unix)]
fn open_existing(path: &Path, how: Open) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // No link at the last name is followed, and a file that turned into a FIFO does not block.
    OpenOptions::new()
        .read(true)
        .append(how == Open::Append)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_existing(path: &Path, how: Open) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .append(how == Open::Append)
        .open(path)
}

fn create_new(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn same_file(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_file(_left: &std::fs::Metadata, _right: &std::fs::Metadata) -> bool {
    true
}

/// Checks the file that was opened: a regular file, the one the name leads to now, and inside the
/// home folder by its real path.
fn check_opened(
    profile: &Profile,
    file: &File,
    target: &Path,
    home_here: &Path,
) -> Result<(), Shown> {
    let opened = file.metadata().map_err(|error| failed(profile, &error))?;
    if !opened.is_file() {
        return Err(not_regular(profile));
    }
    let now = dangling_or(profile, std::fs::canonicalize(target))?;
    if !now.starts_with(home_here) {
        return Err(leaves_home(profile));
    }
    let named = std::fs::metadata(&now).map_err(|error| failed(profile, &error))?;
    if same_file(&opened, &named) {
        Ok(())
    } else {
        Err(shown!(
            "{} changed while setup opened it, so setup does not write it",
            Shown::root(&profile.file)
        ))
    }
}

/// The ONE reader of a startup file: the open file, read from its start, up to [`READ_LIMIT`].
fn read_bounded(profile: &Profile, file: &File) -> Result<Vec<u8>, Shown> {
    let mut bytes = Vec::new();
    file.take(READ_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failed(profile, &error))?;
    if bytes.len() as u64 > READ_LIMIT {
        return Err(shown!(
            "{} is larger than {} bytes, so setup does not read it",
            Shown::root(&profile.file),
            READ_LIMIT
        ));
    }
    Ok(bytes)
}

/// Whether the profile file already holds the block. A file that is not there holds none.
///
/// # Errors
///
/// Says why the file cannot be read as a startup file: a link whose target is missing or that
/// leaves the home folder, a file that is not a regular one or is too large, or marks that do not
/// make one block.
pub fn is_in(profile: &Profile, home: &Path) -> Result<bool, Shown> {
    match open(profile, home, Open::Read)? {
        None => Ok(false),
        Some(file) => holds(&read_bounded(profile, &file)?, &profile.file),
    }
}

/// Appends the block that puts `directory` on the search path to the profile, once.
///
/// The profile has to be a regular file inside `home` by its real path, and so does every
/// directory above it that the write makes. The file is locked from the read to the append, so
/// that two runs write one block.
///
/// # Errors
///
/// Says why the block was not written. A write that failed half way is cut back to what the file
/// was.
pub fn add(profile: &Profile, home: &Path, directory: &Path) -> Result<Added, Shown> {
    let Some(block) = block(profile.syntax, directory) else {
        return Err(Shown::said(
            "the directory of kr has a character that a profile line cannot hold safely",
        ));
    };
    let Some(mut file) = open(profile, home, Open::Append)? else {
        return Err(not_regular(profile));
    };
    lock(profile, &file)?;
    let bytes = read_bounded(profile, &file)?;
    if holds(&bytes, &profile.file)? {
        return Ok(Added::Already);
    }
    let before = bytes.len() as u64;
    let written = file
        .write_all(addition(&bytes, &block).as_bytes())
        .and_then(|()| file.flush());
    match written {
        Ok(()) => Ok(Added::Written),
        Err(error) => {
            let cut = file.set_len(before).is_ok();
            Err(shown!(
                "{} could not be changed: {}{}",
                Shown::root(&profile.file),
                Shown::io(&error),
                if cut {
                    "; the file is as it was"
                } else {
                    "; check the end of the file by hand"
                }
            ))
        }
    }
}

/// Holds the advisory lock of the open file, trying for a bounded time.
fn lock(profile: &Profile, file: &File) -> Result<(), Shown> {
    for _ in 0..LOCK_TRIES {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_PAUSE),
            Err(TryLockError::Error(error)) => return Err(failed(profile, &error)),
        }
    }
    Err(shown!(
        "{} is in use by another run of setup: wait for it, then run setup again",
        Shown::root(&profile.file)
    ))
}
