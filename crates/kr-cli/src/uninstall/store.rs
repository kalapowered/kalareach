//! The release store's removal.
//!
//! The `kr` of a store holds its own release, so it cannot take that release away. It copies its
//! own program into a new folder of its own outside the store, checks the copy against itself, and
//! replaces itself with the copy. The copy holds nothing of the store: it takes the store's locks
//! anew, removes each release only through the store's own `retire`, which leaves a release that
//! another process holds, and names what stays. Then it removes its own file and folder.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{ExclusiveInstall, ExclusiveWriters, Store, StoreLock};
use sha2::{Digest as _, Sha256};

use super::removal::Account;
use crate::error::{CliError, Result};

/// How long each of the store's locks is waited for. A daemon holds the install lock while it
/// starts; an update holds the update lock for its whole run.
const LOCK_BOUND: Duration = Duration::from_secs(30);

/// How long a release that a process holds is waited for before it is left and named.
const HOLD_BOUND: Duration = Duration::from_secs(10);

/// How long the waits sleep between two tries.
const POLL: Duration = Duration::from_millis(250);

/// The start of the name of the folder the copy of this program lives in.
const FOLDER_PREFIX: &str = "kr-uninstall-";

/// The name of the copy.
const COPY_NAME: &str = "kr";

/// The files the store keeps in its own folder besides its releases and its record.
const KEPT: [&str; 4] = ["installer", "update.lock", "install.lock", "writers.lock"];

/// What went wrong before a byte of the store changed.
fn failed(what: &'static str, error: &std::io::Error) -> CliError {
    CliError::Other(shown!("{}: {}", Shown::said(what), Shown::io(error)))
}

/// The digest of the file at `path`, read whole in chunks.
fn digest_of(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0_u8; 1 << 20];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&chunk[..read]);
    }
}

/// A copy of this program in a folder of its own.
struct Copy {
    folder: PathBuf,
    program: PathBuf,
}

impl Copy {
    /// Makes the folder in `temporary`, owner only, in one call that fails where the name exists,
    /// puts a copy of the program at `image` in it, and checks the copy against the program.
    fn make(image: &Path, store: &Store, temporary: &Path) -> Result<Self> {
        if !temporary.is_absolute() {
            return Err(CliError::Other(Shown::said(
                "the temporary folder is not an absolute path, so the copy of this program has \
                 nowhere to go",
            )));
        }
        let folder = temporary.join(format!("{FOLDER_PREFIX}{}", kr_ipc::new_uuid()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(|error| {
                failed(
                    "the folder for the copy of this program was not made",
                    &error,
                )
            })?;
        let copy = Self {
            program: folder.join(COPY_NAME),
            folder,
        };
        if let Err(error) = copy.fill(image, store) {
            copy.take_away();
            return Err(error);
        }
        Ok(copy)
    }

    fn fill(&self, image: &Path, store: &Store) -> Result<()> {
        let outside = |path: &Path| {
            std::fs::canonicalize(path).map(|here| {
                !here.starts_with(std::fs::canonicalize(store.root()).unwrap_or_default())
            })
        };
        if !outside(&self.folder)
            .map_err(|error| failed("the copy's folder was not read", &error))?
        {
            return Err(CliError::Other(Shown::said(
                "the temporary folder is inside the store, so the store cannot be removed from it",
            )));
        }
        let mut from = std::fs::File::open(image)
            .map_err(|error| failed("this program could not be read", &error))?;
        let mut to = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&self.program)
            .map_err(|error| failed("the copy of this program was not made", &error))?;
        std::io::copy(&mut from, &mut to)
            .and_then(|_| to.flush())
            .and_then(|()| to.sync_all())
            .map_err(|error| failed("the copy of this program was not written", &error))?;
        let own =
            digest_of(image).map_err(|error| failed("this program could not be read", &error))?;
        let copied = digest_of(&self.program)
            .map_err(|error| failed("the copy of this program could not be read", &error))?;
        if own != copied {
            return Err(CliError::Other(Shown::said(
                "the copy of this program differs from this program, so nothing was handed over",
            )));
        }
        Ok(())
    }

    /// Removes the copy and its folder, which this value made by names it made.
    fn take_away(&self) {
        let _ = std::fs::remove_file(&self.program);
        let _ = std::fs::remove_dir(&self.folder);
    }
}

/// Replaces this process with a copy of this program that removes the store. Returns only when
/// that was not done, with why; the store has not changed then, and a second run finishes it.
pub(super) fn replace_with_a_copy(store: &Store, left_things: bool, purged: bool) -> CliError {
    let image = match kr_ipc::install::image_path() {
        Ok(image) => image,
        Err(error) => return failed("this program's own path could not be read", &error),
    };
    let mut told = Vec::new();
    if left_things {
        told.push("--finish-left");
    }
    if purged {
        told.push("--purge");
    }
    // The one call that replaces this process, which returns only where the copy could not be
    // started.
    hand_over(
        store,
        &told,
        &image,
        &std::env::temp_dir(),
        &mut |command| command.exec(),
    )
}

/// Makes the copy of the program at `image` in a new folder inside `temporary`, and hands the
/// removal of `store` over to it by `replace`, which is given the command that starts the copy,
/// with the arguments in `told` added, and returns the error of a start that failed. Returns only
/// when that was not done, with why: the copy and its folder are gone then, the store has not
/// changed, and a second run finishes it.
pub fn hand_over(
    store: &Store,
    told: &[&str],
    image: &Path,
    temporary: &Path,
    replace: &mut dyn FnMut(&mut std::process::Command) -> std::io::Error,
) -> CliError {
    let copy = match Copy::make(image, store, temporary) {
        Ok(copy) => copy,
        Err(error) => return error,
    };
    let mut command = std::process::Command::new(&copy.program);
    command
        .args(["host", "uninstall", "--yes", "--finish-store"])
        .arg(store.root())
        .args(told);
    let error = replace(&mut command);
    copy.take_away();
    let cure = if error.kind() == std::io::ErrorKind::PermissionDenied {
        "A folder that forbids running programs does this. Make a folder in your home folder, \
         set TMPDIR to it (TMPDIR=$HOME/tmp, after mkdir $HOME/tmp), and run kr host uninstall \
         --yes again: the second run finishes the store."
    } else {
        "Run kr host uninstall --yes again: the second run finishes the store."
    };
    CliError::Other(shown!(
        "everything but the release store is removed, and the copy of this program could not be \
         started from the temporary folder {}: {}. {}",
        Shown::root(&copy.folder),
        Shown::io(&error),
        Shown::said(cure)
    ))
}

/// What the copy checks before it removes anything: the store's record is there, the store's own
/// folder is a folder and no link, and this program is not inside the store.
fn checked(store: &Store, image: &Path) -> Result<()> {
    let root = store.root();
    if !root.is_absolute() {
        return Err(CliError::Usage(shown!(
            "{} is not an absolute path, so it is not removed",
            Shown::root(root)
        )));
    }
    if !std::fs::symlink_metadata(root).is_ok_and(|about| about.file_type().is_dir()) {
        return Err(CliError::Usage(shown!(
            "{} is not a folder of its own (a link leads elsewhere), so it is not removed",
            Shown::root(root)
        )));
    }
    if !store.is_store() {
        return Err(CliError::Usage(shown!(
            "{} holds no store record, so it is not removed",
            Shown::root(root)
        )));
    }
    let here =
        std::fs::canonicalize(root).map_err(|error| failed("the store was not read", &error))?;
    let image_here = std::fs::canonicalize(image)
        .map_err(|error| failed("this program's own path was not read", &error))?;
    if image_here.starts_with(&here) {
        return Err(CliError::Usage(shown!(
            "this program runs from inside {}, so it cannot remove it",
            Shown::root(root)
        )));
    }
    Ok(())
}

/// The work of the copy: the checks, the store, and then the copy itself.
pub(super) fn finish(root: &Path, account: &mut Account) -> Result<()> {
    let image = kr_ipc::install::image_path()
        .map_err(|error| failed("this program's own path could not be read", &error))?;
    let store = Store::at(root);
    checked(&store, &image)?;
    remove_store(&store, account)?;
    remove_own_copy(&image, account);
    Ok(())
}

/// Removes this program's own file and its folder, where they are the copy that
/// [`replace_with_a_copy`] made: a file named `kr`, alone in a folder whose name starts as the copy's does, in the
/// temporary folder. A program anywhere else stays.
fn remove_own_copy(image: &Path, account: &mut Account) {
    let Some(folder) = image.parent() else {
        return;
    };
    let ours = image.file_name().is_some_and(|name| name == COPY_NAME)
        && folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(FOLDER_PREFIX))
        && folder
            .parent()
            .zip(Some(std::env::temp_dir()))
            .is_some_and(|(above, temporary)| {
                std::fs::canonicalize(above).ok() == std::fs::canonicalize(temporary).ok()
            });
    if !ours {
        return;
    }
    match std::fs::remove_file(image).and_then(|()| std::fs::remove_dir(folder)) {
        Ok(()) => account.removed(shown!(
            "the copy of this program in {}",
            Shown::root(folder)
        )),
        Err(error) => account.stays(shown!(
            "the copy of this program in {}: {}",
            Shown::root(folder),
            Shown::io(&error)
        )),
    }
}

/// The three locks that keep the store still while it is taken away.
struct Locks {
    update: StoreLock,
    _install: ExclusiveInstall,
    _writers: ExclusiveWriters,
}

/// Tries `take` until it gives the lock or [`LOCK_BOUND`] has passed.
fn wait_for<T>(
    mut take: impl FnMut() -> std::result::Result<Option<T>, kr_ipc::install::InstallError>,
    what: &'static str,
) -> Result<T> {
    let limit = Instant::now() + LOCK_BOUND;
    loop {
        match take() {
            Ok(Some(lock)) => return Ok(lock),
            Ok(None) if Instant::now() < limit => std::thread::sleep(POLL),
            Ok(None) => {
                return Err(CliError::HostUnavailable(shown!(
                    "{} for {} seconds, so the store was not removed. Try again when it ends.",
                    Shown::said(what),
                    LOCK_BOUND.as_secs()
                )));
            }
            Err(error) => return Err(CliError::Other(crate::update::said(&error))),
        }
    }
}

impl Locks {
    fn take(store: &Store) -> Result<Self> {
        Ok(Self {
            update: wait_for(|| store.try_lock_update(), "an update holds the store")?,
            _install: wait_for(
                || store.try_lock_install(),
                "a control daemon is starting from the store",
            )?,
            _writers: wait_for(
                || store.try_lock_writers(),
                "a command is writing to the store",
            )?,
        })
    }
}

/// Removes the store: each release through the store's own `retire`, which leaves a release that
/// a process holds, and then, where no release stays, each entry the store keeps by its name.
/// What stays is named.
pub(super) fn remove_store(store: &Store, account: &mut Account) -> Result<()> {
    let locks = Locks::take(store)?;
    let current = store
        .current()
        .map_err(|error| CliError::Other(crate::update::said(&error)))?;
    let mut releases = store
        .releases()
        .map_err(|error| CliError::Other(crate::update::said(&error)))?;
    // The current release goes last, so a release that stays is never left without its link.
    releases.sort_by_key(|release| current.as_ref() == Some(release));
    let mut stays = false;
    for release in &releases {
        let limit = Instant::now() + HOLD_BOUND;
        loop {
            match store.retire(release, &locks.update) {
                Ok(true) => {
                    account.removed(shown!("release {}", crate::shown::release(release)));
                    break;
                }
                Ok(false) if Instant::now() < limit => std::thread::sleep(POLL),
                Ok(false) => {
                    stays = true;
                    account.refused(shown!(
                        "release {}: a running program holds it. Run this again once it ends.",
                        crate::shown::release(release)
                    ));
                    break;
                }
                Err(error) => {
                    stays = true;
                    account.refused(shown!(
                        "release {}: {}",
                        crate::shown::release(release),
                        crate::update::said(&error)
                    ));
                    break;
                }
            }
        }
    }
    if stays {
        account.stays(shown!(
            "the rest of the store at {}, which the releases that stay need",
            Shown::root(store.root())
        ));
        return Ok(());
    }
    remove_entries(store, account);
    Ok(())
}

/// Removes one entry of the store by its own name. A link is taken away as a name and never
/// followed.
fn take_name(path: &Path, account: &mut Account) {
    let about = match std::fs::symlink_metadata(path) {
        Ok(about) => about,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            account.refused(shown!("{}: {}", Shown::root(path), Shown::io(&error)));
            return;
        }
    };
    let taken = if about.file_type().is_dir() {
        kr_ipc::install::remove_sealed_tree(path)
    } else {
        std::fs::remove_file(path)
    };
    match taken {
        Ok(()) => account.removed(shown!("{}", Shown::root(path))),
        Err(error) => account.refused(shown!("{}: {}", Shown::root(path), Shown::io(&error))),
    }
}

/// Removes what the store keeps beside its releases, the record last, and then the folder if it
/// is empty. Anything else in the folder stays, by name.
fn remove_entries(store: &Store, account: &mut Account) {
    take_name(&store.current_link(), account);
    take_name(&store.staging(), account);
    take_name(&store.trash(), account);
    take_name(&store.roots(), account);
    let versions = store.versions();
    match std::fs::symlink_metadata(&versions) {
        Ok(about) if about.file_type().is_dir() => match std::fs::remove_dir(&versions) {
            Ok(()) => account.removed(shown!("{}", Shown::root(&versions))),
            Err(error) => {
                account.stays(shown!("{}: {}", Shown::root(&versions), Shown::io(&error)))
            }
        },
        Ok(_) => account.refused(shown!(
            "{} is not a folder, so it is left as it is",
            Shown::root(&versions)
        )),
        Err(_) => {}
    }
    for name in KEPT {
        take_name(&store.root().join(name), account);
    }
    take_name(&store.record(), account);
    match std::fs::read_dir(store.root()) {
        Ok(entries) => {
            let others: Vec<PathBuf> = entries
                .filter_map(std::result::Result::ok)
                .take(20)
                .map(|entry| entry.path())
                .collect();
            if others.is_empty() {
                match std::fs::remove_dir(store.root()) {
                    Ok(()) => account.removed(shown!("{}", Shown::root(store.root()))),
                    Err(error) => account.stays(shown!(
                        "{}: {}",
                        Shown::root(store.root()),
                        Shown::io(&error)
                    )),
                }
            } else {
                for other in &others {
                    account.stays(shown!(
                        "{} is no entry of the store's, so it is left as it is",
                        Shown::root(other)
                    ));
                }
            }
        }
        Err(error) => account.stays(shown!(
            "{}: {}",
            Shown::root(store.root()),
            Shown::io(&error)
        )),
    }
}
