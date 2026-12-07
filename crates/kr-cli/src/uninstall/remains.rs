//! What a run of `kr host uninstall` leaves where it stands, and the commands that remove it.
//!
//! The command deletes no folder. It takes this host's entries out of the system, and then says
//! where the programs stand and prints one line that a person can copy to remove them. A line is
//! printed only for a path that is this host's own by its records and that a shell reads as one
//! word (see [`removal_line`]); for any other the path is said as data, and a person removes it by
//! hand.

use std::path::{Component, Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{Program, Store};

use crate::output::Document;

/// What a removal line removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A directory.
    Folder,
    /// A regular file.
    File,
}

/// The one line that removes `path`, where it is safe to print one. Every command that the
/// uninstall prints comes from here.
///
/// A line is printed only where every character of the path is a letter or a digit, one of
/// `/ . _ - + @ , : =` or a plain space, so that no shell reads the single-quoted path as anything
/// but one name; the path is absolute, has no `.` or `..` component and no trailing separator; it is
/// not `/`, not `home` and not a parent of `home`; and, read without following a link at its last
/// name, it is a directory for [`Target::Folder`] and a regular file for [`Target::File`]. A link
/// gets no line.
#[must_use]
pub fn removal_line(path: &Path, home: &Path, target: Target) -> Option<Shown> {
    let text = path.to_str()?;
    let plain = path.is_absolute()
        && !text.ends_with('/')
        && text
            .chars()
            .all(|character| character.is_alphanumeric() || "/._-+@,:= ".contains(character))
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
        && path.parent().is_some()
        && !home.starts_with(path);
    let kind = std::fs::symlink_metadata(path).ok()?.file_type();
    let right = match target {
        Target::Folder => kind.is_dir(),
        Target::File => kind.is_file(),
    };
    (plain && right).then(|| shown!("rm -rf -- '{}'", Shown::root(path)))
}

/// What a person is told about a path that has no line: the path, and why it is theirs to remove.
pub(super) fn by_hand(path: &Path) -> Shown {
    if std::fs::symlink_metadata(path).is_ok_and(|about| about.file_type().is_symlink()) {
        shown!(
            "{} is a link, so no command is printed: remove the link by hand.",
            Shown::root(path)
        )
    } else {
        shown!(
            "{} holds a character that a shell could read as more than one name, or stands where \
             no command is safe, so no command is printed: remove it by hand.",
            Shown::root(path)
        )
    }
}

/// Where the programs stand after the run, as lines to a person and as data.
pub(super) struct Programs {
    /// The release store, where this host has one.
    store: Option<PathBuf>,
    /// The line that removes it, where one is safe to print.
    line: Option<Shown>,
    /// The `kr` that ran, where it stands outside the store.
    outside: Option<PathBuf>,
}

impl Programs {
    /// Where the programs of this host stand. `home` is the person's home folder.
    pub(super) fn of(store: Option<&Store>, home: &Path) -> Self {
        let store = store.filter(|store| store.is_store());
        let line = store.and_then(|store| removal_line(store.root(), home, Target::Folder));
        let outside = match kr_ipc::install::this_process() {
            Ok(running) if running.store().is_none() => Some(running.own(Program::Kr)),
            _ => None,
        };
        Self {
            store: store.map(|store| store.root().to_path_buf()),
            line,
            outside,
        }
    }

    /// What a person is told.
    pub(super) fn lines(&self) -> Vec<Shown> {
        let mut lines = Vec::new();
        match (&self.store, &self.line) {
            (Some(root), Some(line)) => {
                lines.push(shown!(
                    "The programs are still there, in {}. Nothing removed them. To remove them, \
                     run:",
                    Shown::root(root)
                ));
                lines.push(shown!("  {}", line.clone()));
            }
            (Some(root), None) => {
                lines.push(Shown::said("The programs are still there. Nothing removed them."));
                lines.push(by_hand(root));
            }
            (None, _) => lines.push(Shown::said(
                "No release store of this host was found, so there are no programs of it to remove.",
            )),
        }
        if let Some(program) = &self.outside {
            lines.push(shown!(
                "The kr that you ran stands outside the store, at {}. Nothing removed it. If a \
                 package manager put it there, remove it with that package manager.",
                Shown::root(program)
            ));
        }
        lines
    }

    /// What `--json` says.
    pub(super) fn document(&self) -> Document {
        Document::new()
            .with("store", self.store.as_deref().map(Shown::root))
            .with("still_there", self.store.is_some())
            .with("command", self.line.clone())
            .with(
                "kr_outside_the_store",
                self.outside.as_deref().map(Shown::root),
            )
    }
}
