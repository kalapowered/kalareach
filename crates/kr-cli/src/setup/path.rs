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

/// The name of the profile file that fish reads, which is the one file that holds a block in the
/// syntax of fish.
const FISH_FILE: &str = "config.fish";

impl Profile {
    /// The profile that setup's record names by `file`: the file of fish holds the block in the
    /// syntax of fish, and every other file holds it in the syntax of the POSIX shells. This is the
    /// reverse of [`choose`], which gives each file its syntax.
    #[must_use]
    pub fn recorded(file: PathBuf) -> Self {
        let syntax = if file.file_name().is_some_and(|name| name == FISH_FILE) {
            Syntax::Fish
        } else {
            Syntax::Posix
        };
        Self { file, syntax }
    }
}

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

/// The files of the person's shell, named by the file name of `$SHELL`. A new terminal reads them:
/// for zsh and bash they are the files that `kr shell install` writes (the interactive file of
/// zsh, inside `ZDOTDIR` where that is set; for bash on a Mac the login file that bash reads now,
/// since Terminal starts login shells, and elsewhere that file and `.bashrc`); for fish it is
/// `config.fish`, under `XDG_CONFIG_HOME` where that is set, and not the file that `kr shell
/// install` writes. A shell that reads none of these gets nothing written.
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
                .join(FISH_FILE),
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
    let line = line(syntax, directory)?;
    Some(format!("{BEGIN}\n{line}\n{END}\n"))
}

/// The one line of the block, or nothing where the directory's name has a character that a quoted
/// profile line cannot hold safely.
#[must_use]
pub fn line(syntax: Syntax, directory: &Path) -> Option<String> {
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
    Some(match syntax {
        Syntax::Posix => format!(
            "case \":$PATH:\" in *\":{text}:\"*) ;; *) export PATH=\"{text}:$PATH\" ;; esac"
        ),
        // `set -gx` holds for the session only, and `contains` and `set` are in every fish.
        Syntax::Fish => format!("contains -- \"{text}\" $PATH; or set -gx PATH \"{text}\" $PATH"),
    })
}

/// The directory that a block's line names, where the line is the one that [`line`] writes.
fn directory_of(syntax: Syntax, line: &str) -> Option<&str> {
    let (first, rest) = match syntax {
        Syntax::Posix => line
            .strip_prefix("case \":$PATH:\" in *\":")?
            .split_once(":\"*) ;; *) export PATH=\"")?,
        Syntax::Fish => line
            .strip_prefix("contains -- \"")?
            .split_once("\" $PATH; or set -gx PATH \"")?,
    };
    let second = match syntax {
        Syntax::Posix => rest.strip_suffix(":$PATH\" ;; esac")?,
        Syntax::Fish => rest.strip_suffix("\" $PATH")?,
    };
    (first == second).then_some(first)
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

/// What a startup file says of the block that puts one directory on the search path.
#[derive(Clone, Debug)]
pub enum Held {
    /// No mark of setup's block is in the file.
    No,
    /// The file holds exactly the block that setup writes for this directory.
    Yes,
    /// The file holds a whole block between setup's marks that is not the block for this
    /// directory. Setup writes nothing over it; the words name both directories, where the block
    /// names one, and the one line to change. A block for this directory whose line ends were
    /// changed is here too, and the words say so.
    Another(Shown),
}

/// The block that setup writes for `directory` in `profile`.
fn expected(profile: &Profile, directory: &Path) -> Result<String, Shown> {
    block(profile.syntax, directory).ok_or_else(|| {
        shown!(
            "{} has a character that a profile line cannot hold safely, so setup does not write it",
            Shown::root(directory)
        )
    })
}

/// Where `block` stands in `bytes`: from a line start, whole, and followed by a line feed or the
/// end of the bytes. The range ends after that line feed. A file that ends in the block's last
/// line without a line feed holds the block as well.
fn find_block(bytes: &[u8], block: &str) -> Vec<(usize, usize)> {
    let core = block.strip_suffix('\n').unwrap_or(block).as_bytes();
    let mut found = Vec::new();
    if core.is_empty() || bytes.len() < core.len() {
        return found;
    }
    for start in 0..=bytes.len() - core.len() {
        let at_a_line_start = start == 0 || bytes[start - 1] == b'\n';
        if !at_a_line_start || !bytes[start..].starts_with(core) {
            continue;
        }
        let after = start + core.len();
        match bytes.get(after) {
            None => found.push((start, after)),
            Some(b'\n') => found.push((start, after + 1)),
            Some(_) => {}
        }
    }
    found
}

/// `bytes` without the carriage return that ends a line: one that is followed by a line feed, or
/// that is the last byte.
fn without_carriage_returns(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .enumerate()
        .filter(|(index, byte)| {
            !(**byte == b'\r' && bytes.get(index + 1).is_none_or(|next| *next == b'\n'))
        })
        .map(|(_, byte)| *byte)
        .collect()
}

/// What `bytes`, the content of `profile`, say of the block for `directory`: no block, the block of
/// this directory, or a whole block that is another one.
///
/// # Errors
///
/// Says why a file whose marks do not make one block is left alone: a mark that stands alone, a
/// doubled mark or marks in the wrong order.
pub fn holds(bytes: &[u8], profile: &Profile, directory: &Path) -> Result<Held, Shown> {
    let found = marks(bytes);
    let (begin, end) = match (found.begin.as_slice(), found.end.as_slice()) {
        ([], []) => return Ok(Held::No),
        ([begin], [end]) if begin < end => (*begin, *end),
        _ => {
            return Err(shown!(
                "{} has a mark of setup's block that stands alone, twice or out of order, so setup \
                 writes nothing there: take the marked lines out by hand, then run setup again",
                Shown::root(&profile.file)
            ));
        }
    };
    let block = expected(profile, directory)?;
    if find_block(bytes, &block).len() == 1 {
        return Ok(Held::Yes);
    }
    // The block is whole but its lines end in a carriage return and a line feed, as an editor
    // makes them: it names this directory, so the words must not set it against itself.
    if find_block(&without_carriage_returns(bytes), &block).len() == 1 {
        return Ok(Held::Another(shown!(
            "{} holds setup's block for {}, but the line ends of the block were changed: set the \
             line ends of the block's lines back to a line feed alone, or take the block out, then \
             run setup again",
            Shown::root(&profile.file),
            Shown::root(directory)
        )));
    }
    // The marks stand in order, but what they hold is not this directory's block.
    let inside: Vec<&[u8]> = bytes
        .split(|byte| *byte == b'\n')
        .skip(begin + 1)
        .take(end - begin - 1)
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    let other = match inside.as_slice() {
        [line] => std::str::from_utf8(line)
            .ok()
            .and_then(|line| directory_of(profile.syntax, line)),
        _ => None,
    };
    let to_write = line_words(profile.syntax, directory);
    Ok(Held::Another(match other {
        Some(other) => shown!(
            "{} holds setup's block for {}, not for {}: change the line between its marks to `{}`, \
             or take the block out, then run setup again",
            Shown::root(&profile.file),
            Shown::root(Path::new(other)),
            Shown::root(directory),
            to_write
        ),
        None => shown!(
            "{} holds lines between setup's marks that are not setup's block for {}: change the \
             line between the marks to `{}`, or take the block out, then run setup again",
            Shown::root(&profile.file),
            Shown::root(directory),
            to_write
        ),
    }))
}

/// The words of [`line`], with the directory said whole as every path is.
fn line_words(syntax: Syntax, directory: &Path) -> Shown {
    match syntax {
        Syntax::Posix => shown!(
            "case \":$PATH:\" in *\":{}:\"*) ;; *) export PATH=\"{}:$PATH\" ;; esac",
            Shown::root(directory),
            Shown::root(directory)
        ),
        Syntax::Fish => shown!(
            "contains -- \"{}\" $PATH; or set -gx PATH \"{}\" $PATH",
            Shown::root(directory),
            Shown::root(directory)
        ),
    }
}

/// What is appended to `bytes` to give them `block`: one line feed that ends the file's last line
/// and sets the block apart, also where the file is empty, and the block. So the block is these
/// bytes: a line feed, the opening mark's line, the line of the search path, the closing mark's
/// line, each ended by a line feed. A removal takes out that line feed with the block.
#[must_use]
pub fn addition(block: &str) -> String {
    format!("\n{block}")
}

/// `bytes` with the block that [`addition`] wrote taken out, with the one line feed that set it
/// apart: what the file was before, also where the person has added lines above the block since.
/// Bytes that hold no mark come back as they were.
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
    let blocks = find_block(bytes, block);
    let [(start, after)] = blocks.as_slice() else {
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
    // The line feed before the block is the one that `addition` wrote: the byte before a line
    // start is always a line feed.
    let first = start.saturating_sub(1);
    Ok([&bytes[..first], &bytes[*after..]].concat())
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
    open_with(profile, home, how, &|_| {})
}

/// A profile path that setup uses: absolute, with no `.` or `..` part. `ZDOTDIR` and
/// `XDG_CONFIG_HOME` can name a relative path, or one that walks out past a folder that is not
/// there yet, so no folder is made for such a path.
fn plain(profile: &Profile) -> Result<(), Shown> {
    let text = profile.file.to_string_lossy();
    if profile.file.is_absolute()
        && text
            .split(['/', '\\'])
            .all(|part| part != "." && part != "..")
    {
        Ok(())
    } else {
        Err(shown!(
            "{} is not an absolute path without `.` and `..` parts, so setup does not write it",
            Shown::root(&profile.file)
        ))
    }
}

/// [`open`], calling `before_create` with the name just before a file that is not there is made:
/// where a case lets a second first run make the file at that moment.
fn open_with(
    profile: &Profile,
    home: &Path,
    how: Open,
    before_create: &dyn Fn(&Path),
) -> Result<Option<File>, Shown> {
    plain(profile)?;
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
            before_create(&target);
            match create_new(&target) {
                Ok(file) => file,
                // Another first run made the file just now: it is opened as one that was there,
                // and the lock waits for that run.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    open_existing(&target, how).map_err(|error| failed(profile, &error))?
                }
                Err(error) => return Err(failed(profile, &error)),
            }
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

/// What the profile file says of the block for `directory`. A file that is not there holds none.
///
/// # Errors
///
/// Says why the file cannot be read as a startup file: a link whose target is missing or that
/// leaves the home folder, a file that is not a regular one or is too large, or marks that do not
/// make one block.
pub fn held(profile: &Profile, home: &Path, directory: &Path) -> Result<Held, Shown> {
    match open(profile, home, Open::Read)? {
        None => Ok(Held::No),
        Some(file) => holds(&read_bounded(profile, &file)?, profile, directory),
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
/// was, unless another program wrote to the file meanwhile: then the file is left and the words
/// say that it may hold a partial block.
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
    match holds(&bytes, profile, directory)? {
        Held::Yes => return Ok(Added::Already),
        Held::Another(words) => return Err(words),
        Held::No => {}
    }
    let before = bytes.len() as u64;
    let appended = addition(&block);
    // The next run has to be able to read the file again: it is not written where the block would
    // take it past the limit of the reader.
    if before + appended.len() as u64 > READ_LIMIT {
        return Err(shown!(
            "{} is too large to take the block and still be read by setup (the limit is {} bytes), so setup does not write it",
            Shown::root(&profile.file),
            READ_LIMIT
        ));
    }
    append_whole(&mut file, profile, before, appended.as_bytes())?;
    Ok(Added::Written)
}

/// What the append needs of the open file. A case stands in for the file to fail a write, or to
/// let a second writer in.
trait Appended {
    /// Writes at the end of the file, and says how many bytes went in.
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<usize>;
    /// The file's length now.
    fn length(&self) -> std::io::Result<u64>;
    /// Cuts the file to `length` bytes.
    fn cut_to(&mut self, length: u64) -> std::io::Result<()>;
}

impl Appended for File {
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.write(bytes)
    }

    fn length(&self) -> std::io::Result<u64> {
        self.metadata().map(|metadata| metadata.len())
    }

    fn cut_to(&mut self, length: u64) -> std::io::Result<()> {
        self.set_len(length)
    }
}

/// Appends `bytes` to a file that held `before` bytes. A write that failed part of the way is cut
/// back to `before` only where the file is now `before` plus what setup itself wrote: the lock is
/// advisory, so another program can have appended meanwhile, and its bytes are not setup's to cut.
/// Otherwise the file is left, and the words say that it may hold a partial block.
fn append_whole(
    file: &mut impl Appended,
    profile: &Profile,
    before: u64,
    bytes: &[u8],
) -> Result<(), Shown> {
    let mut written = 0_usize;
    let error = loop {
        if written == bytes.len() {
            return Ok(());
        }
        match file.append(&bytes[written..]) {
            Ok(0) => break std::io::Error::from(std::io::ErrorKind::WriteZero),
            Ok(count) => written += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => break error,
        }
    };
    let ours = before + written as u64;
    let alone = matches!(file.length(), Ok(length) if length == ours);
    let note = if alone && file.cut_to(before).is_ok() {
        "; the file is as it was"
    } else if alone {
        "; the file may hold a partial block now: check the end of the file by hand"
    } else {
        "; the file may hold a partial block, and another program wrote to it meanwhile, so setup left it as it is: check the end of the file by hand"
    };
    Err(shown!(
        "{} could not be changed: {}{}",
        Shown::root(&profile.file),
        Shown::io(&error),
        note
    ))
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Appended, Open, Profile, Syntax, append_whole, open_with, read_bounded};

    #[test]
    fn a_path_that_walks_out_makes_no_folder() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("a home");
        for file in [
            home.join("missing")
                .join("..")
                .join("..")
                .join("outside")
                .join(".zshrc"),
            home.join("missing").join(".").join(".zshrc"),
            PathBuf::from("relative").join(".zshrc"),
        ] {
            let profile = Profile {
                file,
                syntax: Syntax::Posix,
            };
            assert!(
                open_with(&profile, &home, Open::Append, &|_| {}).is_err(),
                "{:?}",
                profile.file
            );
        }
        assert!(!home.join("missing").exists(), "no folder is made");
        assert!(
            !dir.path().join("outside").exists(),
            "nothing outside the home"
        );
    }

    #[test]
    fn a_first_run_that_loses_the_race_to_make_the_file_opens_the_file_that_is_there() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("a home");
        let profile = Profile {
            file: home.join(".zshrc"),
            syntax: Syntax::Posix,
        };
        // The other run makes the file between the look and the create of this one.
        let other_run = |target: &Path| {
            std::fs::write(target, "export A=1\n").expect("the other run's file");
        };
        let file = open_with(&profile, &home, Open::Append, &other_run)
            .expect("the file is opened")
            .expect("a file");
        let bytes = read_bounded(&profile, &file).expect("its bytes");
        assert_eq!(bytes, b"export A=1\n", "the other run's file is not cut");
    }

    /// A file in memory that takes `room` more bytes and then fails. Where `other` is set, a second
    /// writer appends it just before the failure.
    struct Memory {
        content: Vec<u8>,
        room: usize,
        other: Option<&'static [u8]>,
    }

    impl Appended for Memory {
        fn append(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                if let Some(other) = self.other {
                    self.content.extend_from_slice(other);
                }
                return Err(std::io::Error::other("no room"));
            }
            let count = bytes.len().min(self.room);
            self.content.extend_from_slice(&bytes[..count]);
            self.room -= count;
            Ok(count)
        }

        fn length(&self) -> std::io::Result<u64> {
            Ok(self.content.len() as u64)
        }

        fn cut_to(&mut self, length: u64) -> std::io::Result<()> {
            self.content
                .truncate(usize::try_from(length).expect("a length"));
            Ok(())
        }
    }

    fn profile() -> Profile {
        Profile {
            file: PathBuf::from("/home/someone/.zshrc"),
            syntax: Syntax::Posix,
        }
    }

    #[test]
    fn a_failed_append_is_cut_back_to_what_the_file_was() {
        let before = b"export A=1\n".to_vec();
        let mut file = Memory {
            content: before.clone(),
            room: 7,
            other: None,
        };
        let failure = append_whole(&mut file, &profile(), before.len() as u64, b"0123456789abc")
            .expect_err("the write fails");
        assert_eq!(file.content, before);
        assert!(
            failure.to_string().contains("the file is as it was"),
            "{failure}"
        );
    }

    #[test]
    fn a_failed_append_leaves_what_a_second_writer_appended() {
        let before = b"export A=1\n".to_vec();
        let mut file = Memory {
            content: before.clone(),
            room: 7,
            other: Some(b"export B=2\n"),
        };
        let failure = append_whole(&mut file, &profile(), before.len() as u64, b"0123456789abc")
            .expect_err("the write fails");
        let kept = String::from_utf8(file.content.clone()).expect("text");
        assert_eq!(kept, "export A=1\n0123456export B=2\n");
        let words = failure.to_string();
        assert!(words.contains("partial block"), "{words}");
        // The words say the path with the platform's own separator, as every path is said.
        let file = kr_client::shown::spelled(&profile().file);
        assert!(words.contains(&file), "{words}");
        assert!(!words.contains("as it was"), "{words}");
    }

    #[test]
    fn a_whole_append_is_the_file_and_the_block() {
        let mut file = Memory {
            content: b"x\n".to_vec(),
            room: 100,
            other: None,
        };
        append_whole(&mut file, &profile(), 2, b"block\n").expect("written");
        assert_eq!(file.content, b"x\nblock\n");
    }

    /// The line is for a Unix shell's start file: a directory whose name has a backslash or a colon
    /// gets none, and no absolute Windows path is free of both, so the case is for Unix.
    #[cfg(unix)]
    #[test]
    fn the_words_of_a_line_are_the_line() {
        use super::{directory_of, line, line_words};

        let directory = Path::new("/opt/kr/bin");
        for syntax in [Syntax::Posix, Syntax::Fish] {
            let text = line(syntax, directory).expect("a line");
            assert_eq!(line_words(syntax, directory).to_string(), text);
            assert_eq!(directory_of(syntax, &text), Some("/opt/kr/bin"));
        }
        // A line that names two directories, or a changed one, names none.
        let mixed = line(Syntax::Posix, directory)
            .expect("a line")
            .replace("export PATH=\"/opt/kr/bin", "export PATH=\"/opt/other");
        assert_eq!(directory_of(Syntax::Posix, &mixed), None);
        assert_eq!(
            directory_of(Syntax::Posix, "export PATH=\"/opt/kr/bin:$PATH\""),
            None
        );
    }
}
