//! The search path block of `kr setup`: which profile it goes in, what it says, and how it is
//! written and taken out again.
//!
//! Setup writes ONE marked block and writes it once. It only ever appends: no other line of the
//! file changes, the file keeps its mode and owner, and nothing is removed. The marks are what a
//! removal finds the block by.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;

/// The line that opens the block.
pub const BEGIN: &str = "# >>> kalareach: kr on the search path >>>";
/// The line that closes the block.
pub const END: &str = "# <<< kalareach: kr on the search path <<<";

/// The language the profile is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    /// `sh`, `bash` and `zsh`.
    Posix,
    /// `fish`.
    Fish,
}

/// The file that holds the block, and the language it is read in.
#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    /// The profile file.
    pub file: PathBuf,
    /// How its lines are written.
    pub syntax: Syntax,
}

kr_client::debug_as_name!(Profile);

/// What a block write came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// The block was appended.
    Written,
    /// The file already holds the block, and was not touched.
    Already,
}

/// The profile of the person's shell, named by the file name of `$SHELL`: `.zshrc` for zsh,
/// `.bash_profile` for bash on macOS and `.bashrc` for bash elsewhere, fish's `config.fish`, and
/// `.profile` for every other shell or none.
#[must_use]
pub fn profile(home: &Path, shell: Option<&str>, macos: bool) -> Profile {
    let posix = |name: &str| Profile {
        file: home.join(name),
        syntax: Syntax::Posix,
    };
    match shell {
        Some("zsh") => posix(".zshrc"),
        Some("bash") if macos => posix(".bash_profile"),
        Some("bash") => posix(".bashrc"),
        Some("fish") => Profile {
            file: home.join(".config").join("fish").join("config.fish"),
            syntax: Syntax::Fish,
        },
        _ => posix(".profile"),
    }
}

/// The block that puts `directory` on the search path, or nothing where the directory's name has
/// a character that a quoted profile line cannot hold safely.
#[must_use]
pub fn block(syntax: Syntax, directory: &Path) -> Option<String> {
    let text = directory.to_str()?;
    let unsafe_character =
        |character: char| matches!(character, '"' | '$' | '`' | '\\' | '!' | '\n' | '\r' | '\0');
    if text.is_empty() || !directory.is_absolute() || text.chars().any(unsafe_character) {
        return None;
    }
    let line = match syntax {
        Syntax::Posix => format!("export PATH=\"{text}:$PATH\""),
        Syntax::Fish => format!("fish_add_path \"{text}\""),
    };
    Some(format!("{BEGIN}\n{line}\n{END}\n"))
}

/// Whether `text` holds a whole block: its opening line and, after it, its closing line.
#[must_use]
pub fn holds(text: &str) -> bool {
    let mut lines = text.lines();
    lines.any(|line| line == BEGIN) && lines.any(|line| line == END)
}

/// What is appended to `text` to give it `block`: a blank line to set it apart, unless the file is
/// empty, and the block.
#[must_use]
pub fn addition(text: &str, block: &str) -> String {
    let mut added = String::new();
    if !text.is_empty() {
        if !text.ends_with('\n') {
            added.push('\n');
        }
        added.push('\n');
    }
    added.push_str(block);
    added
}

/// `text` with the first whole block taken out, and the blank line that set it apart. Text that
/// holds no whole block comes back as it was.
#[must_use]
pub fn without_block(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let line_is = |line: &str, mark: &str| line.trim_end_matches(['\n', '\r']) == mark;
    let Some(begin) = lines.iter().position(|line| line_is(line, BEGIN)) else {
        return text.to_owned();
    };
    let Some(end) = lines
        .iter()
        .skip(begin)
        .position(|line| line_is(line, END))
        .map(|offset| begin + offset)
    else {
        return text.to_owned();
    };
    let first = if begin > 0 && lines[begin - 1].trim().is_empty() {
        begin - 1
    } else {
        begin
    };
    lines[..first].concat() + &lines[end + 1..].concat()
}

/// Whether the profile file already holds the block. A file that is not there holds none.
#[must_use]
pub fn is_in(profile: &Profile) -> bool {
    std::fs::read(&profile.file)
        .map(|bytes| holds(&String::from_utf8_lossy(&bytes)))
        .unwrap_or(false)
}

/// Appends the block that puts `directory` on the search path to the profile, once.
///
/// The profile has to be a regular file inside `home`, and so does every directory above it that
/// the write makes: a link that leaves the home folder is refused, and nothing is created past
/// one.
///
/// # Errors
///
/// Says why the block was not written, and nothing has changed then.
pub fn add(profile: &Profile, home: &Path, directory: &Path) -> Result<Added, Shown> {
    let Some(block) = block(profile.syntax, directory) else {
        return Err(Shown::said(
            "the directory of kr has a character that a profile line cannot hold safely",
        ));
    };
    let failed = |error: &std::io::Error| {
        shown!(
            "{} could not be changed: {}",
            Shown::root(&profile.file),
            Shown::io(error)
        )
    };
    let leaves_home = || {
        shown!(
            "{} leads out of your home folder, so setup does not write it",
            Shown::root(&profile.file)
        )
    };
    let home_here = std::fs::canonicalize(home).map_err(|error| failed(&error))?;
    let Some(name) = profile.file.file_name() else {
        return Err(leaves_home());
    };
    let Some(parent) = profile.file.parent() else {
        return Err(leaves_home());
    };
    // The deepest directory that exists decides where the write lands: nothing is created below
    // one that leads out of the home folder.
    let mut ancestor = parent;
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(above) => ancestor = above,
            None => return Err(leaves_home()),
        }
    }
    let ancestor_here = std::fs::canonicalize(ancestor).map_err(|error| failed(&error))?;
    if !ancestor_here.starts_with(&home_here) {
        return Err(leaves_home());
    }
    std::fs::create_dir_all(parent).map_err(|error| failed(&error))?;
    let parent_here = std::fs::canonicalize(parent).map_err(|error| failed(&error))?;
    if !parent_here.starts_with(&home_here) {
        return Err(leaves_home());
    }
    let target = parent_here.join(name);
    let existing = match std::fs::canonicalize(&target) {
        Ok(resolved) if !resolved.starts_with(&home_here) => return Err(leaves_home()),
        Ok(resolved) => {
            let metadata = std::fs::metadata(&resolved).map_err(|error| failed(&error))?;
            if !metadata.is_file() {
                return Err(shown!(
                    "{} is not a regular file, so setup does not write it",
                    Shown::root(&profile.file)
                ));
            }
            let bytes = std::fs::read(&resolved).map_err(|error| failed(&error))?;
            Some((resolved, String::from_utf8_lossy(&bytes).into_owned()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(failed(&error)),
    };
    let (path, text) = match existing {
        Some((_, text)) if holds(&text) => return Ok(Added::Already),
        Some((path, text)) => (path, text),
        None => (target, String::new()),
    };
    // Appending changes no byte that is there, and keeps the file's mode and owner.
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| failed(&error))?;
    file.write_all(addition(&text, &block).as_bytes())
        .and_then(|()| file.flush())
        .map_err(|error| failed(&error))?;
    Ok(Added::Written)
}
