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
use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_ipc::verify::CONTROLLER_SECRET_SERVICE;
use kr_protocol::ids::EnvironmentId;
use kr_shell_integration::host::startup::EntryRecord;
use kr_shell_integration::host::terminal_profile::record::ProfileRecord;

use super::sessions::Others;
use crate::output::{self, Document};
use crate::setup::plan::Record;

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

/// One item of the data that stays: a folder or a file, and the line that removes it.
struct Item {
    /// The environment it belongs to, where it is not this host's own.
    owner: Option<EnvironmentId>,
    /// Where it is.
    path: PathBuf,
    /// What it is.
    what: &'static str,
    /// The line that removes it, where one is safe to print.
    line: Option<Shown>,
}

impl Item {
    /// What a person is told: the item, and its line or the words for removing it by hand.
    fn lines(&self) -> Vec<Shown> {
        let whose = match self.owner {
            None => Shown::said("of this host"),
            Some(id) => shown!(
                "of environment {} (another environment of this store, left alone)",
                id
            ),
        };
        vec![
            shown!("  {} {}: {}", self.what, whose, Shown::root(&self.path)),
            match &self.line {
                Some(line) => shown!("    {}", line.clone()),
                None => shown!("    {}", by_hand(&self.path)),
            },
        ]
    }

    /// What `--json` says.
    fn document(&self) -> Document {
        Document::new()
            .with("path", Shown::root(&self.path))
            .with("what", self.what)
            .with("environment", self.owner.map(|id| shown!("{}", id)))
            .with("command", self.line.clone())
    }
}

/// The data of this host that stays, and that of the other environments of the store, each item
/// with the line that removes it.
pub(super) struct Data {
    items: Vec<Item>,
    /// Environments the store records that could not be looked at.
    unreached: Vec<Shown>,
}

/// Whether `folder` stands under `root` once every link on the way is followed, and is not `root`.
fn under(folder: &Path, root: &Path) -> bool {
    folder.starts_with(root)
        && matches!(
            (std::fs::canonicalize(folder), std::fs::canonicalize(root)),
            (Ok(real), Ok(base)) if real != base && real.starts_with(&base)
        )
}

/// Adds `item` unless an item of that path is there.
fn push(items: &mut Vec<Item>, item: Item) {
    if !items.iter().any(|known| known.path == item.path) {
        items.push(item);
    }
}

/// The state and runtime folders of one environment, and on Linux its configuration folder, where
/// they stand.
fn environment_items(
    items: &mut Vec<Item>,
    owner: Option<EnvironmentId>,
    environment: &EnvironmentPaths,
    home: &Path,
) {
    for (what, folder, root) in [
        (
            "the state folder",
            environment.state_dir(),
            environment.state_root(),
        ),
        (
            "the runtime folder",
            environment.runtime_dir(),
            environment.runtime_root(),
        ),
    ] {
        if std::fs::symlink_metadata(folder).is_ok() {
            let line = under(folder, root)
                .then(|| removal_line(folder, home, Target::Folder))
                .flatten();
            push(
                items,
                Item {
                    owner,
                    path: folder.to_path_buf(),
                    what,
                    line,
                },
            );
        }
    }
    let document = kr_protocol::hostinfo::configuration::document_path(
        environment.state_dir(),
        environment.state_root(),
        environment.environment_id(),
    );
    if let Some(folder) = document.parent()
        && !folder.starts_with(environment.state_dir())
        && std::fs::symlink_metadata(folder).is_ok()
    {
        let line = removal_line(folder, home, Target::Folder);
        push(
            items,
            Item {
                owner,
                path: folder.to_path_buf(),
                what: "the configuration folder",
                line,
            },
        );
    }
}

/// The files and folders that stand in a state root beside the environments' own folders.
fn root_items(items: &mut Vec<Item>, owner: Option<EnvironmentId>, host: &HostPaths, home: &Path) {
    let state = host.state_root();
    let named: [(&'static str, PathBuf); 7] = [
        ("the environment's identity", host.environment_id_file()),
        ("setup's record", state.join(Record::FILE)),
        (
            "the kept answers",
            state.join(crate::question::KEPT_ANSWERS),
        ),
        ("the claims' folder", host.conversation_claims_dir()),
        (
            "the lingering marker",
            state.join(crate::linger::MARKER_FILE),
        ),
        (
            "the shell entries' record",
            EntryRecord::in_state_directory(state).path().to_path_buf(),
        ),
        (
            "the terminal profiles' record",
            ProfileRecord::in_state_directory(state)
                .path()
                .to_path_buf(),
        ),
    ];
    for (what, path) in named {
        let Ok(about) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let target = if about.is_dir() {
            Target::Folder
        } else {
            Target::File
        };
        let line = removal_line(&path, home, target);
        push(
            items,
            Item {
                owner,
                path,
                what,
                line,
            },
        );
    }
}

impl Data {
    /// What stands after the run: this host's own data first, then that of every other
    /// environment the store records, each as theirs.
    pub(super) fn of(paths: &HostPaths, others: &Others, home: &Path) -> Self {
        let mut items = Vec::new();
        if let Ok(Some(id)) = paths.recorded_environment_id() {
            environment_items(&mut items, None, &paths.environment(id), home);
        }
        root_items(&mut items, None, paths, home);
        for other in &others.known {
            environment_items(&mut items, Some(other.id), &other.paths, home);
            root_items(&mut items, Some(other.id), &other.host, home);
        }
        Self {
            items,
            unreached: others.unreached.clone(),
        }
    }

    /// What a person is told.
    fn lines(&self) -> Vec<Shown> {
        let mut lines = vec![Shown::said(
            "Your data stays; nothing was deleted. Each line below removes one item of it. Run a \
             line only when you no longer want that item:",
        )];
        for item in &self.items {
            lines.extend(item.lines());
        }
        for lost in &self.unreached {
            lines.push(shown!(
                "  another environment of this store: {}",
                lost.clone()
            ));
        }
        lines
    }

    /// What `--json` says.
    fn document(&self) -> Document {
        Document::new()
            .with(
                "items",
                self.items.iter().map(Item::document).collect::<Vec<_>>(),
            )
            .with("unreached", self.unreached.clone())
    }
}

/// What a person is told about the system's key store: this host's keys stand there under one
/// service name, the commands that remove them, and what those commands also remove.
fn key_store() -> Vec<Shown> {
    let service = Shown::said(CONTROLLER_SECRET_SERVICE);
    vec![
        shown!(
            "The keys of this host stand in the system's key store, as items under the service \
             name {}. Nothing here removed them. To remove them:",
            service.clone()
        ),
        shown!(
            "  on macOS, run this, and run it again until none is left: security \
             delete-generic-password -s {}",
            service.clone()
        ),
        shown!("  on Linux, run: secret-tool clear service {}", service),
        Shown::said(
            "Caution: those commands also remove the items of every other installation of this \
             account, not only this host's.",
        ),
    ]
}

/// What a person is told about the agents' hook entries, which this version does not remove. When
/// the hooks' own remover joins this command, this function and its two callers go.
fn hooks() -> Vec<Shown> {
    vec![Shown::said(
        "This version does not remove the agents' hook entries. The KalaReach entries in your \
         agents' own settings files stay, and they call a program inside the store. Remove those \
         entries before you remove the programs.",
    )]
}

/// What the plan says of what the run leaves: it deletes no folder, what it lists after the
/// steps, the other environments of the store, and the hook entries.
pub(super) fn plan(others: &Others) -> Vec<Shown> {
    let mut lines = vec![Shown::said(
        "This command deletes no folder. After the steps it lists what stays, the programs and \
         your data, and prints the command that removes each.",
    )];
    for other in &others.known {
        lines.push(shown!(
            "Environment {} also uses this store. Its daemon, sessions and entries are left \
             alone, and its data is listed as its own.",
            other.id
        ));
    }
    for lost in &others.unreached {
        lines.push(shown!(
            "Another environment of this store: {}",
            lost.clone()
        ));
    }
    lines.extend(hooks());
    lines
}

/// Says what stays after the run: the programs and the data with the commands that remove them,
/// the key store, and the hook entries; under `--json`, one document.
pub(super) fn report(json: bool, programs: &Programs, data: &Data) {
    if json {
        output::document(
            &Document::new()
                .with("step", "remains")
                .with("programs", programs.document())
                .with("data", data.document())
                .with("key_store", key_store())
                .with("hooks", hooks()),
        );
        return;
    }
    output::say(&Shown::said("Nothing was deleted. What stays:"));
    for line in programs
        .lines()
        .into_iter()
        .chain(data.lines())
        .chain(key_store())
        .chain(hooks())
    {
        output::say(&line);
    }
}
