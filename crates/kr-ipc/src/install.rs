//! Where this host's installed releases are, which release a process runs, and the hold that keeps
//! a release on disk for as long as a process runs it.
//!
//! # The store
//!
//! A host installed with `kr host install` keeps every release it runs under one per-user
//! directory, the store, and never changes a release in place:
//!
//! | Path | What it is |
//! | --- | --- |
//! | `versions/<release>/` | One release: `bin/`, `shells/`, `share/` and `release.json`, read-only once it is there |
//! | `current` | A relative symbolic link to the release new processes start from; on Windows a directory junction to its directory |
//! | `staging/` | A release being unpacked and checked, before it is renamed into `versions/` |
//! | `trash/` | A release being removed, renamed out of `versions/` before anything of it goes |
//! | `roots/` | The runtime and state roots the control daemons of this store have served (`.root`), those a command of this store has worked in (`.registered`), and the configuration documents either has written or read (`.document`) |
//! | `install.json` | The store's own record, which makes the directory a store |
//! | `update.lock`, `install.lock` | The locks an update and a starting control daemon take |
//! | `writers.lock` | The lock a command that writes a stored record takes, shared, and an update takes, exclusively, from before it checks the stores to after it switches |
//!
//! An update puts the new release beside the old ones and puts a new `current` link in the place of
//! the old one, in one step, and nothing else changes: whatever must follow an update names its path through
//! `current` ([`Running::stable`]), and whatever starts another process of its own release names
//! its release's own directory ([`Running::own`]). On macOS the step exchanges the two links, and the
//! old one stays beside `current` as `.current-<uuid>`, naming no more than a release's directory
//! and holding nothing, until the next switch takes it away.
//!
//! A path through `current` is for what is written down for something else to start later. A
//! program the host starts itself, now, from the release `current` names reads the link once and
//! holds the release it read ([`Store::hold_current`]), and uses the path of that release, which has
//! no link in it: a path walk through a link that a rename replaces rarely answers that the path is
//! missing, on Linux, and two walks through it can name two releases. The hold keeps the release on
//! disk from the read to at least the moment the program started has a hold of its own, however many
//! updates fall between the two.
//!
//! # Which release a process runs
//!
//! The kernel's record of the process's own image says, never the path the process was started
//! through: `proc_pidpath` on macOS, `/proc/self/exe` on Linux and `QueryFullProcessImageNameW` on
//! Windows ([`image_path`]). On macOS and on Windows the standard library returns the path as
//! started, so a `kr` started as `current/bin/kr` moments before an update would resolve `current`
//! afterwards and find the other release's files beside a program of this one. Nothing else in the
//! host's own crates asks where its program is.
//!
//! # The hold
//!
//! Each host executable of a store takes a shared lock on its release's `release.json` when it
//! starts ([`this_process`]) and keeps it until it exits; the kernel lets go of it however the
//! process ends. A release is removed only by whoever takes an exclusive lock on that same file
//! (`Store::retire`), which no running process of the release lets happen, and it is renamed out of
//! `versions/` while that lock is held, before anything is deleted. A process that opened the
//! manifest just as its release was being removed still gets its shared lock once the remover lets
//! go, so after locking it checks that `versions/<release>/release.json` is still the very file it
//! locked, and refuses to run when it is not.
//!
//! On Windows the hold is the open manifest itself: it is opened for reading with a share mode that
//! allows other handles to read and nothing else, and while it is open neither the manifest nor
//! any directory above it can be renamed or deleted. Whether a release is held is asked by opening
//! the manifest with a share mode that allows no other handle, which a holder refuses; a holder
//! that meets that brief handle waits for it. A running image does not hold its release on
//! Windows, which lets a directory with a program running from it be renamed, so only the
//! manifest's hold does. A program of a release whose directory was renamed away reads its image
//! under `trash/` and refuses to run.
//!
//! A process that starts another from its own release holds the release for it until the other
//! has a hold of its own: the control daemon's hold covers the workers it launches, and an update
//! waits for the daemon's launches to settle before the daemon stops.
//!
//! # The writers' lock
//!
//! A command of the `kr` family writes some records outside an update's hold, each stamped with a
//! version ([`Written`]). Between the update's check that the release it switches to can read every
//! store and its switch, such a command could write a version that release cannot read. So every
//! writer of such a record holds `writers.lock` shared ([`hold_writers`]) while it writes, and an
//! update holds it exclusively (`Store::try_lock_writers`) from before its check until its switch
//! has been made. Under the lock a writer reads the manifest of the release `current` names and
//! asks [`Writers::permit`] for the one record it is about to write: a record the manifest lists is
//! written only at the version the manifest says its release writes, and a record it does not list is
//! one that release does not read. A program of a release older or newer than `current`, which a
//! switch leaves running, therefore cannot leave a record that `current` cannot read.
//!
//! Before it takes `writers.lock` a writer registers what it works in ([`Writing`]), under
//! `install.lock` taken shared: the runtime and state roots, and the configuration document it
//! writes. An update holds `install.lock` exclusively from before it stops anything until it has
//! switched and surveys the store's roots under it, so a registration is either complete before
//! that survey, which then finds the root, or waits for the whole update and is judged by the
//! release it made current.
//!
//! A program that runs outside a store holds nothing, registers nothing and is permitted every
//! record.
//!
//! # Windows
//!
//! `current` is a directory junction, which any account can make. A switch points the junction
//! that is there at the new release in place, in one operation, so a program that reads the link or
//! walks a path through it at any moment of the switch finds the old release or the new one whole
//! and is not refused. Renaming a new junction over the name would replace the junction, and an
//! open that meets the old one on its way out is answered with access denied. A switch that cannot
//! open the junction to change it fails and replaces nothing. A switch that finds the name
//! replaced by something else while it points the junction fails and says so.
//!
//! A new junction is renamed in only where no `current` is there yet, which replaces nothing for a
//! reader to meet, or where what is there is not a junction. The product makes no other kind of
//! `current`: a directory or a file put there is refused by [`Store::current`] until the rename has
//! replaced it, and a symbolic link a person put there is replaced as the rename always replaced
//! it, so a program that reads it meanwhile can still be refused.
//!
//! A junction names an absolute path, so a store that is moved or copied has a `current` that names
//! the place it was made for, and [`Store::current`] refuses it. A store is kept on an NTFS volume.
//! A release is sealed by attribute and by an access-control list that lets its owner read it and
//! nothing that writes it.

use std::ffi::OsStr;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use kr_protocol::update::{MANIFEST_FILE, ReleaseManifest, ReleaseName};

pub mod names;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{free_space, seal_directory, seal_file, unseal_directory, windows_version};

/// What a test needs to meet a removal, or a switch of `current`, at the moment another process of
/// the account changes something it works in.
#[cfg(all(windows, feature = "testing"))]
pub mod removal_race {
    use std::path::Path;

    pub use super::windows::{Hook, Moment};

    /// Sets what runs at each moment of a removal or a switch, with the path it is at; `None` takes
    /// it away.
    pub fn hook(hook: Option<Hook>) {
        *super::windows::HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    /// Makes the existing empty directory `directory` a junction that names `target`.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the junction cannot be set.
    pub fn make_junction_in_place(directory: &Path, target: &Path) -> std::io::Result<()> {
        super::windows::make_junction_in_place(directory, target)
    }
}

/// The store's record, whose presence is what makes a directory a store.
pub const STORE_RECORD: &str = "install.json";

/// The link to the current release.
pub const CURRENT: &str = "current";

/// The directory each release is in.
pub const VERSIONS: &str = "versions";

/// The directory releases are unpacked and checked in.
pub const STAGING: &str = "staging";

/// The directory releases are moved into to be removed.
pub const TRASH: &str = "trash";

/// The lock file in the store's directory that a command that writes a stored record takes shared,
/// and an update takes exclusively.
pub const WRITERS_LOCK: &str = "writers.lock";

/// How many seconds a command that writes a stored record waits for an update that is switching
/// releases, and an update for a command that is writing one.
pub const WRITERS_WAIT_SECONDS: u64 = 30;

/// A host executable, by the name it has in every release's `bin/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Program {
    /// The command line.
    Kr,
    /// The command line's terminal restoration guard.
    AttachGuard,
    /// The control daemon.
    Controller,
    /// The session worker.
    Worker,
    /// The forwarder a native bridge and a launched agent run.
    Hook,
}

impl Program {
    /// The host executables the store names a path for. A release's `bin/` carries two more, the
    /// plugin host and the description process; the daemon finds the description process beside
    /// the worker, so the store is asked for the path of neither.
    pub const ALL: [Self; 5] = [
        Self::Kr,
        Self::AttachGuard,
        Self::Controller,
        Self::Worker,
        Self::Hook,
    ];

    /// The program's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Kr => "kr",
            Self::AttachGuard => "kr-attach-guard",
            Self::Controller => "kr-controller",
            Self::Worker => "kr-worker",
            Self::Hook => "kr-hook",
        }
    }

    /// The program's file name on this platform.
    #[must_use]
    pub fn file_name(self) -> String {
        format!("{}{}", self.name(), std::env::consts::EXE_SUFFIX)
    }
}

/// Why a store could not be read or changed, or why a program of it may not run.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// This process's own image could not be read from the operating system.
    #[error("where this program is could not be read from the operating system: {0}")]
    Image(#[source] std::io::Error),
    /// The release this process is in is not the one it started from, or is being removed.
    #[error("{path} {reason}")]
    Replaced {
        /// The release's directory, or its manifest.
        path: PathBuf,
        /// What happened to it.
        reason: &'static str,
    },
    /// A release's manifest is not one this build reads.
    #[error("{path} is not a release manifest this build reads: {source}")]
    Manifest {
        /// The manifest.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        source: kr_protocol::update::ManifestError,
    },
    /// A file or directory of the store could not be read or changed.
    #[error("{operation} {path}: {source}")]
    Io {
        /// What was being done.
        operation: &'static str,
        /// The path involved.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: std::io::Error,
    },
}

impl InstallError {
    fn io(operation: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }
}

/// The result of an operation on a store.
pub type Result<T> = std::result::Result<T, InstallError>;

/// Reads this process's own image from the kernel.
///
/// # Errors
///
/// Returns the operating system's error when it does not say.
pub fn image_path() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let pid = i32::try_from(std::process::id())
            .map_err(|_| std::io::Error::other("this process's number is out of range"))?;
        libproc::proc_pid::pidpath(pid)
            .map(PathBuf::from)
            .map_err(std::io::Error::other)
    }
    #[cfg(windows)]
    {
        windows::image_path()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        // `/proc/self/exe` on Linux: the kernel's own record of the image, which is what this
        // module is for.
        std::env::current_exe()
    }
}

/// What this process runs, read once, with its hold taken when it is a release of a store.
///
/// Each host executable calls this first thing, before it does anything a release could matter to,
/// and refuses to run on an error: a program whose release is being removed must not start work
/// the removal would take away from under it. A hook of an application is the one exception: its
/// contract is a neutral answer whatever happens, so it answers `{}` and exits successfully, and
/// says why on standard error. Every later call answers the same.
///
/// # Errors
///
/// Returns the error the first call met: an image the kernel would not describe, a release that
/// was replaced or is being removed, or a manifest this build does not read.
pub fn this_process() -> std::result::Result<&'static Running, &'static InstallError> {
    static RUNNING: OnceLock<Result<Running>> = OnceLock::new();
    RUNNING
        .get_or_init(|| {
            let image = image_path().map_err(InstallError::Image)?;
            Running::of_image(&image)
        })
        .as_ref()
}

/// What this process runs, for a program that must answer by a deadline: as [`this_process`], but a
/// release whose manifest another program holds exclusively, as a removal or a replacement does, is
/// refused at once and never waited for.
///
/// The answer is not kept, and the hold it takes lasts as long as the returned value does. A later
/// call of [`this_process`] takes the hold again, and this process's own hold lets it take that at
/// once.
///
/// # Errors
///
/// As [`this_process`], and [`InstallError::Replaced`] for a release that is being removed or
/// replaced at the moment of the call.
pub fn this_process_without_waiting() -> Result<Running> {
    let image = image_path().map_err(InstallError::Image)?;
    match Placed::of(&image) {
        Some(placed) if placed.place == Place::Versions && placed.in_bin => {
            let release = placed
                .release_directory_name
                .to_str()
                .and_then(|name| ReleaseName::new(name).ok())
                .ok_or_else(|| InstallError::Replaced {
                    path: placed.release_directory.clone(),
                    reason: "is not named as a release is",
                })?;
            let hold = hold_unread_within(&placed.store, &release, Duration::ZERO)?;
            let manifest = read_manifest(&hold, &placed.store.manifest(&release), &release)?;
            Ok(Running::Installed(Box::new(Installed {
                store: placed.store,
                release,
                manifest,
                _hold: hold,
            })))
        }
        // A build outside a store holds nothing, and every other place is refused without a wait.
        // The place read above decides: it is not read a second time.
        other => Running::of_placed(&image, other),
    }
}

/// Which environment this process's measurements are taken in: a released build, which runs from a
/// release in the install store, or any other build. A host never reports a staging environment,
/// which is a deployment of the service and not something a host is.
#[must_use]
pub fn measured_environment() -> kr_protocol::metrics::Environment {
    if this_process().ok().and_then(Running::store).is_some() {
        kr_protocol::metrics::Environment::Production
    } else {
        kr_protocol::metrics::Environment::Development
    }
}

/// Returns the forwarder a package registers, by the path an update keeps current, where one is
/// installed: the `kr-hook` of this process's installation through its store's `current` link, and
/// beside this process's own program for a build outside a store.
///
/// A package's flags, a native bridge's registration files, the doctor's reports and a session's
/// worker all name this path, so each of them says the same text however an update moves the
/// release `current` names.
#[must_use]
pub fn registered_forwarder() -> Option<PathBuf> {
    this_process().ok().and_then(registered_forwarder_of)
}

/// Returns the forwarder a package registers for `running`, where the file is there.
fn registered_forwarder_of(running: &Running) -> Option<PathBuf> {
    running.stable_if_present(Program::Hook)
}

/// What a process runs.
#[derive(Debug)]
pub enum Running {
    /// A release of a store, held for as long as this value lives.
    Installed(Box<Installed>),
    /// A build outside any store, whose programs are the ones beside its own.
    Loose {
        /// The directory the process's image is in.
        directory: PathBuf,
    },
}

/// A release of a store, and the hold on it.
#[derive(Debug)]
pub struct Installed {
    store: Store,
    release: ReleaseName,
    manifest: ReleaseManifest,
    /// The manifest, opened and locked shared. Nothing reads it again: holding it is the point.
    _hold: File,
}

impl Running {
    /// Works out what a process whose image is `image` runs, and takes the hold when that is a
    /// release of a store.
    ///
    /// A program at `versions/<release>/bin/` of a directory that holds a store record is that
    /// release's, and is held; anywhere else under `versions/` it is refused, since it would run
    /// from a release without holding it. A program anywhere under `trash/` or `staging/` of a
    /// store is refused: its release is being removed, or is not yet installed. Anything else is a
    /// build outside a store.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Replaced`] for a release being removed or replaced, and
    /// [`InstallError::Manifest`] for a manifest this build does not read.
    pub fn of_image(image: &Path) -> Result<Self> {
        Self::of_placed(image, Placed::of(image))
    }

    /// As [`Running::of_image`], for the place of `image` that the caller has already read.
    fn of_placed(image: &Path, placed: Option<Placed>) -> Result<Self> {
        let directory = image.parent().map(Path::to_path_buf).unwrap_or_default();
        let Some(placed) = placed else {
            return Ok(Self::Loose { directory });
        };
        match placed.place {
            Place::Versions if !placed.in_bin => Err(InstallError::Replaced {
                path: image.to_path_buf(),
                reason: "is inside a release of this host's store, and not where a release keeps \
                         its programs, so it does not start",
            }),
            Place::Versions => {
                let release = placed
                    .release_directory_name
                    .to_str()
                    .and_then(|name| ReleaseName::new(name).ok())
                    .ok_or_else(|| InstallError::Replaced {
                        path: placed.release_directory.clone(),
                        reason: "is not named as a release is",
                    })?;
                let (hold, manifest) = hold(&placed.store, &release)?;
                Ok(Self::Installed(Box::new(Installed {
                    store: placed.store,
                    release,
                    manifest,
                    _hold: hold,
                })))
            }
            Place::Trash => Err(InstallError::Replaced {
                path: placed.release_directory,
                reason: "is being removed from this host, so this program of it does not start",
            }),
            Place::Staging => Err(InstallError::Replaced {
                path: placed.release_directory,
                reason: "is still being installed, so this program of it does not start",
            }),
        }
    }

    /// The release, where this is one of a store.
    #[must_use]
    pub const fn release(&self) -> Option<&ReleaseName> {
        match self {
            Self::Installed(installed) => Some(&installed.release),
            Self::Loose { .. } => None,
        }
    }

    /// The release's manifest, where this is one of a store.
    #[must_use]
    pub const fn manifest(&self) -> Option<&ReleaseManifest> {
        match self {
            Self::Installed(installed) => Some(&installed.manifest),
            Self::Loose { .. } => None,
        }
    }

    /// The store, where this is one of a store.
    #[must_use]
    pub const fn store(&self) -> Option<&Store> {
        match self {
            Self::Installed(installed) => Some(&installed.store),
            Self::Loose { .. } => None,
        }
    }

    /// This release's own copy of a program: what a process starts when the program has to be of
    /// the same release as itself, such as the worker a control daemon launches.
    #[must_use]
    pub fn own(&self, program: Program) -> PathBuf {
        match self {
            Self::Installed(installed) => {
                installed.store.release_program(&installed.release, program)
            }
            Self::Loose { directory } => directory.join(program.file_name()),
        }
    }

    /// The program an update replaces: the path through `current` that whatever this host
    /// records for later names, such as the service definition that starts the control daemon.
    ///
    /// Outside a store it is the program beside this one, as before. A start the host makes itself,
    /// now, does not use it: see [`Store::hold_current`].
    #[must_use]
    pub fn stable(&self, program: Program) -> PathBuf {
        match self {
            Self::Installed(installed) => installed.store.stable(program),
            Self::Loose { directory } => directory.join(program.file_name()),
        }
    }

    /// [`Running::stable`], where the program is there, asked as [`Store::stable_if_present`]
    /// asks it.
    #[must_use]
    pub fn stable_if_present(&self, program: Program) -> Option<PathBuf> {
        match self {
            Self::Installed(installed) => installed.store.stable_if_present(program),
            Self::Loose { directory } => {
                let path = directory.join(program.file_name());
                path.is_file().then_some(path)
            }
        }
    }

    /// This release's qualified shell packages, where this is a release of a store.
    ///
    /// A build outside a store finds its packages where it always has.
    #[must_use]
    pub fn shells(&self) -> Option<PathBuf> {
        match self {
            Self::Installed(installed) => Some(
                installed
                    .store
                    .release_directory(&installed.release)
                    .join("shells"),
            ),
            Self::Loose { .. } => None,
        }
    }

    /// The release a process of this build states in its build identifier: the release's name in
    /// a store, and `outside` beyond one.
    #[must_use]
    pub fn stated_release<'a>(&'a self, outside: &'a str) -> &'a str {
        self.release().map_or(outside, ReleaseName::as_str)
    }
}

/// Where in a store an image is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// An installed release.
    Versions,
    /// A release being removed.
    Trash,
    /// A release being installed.
    Staging,
}

/// An image that is inside a store.
struct Placed {
    store: Store,
    place: Place,
    /// The directory directly under the place that the image is in: a release's own directory
    /// under `versions/`, and whatever an unpacking or a removal made under the others.
    release_directory: PathBuf,
    release_directory_name: std::ffi::OsString,
    /// Whether the image is directly in the release directory's `bin/`, where a release keeps its
    /// programs.
    in_bin: bool,
}

impl Placed {
    /// Where `image` is in a store: anywhere under the `versions/`, `staging/` or `trash/` of a
    /// directory that holds a store record. The nearest such directory above the image decides.
    fn of(image: &Path) -> Option<Self> {
        let mut below = image;
        for holder in image.ancestors().skip(1) {
            let place = match holder.file_name().and_then(OsStr::to_str) {
                Some(name) if names_alike(name, VERSIONS) => Some(Place::Versions),
                Some(name) if names_alike(name, STAGING) => Some(Place::Staging),
                Some(name) if names_alike(name, TRASH) => Some(Place::Trash),
                _ => None,
            };
            if let (Some(place), Some(root)) = (place, holder.parent()) {
                let store = Store::at(root);
                if store.is_store() {
                    return Some(Self {
                        store,
                        place,
                        release_directory: below.to_path_buf(),
                        release_directory_name: below.file_name()?.to_os_string(),
                        in_bin: image.parent().is_some_and(|parent| {
                            parent.parent() == Some(below)
                                && parent
                                    .file_name()
                                    .and_then(OsStr::to_str)
                                    .is_some_and(|name| names_alike(name, "bin"))
                        }),
                    });
                }
            }
            below = holder;
        }
        None
    }
}

/// Whether a directory is named as the store names it. Windows file systems do not tell capitals
/// from small letters, so a program started through `VERSIONS` is one of `versions`.
fn names_alike(found: &str, expected: &str) -> bool {
    if cfg!(windows) {
        found.eq_ignore_ascii_case(expected)
    } else {
        found == expected
    }
}

/// How long a starting program waits for a removal or replacement of its release, which holds the
/// release's manifest exclusively while it moves the release, before it refuses to start.
const HOLD_WAIT: Duration = Duration::from_secs(30);

/// Opens a file of a release for reading without following a link or waiting for a writer, and
/// checks that it is a regular file: a link or a pipe planted under a release's name would
/// otherwise turn a read into a read of something else, or a wait that never ends.
///
/// # Errors
///
/// Returns the operating system's error, [`std::io::ErrorKind::NotFound`] among them, and an error
/// of kind `InvalidData` for a link and for anything but a regular file.
#[cfg(unix)]
pub fn open_regular_file(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};

    let file = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|error| match error {
        rustix::io::Errno::LOOP | rustix::io::Errno::MLINK => std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "it is a link, and no file of a release is",
        ),
        other => std::io::Error::from(other),
    })?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "it is not a regular file",
        ));
    }
    Ok(file)
}

/// Opens a file of a release for reading without following a link, and checks that it is a regular
/// file on a disk.
///
/// # Errors
///
/// Returns the operating system's error, [`std::io::ErrorKind::NotFound`] among them, and an error
/// of kind `InvalidData` for a link and for anything but a regular file.
#[cfg(windows)]
pub fn open_regular_file(path: &Path) -> std::io::Result<File> {
    windows::open_regular_file(path)
}

/// Reads a file of a release whole, refusing what [`open_regular_file`] refuses and one longer
/// than `limit`.
///
/// # Errors
///
/// Returns the failure to open or read it, and `InvalidData` for a file longer than `limit`.
pub fn read_regular_file(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    open_regular_file(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the file is larger than any this host reads here",
        ));
    }
    Ok(bytes)
}

/// Opens a release's manifest, takes the shared hold on it, and checks that the file locked is
/// still the release's manifest.
#[cfg(unix)]
fn hold(store: &Store, release: &ReleaseName) -> Result<(File, ReleaseManifest)> {
    let path = store.manifest(release);
    let file = open_regular_file(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            InstallError::Replaced {
                path: path.clone(),
                reason: "is gone: this release was removed from this host after this program \
                         started",
            }
        } else {
            InstallError::io("open", &path, error)
        }
    })?;
    hold_opened(file, path, release)
}

/// Takes the shared hold on a manifest already opened at `path`, checks that `path` still names
/// the file locked, and reads the manifest.
///
/// Separate from the open, because what happens between the two is what the check is for: a
/// release removed after its manifest was opened leaves the open file behind, and the lock on it
/// is granted as soon as the removal lets go.
#[cfg(unix)]
fn hold_opened(
    file: File,
    path: PathBuf,
    release: &ReleaseName,
) -> Result<(File, ReleaseManifest)> {
    hold_opened_within(file, path, release, HOLD_WAIT)
}

/// [`hold_opened`], waiting up to `within` for a removal or replacement of the release to let go
/// of its manifest.
#[cfg(unix)]
fn hold_opened_within(
    file: File,
    path: PathBuf,
    release: &ReleaseName,
    within: Duration,
) -> Result<(File, ReleaseManifest)> {
    lock_opened_within(&file, &path, within)?;
    let manifest = read_manifest(&file, &path, release).inspect_err(|_| {
        let _ = filelock::release(&file);
    })?;
    Ok((file, manifest))
}

/// Takes the shared hold on a manifest already opened at `path`, waiting up to `within`, and checks
/// that `path` still names the file locked. The manifest is not read.
#[cfg(unix)]
fn lock_opened_within(file: &File, path: &Path, within: Duration) -> Result<()> {
    if !lock_within(file, path, Locking::Shared, within)? {
        return Err(InstallError::Replaced {
            path: path.to_path_buf(),
            reason: "is being removed or replaced, and that has not finished: this program of it \
                     does not start",
        });
    }
    still_named_by(file, path).inspect_err(|_| {
        let _ = filelock::release(file);
    })
}

/// Checks that `path` still names `file`, which holds the shared lock.
#[cfg(unix)]
fn still_named_by(file: &File, path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    let held = file
        .metadata()
        .map_err(|error| InstallError::io("read", path, error))?;
    let named = std::fs::symlink_metadata(path).ok();
    if named.is_none_or(|named| named.dev() != held.dev() || named.ino() != held.ino()) {
        return Err(InstallError::Replaced {
            path: path.to_path_buf(),
            reason: "is no longer the file this program locked: its release was removed or \
                     replaced while it started",
        });
    }
    Ok(())
}

/// Opens a release's manifest and takes the shared hold on it, waiting up to `within`, without
/// reading the manifest: a program that only keeps the release for another to start needs the hold
/// and not what the manifest says.
#[cfg(unix)]
fn hold_unread_within(store: &Store, release: &ReleaseName, within: Duration) -> Result<File> {
    let path = store.manifest(release);
    let file = open_regular_file(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            InstallError::Replaced {
                path: path.clone(),
                reason: "is gone: this release was removed from this host after this program \
                         started",
            }
        } else {
            InstallError::io("open", &path, error)
        }
    })?;
    lock_opened_within(&file, &path, within)?;
    Ok(file)
}

/// Reads the manifest from an open file at `path`, and checks that it names `release`.
fn read_manifest(file: &File, path: &Path, release: &ReleaseName) -> Result<ReleaseManifest> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    let limit = kr_protocol::update::MAX_MANIFEST_LEN;
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| InstallError::io("read", path, error))?;
    if bytes.len() as u64 > limit {
        return Err(InstallError::Manifest {
            path: path.to_path_buf(),
            source: kr_protocol::update::ManifestError::Malformed(
                "it is larger than any release's manifest".to_owned(),
            ),
        });
    }
    let manifest =
        ReleaseManifest::read_document(&bytes).map_err(|source| InstallError::Manifest {
            path: path.to_path_buf(),
            source,
        })?;
    if manifest.release != *release {
        return Err(InstallError::Replaced {
            path: path.to_path_buf(),
            reason: "names another release than the directory it is in",
        });
    }
    Ok(manifest)
}

/// Opens a release's manifest to hold the release, and checks that the file held is still the
/// release's manifest.
#[cfg(windows)]
fn hold(store: &Store, release: &ReleaseName) -> Result<(File, ReleaseManifest)> {
    hold_within(store, release, HOLD_WAIT)
}

/// [`hold`], waiting up to `within` for a brief handle on the manifest, or a removal that has not
/// finished, to let go.
#[cfg(windows)]
fn hold_within(
    store: &Store,
    release: &ReleaseName,
    within: Duration,
) -> Result<(File, ReleaseManifest)> {
    let file = hold_unread_within(store, release, within)?;
    let manifest = read_manifest(&file, &store.manifest(release), release)?;
    Ok((file, manifest))
}

/// [`hold_within`] without reading the manifest: a program that only keeps the release for another
/// to start needs the hold and not what the manifest says.
#[cfg(windows)]
fn hold_unread_within(store: &Store, release: &ReleaseName, within: Duration) -> Result<File> {
    let path = store.manifest(release);
    let file = windows::open_for_hold(&path, within).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            InstallError::Replaced {
                path: path.clone(),
                reason: "is gone: this release was removed from this host after this program \
                         started",
            }
        } else if windows::is_sharing_violation(&error) {
            InstallError::Replaced {
                path: path.clone(),
                reason: "is being removed or replaced, and that has not finished: this program of \
                         it does not start",
            }
        } else {
            InstallError::io("open", &path, error)
        }
    })?;
    let named = windows::open_regular_file(&path)
        .ok()
        .and_then(|named| windows::identity(&named).ok());
    let held = windows::identity(&file).map_err(|error| InstallError::io("read", &path, error))?;
    if named != Some(held) {
        return Err(InstallError::Replaced {
            path,
            reason: "is no longer the file this program locked: its release was removed or \
                     replaced while it started",
        });
    }
    Ok(file)
}

/// How a lock file is locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Locking {
    /// Any number of holders at once.
    Shared,
    /// One holder, and no shared holder beside it.
    Exclusive,
}

/// The file locks of a store's lock files: advisory `flock` on Unix, and on Windows a lock of the
/// whole file by the open handle, which the standard library asks of the system. Either belongs to
/// the open file and goes when the last handle to it is closed, which a program started by another
/// thread may delay until its own program takes over: a lock that must end when its holder ends is
/// let go of with `release` before the handle closes.
mod filelock {
    use std::fs::File;

    use super::Locking;

    /// Takes the lock without waiting, and says whether it was taken.
    #[cfg(unix)]
    pub(super) fn try_take(file: &File, locking: Locking) -> std::io::Result<bool> {
        let operation = match locking {
            Locking::Shared => rustix::fs::FlockOperation::NonBlockingLockShared,
            Locking::Exclusive => rustix::fs::FlockOperation::NonBlockingLockExclusive,
        };
        loop {
            match rustix::fs::flock(file, operation) {
                Ok(()) => return Ok(true),
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::WOULDBLOCK) => return Ok(false),
                Err(error) => return Err(std::io::Error::from(error)),
            }
        }
    }

    /// Takes the lock without waiting, and says whether it was taken.
    #[cfg(windows)]
    pub(super) fn try_take(file: &File, locking: Locking) -> std::io::Result<bool> {
        use std::fs::TryLockError;

        let taken = match locking {
            Locking::Shared => file.try_lock_shared(),
            Locking::Exclusive => file.try_lock(),
        };
        match taken {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Takes the lock, waiting for it.
    #[cfg(unix)]
    pub(super) fn take(file: &File, locking: Locking) -> std::io::Result<()> {
        let operation = match locking {
            Locking::Shared => rustix::fs::FlockOperation::LockShared,
            Locking::Exclusive => rustix::fs::FlockOperation::LockExclusive,
        };
        loop {
            match rustix::fs::flock(file, operation) {
                Ok(()) => return Ok(()),
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(std::io::Error::from(error)),
            }
        }
    }

    /// Takes the lock, waiting for it.
    #[cfg(windows)]
    pub(super) fn take(file: &File, locking: Locking) -> std::io::Result<()> {
        match locking {
            Locking::Shared => file.lock_shared(),
            Locking::Exclusive => file.lock(),
        }
    }

    /// Lets go of the lock at once, without waiting for the file to be closed.
    #[cfg(unix)]
    pub(super) fn release(file: &File) -> std::io::Result<()> {
        rustix::fs::flock(file, rustix::fs::FlockOperation::Unlock).map_err(std::io::Error::from)
    }

    /// Lets go of the lock at once, without waiting for the file to be closed.
    #[cfg(windows)]
    pub(super) fn release(file: &File) -> std::io::Result<()> {
        file.unlock()
    }
}

#[cfg(test)]
thread_local! {
    /// What a case runs in place of the wait between two tries at a lock, to let go of a lock it
    /// holds at a try of its choosing.
    static BETWEEN_TRIES: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Waits a moment before the next try at a lock.
fn pause_between_tries() {
    #[cfg(test)]
    {
        let ran = BETWEEN_TRIES.with(|hook| match hook.borrow_mut().as_mut() {
            Some(run) => {
                run();
                true
            }
            None => false,
        });
        if ran {
            return;
        }
    }
    std::thread::sleep(Duration::from_millis(10));
}

/// Takes a lock on an open file without blocking, trying again for as long as `within`, and says
/// whether it was taken.
fn lock_within(file: &File, path: &Path, locking: Locking, within: Duration) -> Result<bool> {
    let deadline = Instant::now() + within;
    loop {
        match filelock::try_take(file, locking) {
            Ok(true) => return Ok(true),
            Ok(false) if Instant::now() < deadline => pause_between_tries(),
            Ok(false) => return Ok(false),
            Err(error) => return Err(InstallError::io("lock", path, error)),
        }
    }
}

/// Takes a lock on an open file, waiting for it.
///
/// Only what waits for a bounded section of an update takes a lock this way, a control daemon's
/// start lock; a release's manifest is locked by [`lock_within`].
fn lock(file: &File, path: &Path, locking: Locking) -> Result<()> {
    filelock::take(file, locking).map_err(|error| InstallError::io("lock", path, error))
}

/// Whether nothing holds the release whose manifest is `file`: the exclusive lock is taken to find
/// out, and let go of by unlocking it. A lock goes with its last descriptor, and a program started
/// meanwhile has a copy of this one until its own program takes over, so closing the file would
/// leave the lock to that program and the question would hold what it asked about.
#[cfg(unix)]
fn probe_is_free(file: &File) -> std::io::Result<bool> {
    if filelock::try_take(file, Locking::Exclusive)? {
        filelock::release(file)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// A file this process holds locked exclusively, unlocked when this is dropped and before the file
/// closes, on every path that ends the lock: a program started meanwhile has a copy of the file
/// until its own program takes over, and a lock left to the close would stay with that copy.
#[cfg(unix)]
struct Locked(File);

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        let _ = filelock::release(&self.0);
    }
}

/// What a case runs once a removal holds a manifest's lock, to start a program that keeps a copy
/// of the file.
#[cfg(all(test, unix))]
type AfterRemovalLock = Box<dyn FnMut(&File)>;

#[cfg(all(test, unix))]
thread_local! {
    /// The case's own step once a removal holds a manifest's lock, if it has one.
    static AFTER_REMOVAL_LOCK: std::cell::RefCell<Option<AfterRemovalLock>> =
        const { std::cell::RefCell::new(None) };
}

/// A host's store of installed releases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The store at `root`, whether or not there is one there yet.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Where this user's store is on this platform, where the platform says where a user's own
    /// data goes: `~/Library/Application Support/KalaReach/host` on macOS,
    /// `$XDG_DATA_HOME/kalareach/host` on Linux (`~/.local/share` when that is unset) and
    /// `%LOCALAPPDATA%\KalaReach\host` on Windows. A variable that is empty or is not an absolute
    /// path counts as not set.
    #[must_use]
    pub fn default_root() -> Option<PathBuf> {
        Self::default_root_from(|name| std::env::var_os(name))
    }

    /// Where this user's store is, with the value of each variable given by `variable`: a variable
    /// that is empty or not an absolute path counts as not set.
    fn default_root_from(variable: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
        let directory = |name: &str| crate::paths::absolute_path(variable(name));
        if cfg!(windows) {
            return directory("LOCALAPPDATA").map(|base| base.join("KalaReach").join("host"));
        }
        let home = directory("HOME");
        if cfg!(target_os = "macos") {
            return home.map(|home| {
                home.join("Library")
                    .join("Application Support")
                    .join("KalaReach")
                    .join("host")
            });
        }
        directory("XDG_DATA_HOME")
            .or_else(|| home.map(|home| home.join(".local").join("share")))
            .map(|data| data.join("kalareach").join("host"))
    }

    /// The store's directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the directory is a store: whether it holds a store record.
    #[must_use]
    pub fn is_store(&self) -> bool {
        self.record().is_file()
    }

    /// The store's record.
    #[must_use]
    pub fn record(&self) -> PathBuf {
        self.root.join(STORE_RECORD)
    }

    /// The directory the releases are in.
    #[must_use]
    pub fn versions(&self) -> PathBuf {
        self.root.join(VERSIONS)
    }

    /// One release's directory.
    #[must_use]
    pub fn release_directory(&self, release: &ReleaseName) -> PathBuf {
        self.versions().join(release.as_str())
    }

    /// One release's manifest.
    #[must_use]
    pub fn manifest(&self, release: &ReleaseName) -> PathBuf {
        self.release_directory(release).join(MANIFEST_FILE)
    }

    /// The link to the current release.
    #[must_use]
    pub fn current_link(&self) -> PathBuf {
        self.root.join(CURRENT)
    }

    /// Where releases are unpacked and checked.
    #[must_use]
    pub fn staging(&self) -> PathBuf {
        self.root.join(STAGING)
    }

    /// Where a release goes to be removed.
    #[must_use]
    pub fn trash(&self) -> PathBuf {
        self.root.join(TRASH)
    }

    /// Where the roots this store's daemons served are recorded.
    #[must_use]
    pub fn roots(&self) -> PathBuf {
        self.root.join("roots")
    }

    /// The program an update replaces, through `current`.
    ///
    /// This is the path to write down for a program that will be started later, by something that
    /// is not this host: it follows every update. A start the host makes itself, now, uses
    /// [`Store::hold_current`] instead.
    #[must_use]
    pub fn stable(&self, program: Program) -> PathBuf {
        self.current_link().join("bin").join(program.file_name())
    }

    /// The current release's qualified shell packages, through `current`.
    ///
    /// Like [`Store::stable`], this is a path to write down. Reading the packages now uses
    /// [`Store::hold_current`].
    #[must_use]
    pub fn stable_shells(&self) -> PathBuf {
        self.current_link().join("shells")
    }

    /// One release's own copy of a program: a path with no link in it.
    #[must_use]
    pub fn release_program(&self, release: &ReleaseName, program: Program) -> PathBuf {
        self.release_directory(release)
            .join("bin")
            .join(program.file_name())
    }

    /// Reads `current` once and holds the release it names, for a command that starts a program of
    /// that release or reads its files.
    ///
    /// The paths of the release come from the value returned ([`CurrentRelease::program`],
    /// [`CurrentRelease::shells`]) and have no link in them, so the start or the read walks nothing
    /// a switch replaces and meets the one release that was read. On Linux a walk through a link
    /// that a rename replaces rarely answers that a path is missing, and two walks through it, such
    /// as the programs of one start, can name two releases. The release stays on disk for as long as
    /// the value lives, though updates switch and remove releases meanwhile: a start that waits
    /// for two updates to collect its release would otherwise find nothing to start. A start that
    /// replaces the process hands the hold to the program ([`CurrentRelease::into_hold`], then
    /// `Hold::exec`).
    ///
    /// The hold is the one a program of the release takes for itself, and it waits as that one does
    /// for a brief probe of the release ([`Store::held`]) or a removal to let go. It does not read
    /// the release's manifest: what the release is is for the program started from it to find out,
    /// so a `kr` that cannot read a newer release's manifest still hands its command to it. A
    /// release that is gone, or was taken out of `versions/` while the hold was taken, was not
    /// current any more, and the link is read again. `None` when no release is current.
    ///
    /// # Errors
    ///
    /// Returns what [`Store::current`] returns, [`InstallError::Io`] when the manifest cannot be
    /// opened or locked, and [`InstallError::Replaced`] when the release the link names could not
    /// be held: it is gone, or is being removed, or a program kept its manifest locked for as long
    /// as the hold waited.
    pub fn hold_current(&self) -> Result<Option<CurrentRelease>> {
        for _ in 0..HOLD_CURRENT_ATTEMPTS {
            let Some(release) = self.current()? else {
                return Ok(None);
            };
            match hold_unread_within(self, &release, HOLD_WAIT) {
                Ok(file) => {
                    return Ok(Some(CurrentRelease {
                        store: self.clone(),
                        release,
                        hold: Hold { file },
                    }));
                }
                // A release `current` still names that cannot be held is not one a second read
                // finds anything else for: a stuck holder would be waited for again.
                Err(InstallError::Replaced { .. })
                    if self.current()?.as_ref() == Some(&release) =>
                {
                    break;
                }
                Err(InstallError::Replaced { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Err(InstallError::Replaced {
            path: self.current_link(),
            reason: "names a release that could not be held: it is gone or being removed, or a \
                     program keeps its manifest locked",
        })
    }

    /// The path [`Store::stable`] names, where the program is there.
    ///
    /// Whether it is there is asked of the release `current` names, read once, so a switch under
    /// way never makes a program every release carries look absent. What is written down stays the
    /// stable path. The answer is for what is written down; a start uses [`Store::hold_current`].
    #[must_use]
    pub fn stable_if_present(&self, program: Program) -> Option<PathBuf> {
        let release = self.current().ok().flatten()?;
        self.release_program(&release, program)
            .is_file()
            .then(|| self.stable(program))
    }

    /// The store a path written down for a program through `current` ([`Store::stable`]) belongs
    /// to: `<store>/current/bin/<program>`, where `<store>` holds a store record. `None` for any
    /// other path.
    #[must_use]
    pub fn of_stable_path(path: &Path, program: Program) -> Option<Self> {
        let bin = path.parent()?;
        let current = bin.parent()?;
        let store = Self::at(current.parent()?);
        (path.file_name()?.to_str()? == program.file_name()
            && bin.file_name()?.to_str()? == "bin"
            && current.file_name()?.to_str()? == CURRENT)
            .then_some(store)
            .filter(Self::is_store)
    }

    /// Whether `image`, the path the kernel names for a process's own image, is `program` of a
    /// release this store keeps in `versions/`. A program under `staging/` or `trash/`, one outside
    /// the store, and another program of a kept release are not. Both paths are resolved first, so
    /// a store under a link, and the prefix Windows puts on a resolved path, are the same place.
    #[must_use]
    pub fn keeps_program(&self, image: &Path, program: Program) -> bool {
        let (Ok(versions), Ok(image)) = (
            std::fs::canonicalize(self.versions()),
            std::fs::canonicalize(image),
        ) else {
            return false;
        };
        let Ok(inside) = image.strip_prefix(versions) else {
            return false;
        };
        let names: Vec<_> = inside
            .components()
            .map(|part| match part {
                std::path::Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect();
        matches!(
            names.as_slice(),
            [Some(release), Some("bin"), Some(file)]
                if ReleaseName::new(*release).is_ok() && *file == program.file_name()
        )
    }

    /// Creates the store's directories, owner-only, where they are missing. The store record is
    /// the caller's to write: until it exists nothing treats the directory as a store.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when a directory cannot be created, or is not owner-only.
    pub fn create_directories(&self) -> Result<()> {
        #[cfg(windows)]
        self.require_ntfs()?;
        for directory in [
            self.root.clone(),
            self.versions(),
            self.staging(),
            self.trash(),
            self.roots(),
        ] {
            crate::paths::create_private_tree(&self.root, &directory).map_err(|error| {
                InstallError::io(
                    "create the store directory",
                    &directory,
                    std::io::Error::other(error),
                )
            })?;
        }
        Ok(())
    }

    /// Refuses a store whose place is not on an NTFS volume: its `current` is a junction that is
    /// pointed at a release in place, and the store's files are read-only by access-control list,
    /// which other file systems do not give the same meaning.
    #[cfg(windows)]
    fn require_ntfs(&self) -> Result<()> {
        // The nearest directory that exists decides, since the store's own may not be made yet.
        let existing = self
            .root
            .ancestors()
            .find(|directory| directory.is_dir())
            .unwrap_or(&self.root);
        match windows::is_ntfs(existing) {
            Ok(true) => Ok(()),
            Ok(false) => Err(InstallError::Replaced {
                path: self.root.clone(),
                reason: "is not on an NTFS volume, which is where a Windows host keeps its store of releases",
            }),
            Err(error) => Err(InstallError::io("read the volume of", &self.root, error)),
        }
    }

    /// The release `current` names, where it names one.
    ///
    /// A read that finds no `current`, or on Unix a `current` that is no link, reads again (three
    /// times in all) before it says so: on macOS a switch that runs while a read is under way can
    /// take away the link the read had looked up. A read held up three times in a row for as long
    /// as a switch takes still gives that answer. On Windows a switch points the junction that the
    /// store made at the new release in place, so a read finds the old release or the new one whole
    /// at every moment of it, and a read that is refused is an error that is not read again.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the link cannot be read, and [`InstallError::Replaced`]
    /// when it names something other than a release of this store.
    pub fn current(&self) -> Result<Option<ReleaseName>> {
        let link = self.current_link();
        let target = match read_link_again_if_gone(&link) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(InstallError::io("read the link", &link, error)),
        };
        self.release_named_by(&target)
            .map(Some)
            .ok_or(InstallError::Replaced {
                path: link,
                reason: "names something other than a release of this store",
            })
    }

    /// The release a link to `target` names, where it names one of this store.
    #[cfg(unix)]
    fn release_named_by(&self, target: &Path) -> Option<ReleaseName> {
        let mut parts = target.components();
        match (parts.next(), parts.next(), parts.next()) {
            (
                Some(std::path::Component::Normal(versions)),
                Some(std::path::Component::Normal(name)),
                None,
            ) if versions == OsStr::new(VERSIONS) => {
                name.to_str().and_then(|name| ReleaseName::new(name).ok())
            }
            _ => None,
        }
    }

    /// The release a junction to `target` names, where it names one of this store: a directory
    /// directly inside this store's `versions`, however the two paths are spelled.
    #[cfg(windows)]
    fn release_named_by(&self, target: &Path) -> Option<ReleaseName> {
        let name = target.file_name()?.to_str()?;
        let release = ReleaseName::new(name).ok()?;
        windows::same_object(target.parent()?, &self.versions()).then_some(release)
    }

    /// Every release in `versions/`, by name, in name order.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the directory cannot be read.
    pub fn releases(&self) -> Result<Vec<ReleaseName>> {
        let versions = self.versions();
        let entries = match std::fs::read_dir(&versions) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(InstallError::io("read", &versions, error)),
        };
        let mut releases = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| InstallError::io("read", &versions, error))?;
            if let Some(release) = entry
                .file_name()
                .to_str()
                .and_then(|name| ReleaseName::new(name).ok())
            {
                releases.push(release);
            }
        }
        releases.sort();
        Ok(releases)
    }
}

impl Store {
    /// Takes the update lock, which one update holds from its first look at the host to its last
    /// start, when no other update holds it. A first install holds it too, and `current` changes
    /// only under it ([`Self::switch`]).
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the lock file cannot be opened or locked for any reason
    /// but another holder.
    pub fn try_lock_update(&self) -> Result<Option<StoreLock>> {
        StoreLock::try_take(&self.root.join("update.lock"), Locking::Exclusive)
    }

    /// Takes the install lock exclusively when nothing holds it, without waiting: nothing starts
    /// a control daemon of this store while it is held, which is what an update switches `current`
    /// under. A control daemon holds it, shared, from its look at `current` until it has taken its
    /// environment, so a caller that has to have it retries for as long as it can afford to wait:
    /// no call takes it exclusively without a bound. A starting daemon, for its part, waits for
    /// [`Self::lock_start`] for as long as an update's own bounded section lasts.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the lock file cannot be opened or locked for any reason
    /// but a holder.
    pub fn try_lock_install(&self) -> Result<Option<ExclusiveInstall>> {
        StoreLock::try_take(&self.root.join("install.lock"), Locking::Exclusive)
            .map(|taken| taken.map(ExclusiveInstall))
    }

    /// Takes the writers' lock exclusively when no command holds it, without waiting. An update
    /// holds it from before it checks the stores until it has switched `current`; the caller
    /// retries for as long as it can afford to wait.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the lock file cannot be opened or locked for any reason
    /// but a holder.
    pub fn try_lock_writers(&self) -> Result<Option<ExclusiveWriters>> {
        StoreLock::try_take(&self.root.join(WRITERS_LOCK), Locking::Exclusive)
            .map(|taken| taken.map(ExclusiveWriters))
    }

    /// Registers what a command works in, then holds the writers' lock shared, for a command that
    /// writes a stored record in this store, and reads the manifest of the release `current` names
    /// under it.
    ///
    /// The registration is made under the install lock, taken shared, which an update holds
    /// exclusively from before it stops anything until it has switched: a registration made before
    /// the update's survey of the store's roots is found by it, and one that is not waits for the
    /// whole update and is judged by the release it made current. The install lock is let go of
    /// once the writers' lock is held.
    ///
    /// `own` is the release of the program that writes, where it is one of this store. Both locks
    /// are polled for up to `wait` together; `on_wait` runs once, if the first try of either finds
    /// it held.
    ///
    /// # Errors
    ///
    /// Returns [`WriteRefused::Switching`] when an update held a lock for the whole wait, and
    /// [`WriteRefused::Store`] when a lock cannot be opened or locked, when the registration cannot
    /// be written, or when `current` names no release whose manifest this build reads. Nothing a
    /// command writes has been written then.
    pub fn hold_writers(
        &self,
        own: Option<&ReleaseName>,
        writing: &Writing,
        wait: Duration,
        on_wait: &mut dyn FnMut(),
    ) -> std::result::Result<Writers, WriteRefused> {
        let started = Instant::now();
        let mut said = false;
        let mut notice = || {
            if !std::mem::replace(&mut said, true) {
                on_wait();
            }
        };
        let install =
            StoreLock::take_shared_within(&self.root.join("install.lock"), wait, &mut notice)
                .map_err(WriteRefused::Store)?
                .ok_or(WriteRefused::Switching)?;
        self.register(writing).map_err(WriteRefused::Store)?;
        let lock = StoreLock::take_shared_within(
            &self.root.join(WRITERS_LOCK),
            wait.saturating_sub(started.elapsed()),
            &mut notice,
        )
        .map_err(WriteRefused::Store)?
        .ok_or(WriteRefused::Switching)?;
        drop(install);
        let link = self.current_link();
        let current = self
            .current()
            .map_err(WriteRefused::Store)?
            .ok_or(WriteRefused::Store(InstallError::Replaced {
                path: link,
                reason: "does not exist: this store has no current release",
            }))?;
        let path = self.manifest(&current);
        let file = open_regular_file(&path)
            .map_err(|error| WriteRefused::Store(InstallError::io("open", &path, error)))?;
        let manifest = read_manifest(&file, &path, &current).map_err(WriteRefused::Store)?;
        Ok(Writers {
            shared: Some(Shared {
                _lock: lock,
                current,
                own: own.cloned(),
                manifest,
            }),
        })
    }

    /// Takes the install lock shared, waiting for it: a control daemon holds it while it starts,
    /// so `current` cannot change between its look at it and its taking the environment.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the lock file cannot be opened or locked.
    pub fn lock_start(&self) -> Result<StoreLock> {
        StoreLock::take(&self.root.join("install.lock"), Locking::Shared)
    }
}

#[cfg(unix)]
impl Store {
    /// Makes `release` current: one new link put in the place of `current`, and the store's
    /// directory flushed so the change survives a crash. Nothing else changes. A link that an
    /// earlier switch left beside `current` is taken away first: the one it swapped out, on macOS,
    /// or the one a crash left, anywhere.
    ///
    /// `update` is the update lock, so what `current` names stays what an install or an update
    /// found it to be for as long as that holds it. `install` is the install lock, taken
    /// exclusively: nothing starts a control daemon of this store while `current` changes.
    /// `writers` is the writers' lock, taken exclusively: no command writes a stored record
    /// meanwhile, and the next one to do so is judged by the release this makes current.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the link cannot be made, renamed or flushed, and
    /// [`InstallError::Replaced`] when the release is not in this store.
    pub fn switch(
        &self,
        release: &ReleaseName,
        update: &StoreLock,
        install: &ExclusiveInstall,
        writers: &ExclusiveWriters,
    ) -> Result<()> {
        debug_assert_eq!(update.path, self.root.join("update.lock"));
        debug_assert_eq!(install.0.path, self.root.join("install.lock"));
        debug_assert_eq!(writers.0.path, self.root.join(WRITERS_LOCK));
        if !self.manifest(release).is_file() {
            return Err(InstallError::Replaced {
                path: self.release_directory(release),
                reason: "is not a release of this store",
            });
        }
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(&format!(".{CURRENT}-")))
                    && entry.file_type().is_ok_and(|kind| kind.is_symlink())
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let temporary = self.root.join(format!(".{CURRENT}-{}", crate::new_uuid()));
        std::os::unix::fs::symlink(Path::new(VERSIONS).join(release.as_str()), &temporary)
            .map_err(|error| InstallError::io("make the link", &temporary, error))?;
        if let Err(error) = self.put_in_place_of_current(&temporary) {
            let _ = std::fs::remove_file(&temporary);
            return Err(InstallError::io("rename", self.current_link(), error));
        }
        sync_directory(&self.root)
    }

    /// Puts the link at `temporary` in the place of `current`, by one rename.
    #[cfg(not(target_os = "macos"))]
    fn put_in_place_of_current(&self, temporary: &Path) -> std::io::Result<()> {
        std::fs::rename(temporary, self.current_link())
    }

    /// Puts the link at `temporary` in the place of `current`, by exchanging the two names when
    /// `current` exists and by one rename when it does not.
    ///
    /// A rename over a name that holds a link is not one step on APFS: a reader that resolves the
    /// name while it is replaced sometimes finds no link there (`readlink` fails with `EINVAL`, and
    /// the program through it is missing). Three readers that read `current` while a loop renamed a
    /// fresh link over it failed about 2% of their reads at normal priority (2,027 of 88,322).
    /// Exchanging the names with `RENAME_SWAP` removes that, provided the old link stays: the
    /// exchange leaves it at `temporary`, and a reader that resolved `current` just before still
    /// holds it, so removing it at once made those readers fail in the background scheduling class
    /// (13 to 23 reads in about 420,000). With the old link kept, the same loops failed none of
    /// about 1.2 million reads in that class and none at normal priority. The next switch takes the
    /// kept link away, as it takes away one a crash left.
    ///
    /// A single read can still outlast that: one that is taken off its processor after it looked
    /// `current` up, and resumes after the next switch has taken away the link it looked up, finds
    /// no link (`EINVAL`) or no name (`ENOENT`) though `current` was a link at every moment. With
    /// twelve readers in the background scheduling class, 65 and 47 reads failed that way in about
    /// 3.2 million each, and none in about 3.6 and 3.8 million when the next switch left the link
    /// alone. [`Store::current`] reads again. A file system that cannot exchange names gets the
    /// rename, as it did before.
    #[cfg(target_os = "macos")]
    fn put_in_place_of_current(&self, temporary: &Path) -> std::io::Result<()> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;

        match renameat_with(
            CWD,
            temporary,
            CWD,
            self.current_link(),
            RenameFlags::EXCHANGE,
        ) {
            Ok(()) => Ok(()),
            Err(Errno::NOENT | Errno::NOTSUP) => std::fs::rename(temporary, self.current_link()),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether a running process holds `release`.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when its manifest cannot be opened or locked for any reason
    /// but a holder.
    pub fn held(&self, release: &ReleaseName) -> Result<bool> {
        let path = self.manifest(release);
        let file =
            open_regular_file(&path).map_err(|error| InstallError::io("open", &path, error))?;
        probe_is_free(&file)
            .map(|free| !free)
            .map_err(|error| InstallError::io("lock", &path, error))
    }

    /// Holds `release` for a program that is about to start from it, without waiting.
    ///
    /// The hold is the one a program of the release takes for itself, so an update that retires
    /// releases leaves this one while the pin lives, and it passes to the program the pin is handed
    /// to ([`Pin::exec`]) before that program takes its own. A release that is gone, or that an
    /// update is removing or replacing, is not pinned: the caller goes on without it, and never
    /// waits for it.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the manifest cannot be opened or locked for any reason
    /// but a holder or a missing file, and [`InstallError::Manifest`] for a manifest this build does
    /// not read.
    pub fn pin(&self, release: &ReleaseName) -> Result<Option<Pin>> {
        let path = self.manifest(release);
        let file = match open_regular_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(InstallError::io("open", &path, error)),
        };
        match hold_opened_within(file, path, release, Duration::ZERO) {
            Ok((file, manifest)) => Ok(Some(Pin {
                hold: Hold { file },
                manifest,
            })),
            Err(InstallError::Replaced { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Removes a release no running process holds, and says whether it did. Whatever else is at
    /// the release's name, a link or a file, is removed as a name only.
    ///
    /// The release's manifest is locked exclusively, which fails while any process holds the
    /// release, and the release is renamed into `trash/` while that lock is held: from then on no
    /// process can take a hold on it, because a hold checks that `versions/<release>/release.json`
    /// is the file it locked. Only then is anything deleted.
    ///
    /// `_held` is the update lock: releases are removed by one update at a time.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the release cannot be locked, moved or deleted.
    pub fn retire(&self, release: &ReleaseName, _held: &StoreLock) -> Result<bool> {
        let directory = self.release_directory(release);
        // A release is a directory. Anything else under its name, a link above all, is not one:
        // the name is taken away and whatever it pointed at is left as it was, never followed.
        let about = std::fs::symlink_metadata(&directory)
            .map_err(|error| InstallError::io("read", &directory, error))?;
        if !about.file_type().is_dir() {
            std::fs::remove_file(&directory)
                .map_err(|error| InstallError::io("remove", &directory, error))?;
            sync_directory(&self.versions())?;
            return Ok(true);
        }
        let path = self.manifest(release);
        let file =
            open_regular_file(&path).map_err(|error| InstallError::io("open", &path, error))?;
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(false),
            Err(error) => {
                return Err(InstallError::io("lock", &path, std::io::Error::from(error)));
            }
        }
        let locked = Locked(file);
        #[cfg(test)]
        {
            AFTER_REMOVAL_LOCK.with(|hook| {
                if let Some(run) = hook.borrow_mut().as_mut() {
                    run(&locked.0);
                }
            });
        }
        crate::paths::create_private_directory(&self.trash()).map_err(|error| {
            InstallError::io(
                "create the store directory",
                self.trash(),
                std::io::Error::other(error),
            )
        })?;
        let removed = self
            .trash()
            .join(format!("{release}-{}", crate::new_uuid()));
        // A release is installed read-only, and on some systems a directory moves to another
        // parent only while its own entries can be written.
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                &directory,
                std::fs::Permissions::from_mode(crate::paths::OWNER_ONLY_DIRECTORY_MODE),
            )
            .map_err(|error| InstallError::io("open to removal", &directory, error))?;
        }
        std::fs::rename(&directory, &removed)
            .map_err(|error| InstallError::io("move", &directory, error))?;
        sync_directory(&self.versions())?;
        drop(locked);
        remove_tree(&removed)?;
        Ok(true)
    }
}

impl Store {
    /// Records the runtime and state roots a control daemon of this store serves, so an update
    /// finds every environment this store's daemons have run.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the record cannot be written.
    pub fn record_roots(&self, runtime_root: &Path, state_root: &Path) -> Result<()> {
        let state = path_bytes(state_root)?;
        let mut contents = path_bytes(runtime_root)?.into_owned();
        contents.push(0);
        contents.extend_from_slice(&state);
        self.write_record(&state, &contents, ROOT_RECORD)
    }

    /// Every pair of roots a control daemon of this store has served, in record order.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the records cannot be read.
    pub fn recorded_roots(&self) -> Result<Vec<RecordedRoots>> {
        self.read_roots(ROOT_RECORD, false)
    }

    /// Every pair of roots a command of this store has registered, in record order. A command's
    /// record never replaces a control daemon's, whose runtime root is the one its clients reach it
    /// at.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the records cannot be read.
    pub fn registered_roots(&self) -> Result<Vec<RecordedRoots>> {
        self.read_roots(REGISTERED_RECORD, true)
    }

    /// The pairs of roots the records of `extension` hold. A record that names none is skipped, as a
    /// control daemon's always has been, unless `strict`: a command's registration that names no
    /// roots hides a root an update must look at, and is an error that names the record.
    fn read_roots(&self, extension: &str, strict: bool) -> Result<Vec<RecordedRoots>> {
        let mut recorded = Vec::new();
        for (path, contents) in self.read_records(extension)? {
            let Some(split) = contents.iter().position(|byte| *byte == 0) else {
                if strict {
                    return Err(InstallError::io(
                        "read",
                        &path,
                        std::io::Error::other("it names no runtime root and state root"),
                    ));
                }
                continue;
            };
            let (runtime_root, state_root) = (
                bytes_path(&contents[..split]),
                bytes_path(&contents[split + 1..]),
            );
            if strict {
                for (name, root) in [("runtime root", &runtime_root), ("state root", &state_root)] {
                    if let Some(why) = unusable_path(root) {
                        return Err(InstallError::io(
                            "read",
                            &path,
                            std::io::Error::other(format!("its {name} {why}")),
                        ));
                    }
                }
            }
            recorded.push(RecordedRoots {
                runtime_root,
                state_root,
                record: path,
            });
        }
        Ok(recorded)
    }

    /// Every configuration document a control daemon or a command of this store has recorded
    /// reading or writing, in record order.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the records cannot be read.
    pub fn recorded_documents(&self) -> Result<Vec<RecordedDocument>> {
        let mut recorded = Vec::new();
        for (path, contents) in self.read_records(DOCUMENT_RECORD)? {
            // A record of a document that names no environment and path hides a document an update
            // must look at: it is an error that names the record.
            let malformed =
                |why: &'static str| InstallError::io("read", &path, std::io::Error::other(why));
            let Some(split) = contents.iter().position(|byte| *byte == 0) else {
                return Err(malformed("it names no environment and path"));
            };
            let Ok(environment) = String::from_utf8_lossy(&contents[..split]).parse() else {
                return Err(malformed("it names no environment"));
            };
            let document = bytes_path(&contents[split + 1..]);
            if let Some(why) = unusable_path(&document) {
                return Err(InstallError::io(
                    "read",
                    &path,
                    std::io::Error::other(format!("its document path {why}")),
                ));
            }
            recorded.push(RecordedDocument {
                environment,
                path: document,
                record: path,
            });
        }
        Ok(recorded)
    }

    /// Records that a configuration document of `environment` is at `path` (made absolute), so an
    /// update checks it wherever its variables put it. One record for each path.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the record cannot be written.
    pub fn record_document(
        &self,
        environment: kr_protocol::ids::EnvironmentId,
        path: &Path,
    ) -> Result<()> {
        let path =
            std::path::absolute(path).map_err(|error| InstallError::io("resolve", path, error))?;
        let mut contents = environment.to_string().into_bytes();
        contents.push(0);
        contents.extend_from_slice(&path_bytes(&path)?);
        self.write_record(&contents, &contents, DOCUMENT_RECORD)
    }

    /// Registers what a command works in: its roots, and the configuration document it writes.
    fn register(&self, writing: &Writing) -> Result<()> {
        let state = path_bytes(&writing.state_root)?;
        let mut contents = path_bytes(&writing.runtime_root)?.into_owned();
        contents.push(0);
        contents.extend_from_slice(&state);
        self.write_record(&state, &contents, REGISTERED_RECORD)?;
        if let Some((environment, path)) = &writing.document {
            self.record_document(*environment, path)?;
        }
        Ok(())
    }

    /// Writes `contents` as the record of `extension` that `named` names: the first sixteen bytes of
    /// its digest, in hexadecimal.
    fn write_record(&self, named: &[u8], contents: &[u8], extension: &str) -> Result<()> {
        let roots = self.roots();
        crate::paths::create_private_directory(&roots).map_err(|error| {
            InstallError::io(
                "create the store directory",
                &roots,
                std::io::Error::other(error),
            )
        })?;
        let digest = kr_cbor::sha256(named);
        let name: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = roots.join(format!("{name}.{extension}"));
        crate::paths::write_owner_only_file(&path, contents)
            .map_err(|error| InstallError::io("write", &path, std::io::Error::other(error)))
    }

    /// The records of `extension` in `roots/`, with what each holds, in the order of their names.
    fn read_records(&self, extension: &str) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let roots = self.roots();
        let entries = match std::fs::read_dir(&roots) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(InstallError::io("read", &roots, error)),
        };
        let mut records = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| InstallError::io("read", &roots, error))?;
            let path = entry.path();
            if path.extension() != Some(OsStr::new(extension)) {
                continue;
            }
            let Some(contents) = crate::paths::read_owner_only_file(&path, 64 * 1024)
                .map_err(|error| InstallError::io("read", &path, std::io::Error::other(error)))?
            else {
                continue;
            };
            records.push((path, contents));
        }
        records.sort_by(|one, other| one.0.cmp(&other.0));
        Ok(records)
    }
}

/// The bytes a record holds for a path: the path's own bytes on Unix, and its text in UTF-8 on
/// Windows, where a path that is not valid Unicode cannot be recorded in a form that reads back.
#[cfg(unix)]
fn path_bytes(path: &Path) -> Result<std::borrow::Cow<'_, [u8]>> {
    use std::os::unix::ffi::OsStrExt as _;

    Ok(std::borrow::Cow::Borrowed(path.as_os_str().as_bytes()))
}

/// The bytes a record holds for a path: the path's own bytes on Unix, and its text in UTF-8 on
/// Windows, where a path that is not valid Unicode cannot be recorded in a form that reads back.
#[cfg(windows)]
fn path_bytes(path: &Path) -> Result<std::borrow::Cow<'_, [u8]>> {
    path.to_str()
        .map(|text| std::borrow::Cow::Borrowed(text.as_bytes()))
        .ok_or_else(|| {
            InstallError::io(
                "record",
                path,
                std::io::Error::other(
                    "it is not valid Unicode, so a record of it would not read back",
                ),
            )
        })
}

/// The path a record holds.
#[cfg(unix)]
fn bytes_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;

    PathBuf::from(OsStr::from_bytes(bytes))
}

/// The path a record holds.
#[cfg(windows)]
fn bytes_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Why a path a record holds cannot be looked at, or `None` when it can: a record names where a
/// command worked, and an empty or relative path names nowhere an update can look.
fn unusable_path(path: &Path) -> Option<&'static str> {
    if path.as_os_str().is_empty() {
        Some("is empty")
    } else if path_bytes(path).is_ok_and(|bytes| bytes.contains(&0)) {
        Some("holds a byte no path holds")
    } else if !path.is_absolute() {
        Some("is not an absolute path")
    } else {
        None
    }
}

/// The extension of the record of the roots a control daemon served.
const ROOT_RECORD: &str = "root";

/// The extension of the record of the roots a command worked in.
const REGISTERED_RECORD: &str = "registered";

/// The extension of the record of a configuration document.
const DOCUMENT_RECORD: &str = "document";

/// What a command works in, which it registers with the store before it writes a record
/// (`Store::hold_writers`, on a Unix host).
#[derive(Clone, Debug)]
pub struct Writing {
    /// The runtime root the command works in.
    pub runtime_root: PathBuf,
    /// The state root the command works in.
    pub state_root: PathBuf,
    /// The environment whose configuration document the command writes, and the document's
    /// absolute path.
    pub document: Option<(kr_protocol::ids::EnvironmentId, PathBuf)>,
}

impl Writing {
    /// A command that works in these roots.
    #[must_use]
    pub fn in_roots(runtime_root: impl Into<PathBuf>, state_root: impl Into<PathBuf>) -> Self {
        Self {
            runtime_root: runtime_root.into(),
            state_root: state_root.into(),
            document: None,
        }
    }

    /// A command that also writes the configuration document of `environment` at `path`.
    #[must_use]
    pub fn with_document(
        mut self,
        environment: kr_protocol::ids::EnvironmentId,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.document = Some((environment, path.into()));
        self
    }
}

/// The roots one control daemon of a store served.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRoots {
    /// The runtime root.
    pub runtime_root: PathBuf,
    /// The state root.
    pub state_root: PathBuf,
    /// The record that says so.
    pub record: PathBuf,
}

/// A configuration document a control daemon or a command of a store has recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedDocument {
    /// The environment the document belongs to.
    pub environment: kr_protocol::ids::EnvironmentId,
    /// Where it is, as an absolute path.
    pub path: PathBuf,
    /// The record that says so.
    pub record: PathBuf,
}

/// How many times [`Store::current`] reads the link before it believes that it is not one. `current`
/// is a link at every moment of a switch, but one read of it can still meet a link that is gone:
/// on macOS, a read that was taken off its processor after it looked the link up, and that resumes
/// after the next switch has taken that link away (the one the previous switch swapped out),
/// answers that the name is not there, or on Unix that it is no link. A read that starts from the
/// name again looked up the link that is there; a second read in a row meets the same fate only if
/// it too is held up for as long as a switch takes, and the count keeps a `current` that really is
/// no link from being read for ever.
const CURRENT_READ_ATTEMPTS: usize = 3;

/// How many times [`Store::hold_current`] reads `current` again for a release that was removed
/// before it could be held. A release goes only once it is not current, so a second read finds
/// another; the count only keeps a store whose current release cannot be held from being read for
/// ever.
const HOLD_CURRENT_ATTEMPTS: usize = 3;

/// The release `current` named when it was read, held for as long as this value lives.
///
/// The paths it gives have no link in them: see [`Store::hold_current`].
#[derive(Debug)]
pub struct CurrentRelease {
    store: Store,
    release: ReleaseName,
    hold: Hold,
}

impl CurrentRelease {
    /// The release `current` named.
    #[must_use]
    pub const fn release(&self) -> &ReleaseName {
        &self.release
    }

    /// The release's own copy of a program.
    #[must_use]
    pub fn program(&self, program: Program) -> PathBuf {
        self.store.release_program(&self.release, program)
    }

    /// The release's qualified shell packages.
    #[must_use]
    pub fn shells(&self) -> PathBuf {
        self.store.release_directory(&self.release).join("shells")
    }

    /// The hold, to hand to the program that takes this process's place (`Hold::exec`).
    #[must_use]
    pub fn into_hold(self) -> Hold {
        self.hold
    }
}

/// A shared hold on a release of a store: its manifest, opened and locked.
///
/// Where a process replaces itself the hold is passed on to the program that takes over; on
/// Windows it is kept open until the program has ended. Letting go of it lets the release go.
#[derive(Debug)]
pub struct Hold {
    #[cfg_attr(
        windows,
        expect(
            dead_code,
            reason = "held and never read: closing it lets the release go"
        )
    )]
    file: File,
}

impl Hold {
    /// Replaces this process with `command`, which starts holding the release already.
    ///
    /// The hold is on an open file, and the file is left open across the replacement, so the
    /// program that takes this process's place holds the release from its first instruction and
    /// still holds it while it takes a hold of its own. Returns only when the replacement failed,
    /// with the reason, and the hold ends with this value.
    #[cfg(unix)]
    pub fn exec(self, command: &mut std::process::Command) -> std::io::Error {
        use std::os::unix::process::CommandExt as _;

        if let Err(error) = rustix::io::fcntl_setfd(&self.file, rustix::io::FdFlags::empty()) {
            return std::io::Error::from(error);
        }
        command.exec()
    }
}

/// A shared hold on a release of a store, taken for a program that is about to start from it,
/// with the manifest that was read to take it.
#[derive(Debug)]
pub struct Pin {
    hold: Hold,
    manifest: ReleaseManifest,
}

impl Pin {
    /// The manifest of the release pinned.
    #[must_use]
    pub const fn manifest(&self) -> &ReleaseManifest {
        &self.manifest
    }

    /// Replaces this process with `command`, which starts holding the release already: see
    /// `Hold::exec`.
    #[cfg(unix)]
    pub fn exec(self, command: &mut std::process::Command) -> std::io::Error {
        self.hold.exec(command)
    }
}

/// A lock on one of a store's lock files, released when this is dropped.
#[derive(Debug)]
pub struct StoreLock {
    file: File,
    path: PathBuf,
}

impl StoreLock {
    fn open(path: &Path) -> Result<File> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        // A lock file is the owner's alone: by mode here, and on Windows by the list the store's
        // directory gives every file made in it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            options.mode(crate::paths::OWNER_ONLY_FILE_MODE);
        }
        options
            .open(path)
            .map_err(|error| InstallError::io("open the lock", path, error))
    }

    fn take(path: &Path, locking: Locking) -> Result<Self> {
        let file = Self::open(path)?;
        lock(&file, path, locking)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// Takes the lock shared, trying for up to `within`, and says `on_wait` once when the first try
    /// finds it held. `None` when it was held for the whole wait.
    fn take_shared_within(
        path: &Path,
        within: Duration,
        on_wait: &mut dyn FnMut(),
    ) -> Result<Option<Self>> {
        let file = Self::open(path)?;
        if !lock_within(&file, path, Locking::Shared, Duration::ZERO)? {
            on_wait();
            if !lock_within(&file, path, Locking::Shared, within)? {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            file,
            path: path.to_path_buf(),
        }))
    }

    fn try_take(path: &Path, locking: Locking) -> Result<Option<Self>> {
        let file = Self::open(path)?;
        match filelock::try_take(&file, locking) {
            Ok(true) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Ok(false) => Ok(None),
            Err(error) => Err(InstallError::io("lock", path, error)),
        }
    }
}

impl StoreLock {
    /// The lock file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        // The lock belongs to the open file. A process started while it was held may still hold a
        // descriptor onto that file until its own program takes over, so the lock is let go of
        // here rather than left to the close.
        let _ = filelock::release(&self.file);
    }
}

/// The install lock held exclusively: no control daemon of this store starts, and no command
/// registers what it works in, while it is held. An update takes it before it stops anything and
/// holds it until it has switched, and [`Store::switch`] asks for it by type.
#[derive(Debug)]
pub struct ExclusiveInstall(StoreLock);

/// The writers' lock held exclusively: no command writes a stored record of this store while it is
/// held. An update takes it before it checks the stores and holds it until it has switched.
#[derive(Debug)]
pub struct ExclusiveWriters(StoreLock);

/// A record a command writes, by the name a release's manifest lists it under and the version this
/// build writes it at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
    /// The store's name in a manifest's list of stores.
    pub store: &'static str,
    /// The version this build writes.
    pub version: u32,
}

impl Written {
    /// The record `store`, written at the `version` its crate states.
    ///
    /// # Panics
    ///
    /// Panics, at compile time where it is used for a constant, when `version` is not a small number.
    #[must_use]
    pub const fn new(store: &'static str, version: u64) -> Self {
        assert!(version <= u32::MAX as u64, "a version is a small number");
        Self {
            store,
            version: version as u32,
        }
    }
}

/// Why a command may not write a stored record now.
#[derive(Debug, thiserror::Error)]
pub enum WriteRefused {
    /// An update of this host held the writers' lock for the whole wait.
    #[error("an update of this host is switching releases")]
    Switching,
    /// The lock could not be used, or the release `current` names could not be read.
    #[error("{0}")]
    Store(#[source] InstallError),
    /// This process could not establish the release it runs.
    #[error("{0}")]
    Process(&'static InstallError),
    /// The release `current` names lists the record at a version this program does not write.
    #[error(
        "{store} is listed at version {reads} by the current release {current}, and this program \
         writes version {writes}"
    )]
    NotWhatCurrentReads {
        /// The store.
        store: &'static str,
        /// The version this program writes.
        writes: u32,
        /// The version the current release lists.
        reads: u32,
        /// The release `current` names.
        current: ReleaseName,
        /// The release this program is of, where it is one of the store.
        own: Option<ReleaseName>,
    },
    /// A permit given for one record was used for another.
    #[error("a permit for {permitted} was used to write {record}")]
    WrongRecord {
        /// The record the permit is for.
        permitted: &'static str,
        /// The record being written.
        record: &'static str,
    },
}

/// What a command that writes a stored record holds while it writes: the writers' lock, shared, and
/// the manifest of the release `current` names, which cannot change while the lock is held.
#[derive(Debug)]
pub struct Writers {
    shared: Option<Shared>,
}

#[derive(Debug)]
struct Shared {
    _lock: StoreLock,
    current: ReleaseName,
    own: Option<ReleaseName>,
    manifest: ReleaseManifest,
}

impl Writers {
    /// What a program that runs outside any store holds: nothing, and every record is permitted.
    ///
    /// A `kr` outside a store takes no store's lock, whichever state root it writes to. Remove this
    /// once a state root names the store that serves it and a program outside a store takes that
    /// store's lock or refuses to write.
    #[must_use]
    pub(crate) const fn outside_a_store() -> Self {
        Self { shared: None }
    }

    /// Permits the write of `record`, when the release `current` names does not list it at another
    /// version than this program writes it at.
    ///
    /// # Errors
    ///
    /// Returns [`WriteRefused::NotWhatCurrentReads`] when it does.
    pub fn permit(&self, record: &Written) -> std::result::Result<Permit<'_>, WriteRefused> {
        if let Some(shared) = &self.shared
            && let Some(listed) = shared
                .manifest
                .stores
                .iter()
                .find(|listed| listed.store == record.store)
            && listed.version != record.version
        {
            return Err(WriteRefused::NotWhatCurrentReads {
                store: record.store,
                writes: record.version,
                reads: listed.version,
                current: shared.current.clone(),
                own: shared.own.clone(),
            });
        }
        Ok(Permit {
            writers: std::marker::PhantomData,
            record: *record,
        })
    }
}

/// Proof that one record may be written, valid for as long as the [`Writers`] it came from.
#[derive(Debug)]
pub struct Permit<'a> {
    writers: std::marker::PhantomData<&'a Writers>,
    record: Written,
}

impl Permit<'_> {
    /// Checks that this permit is for `record`, which a writer does before it writes.
    ///
    /// # Errors
    ///
    /// Returns [`WriteRefused::WrongRecord`] when it is for another.
    pub fn require(&self, record: &Written) -> std::result::Result<(), WriteRefused> {
        if self.record == *record {
            Ok(())
        } else {
            Err(WriteRefused::WrongRecord {
                permitted: self.record.store,
                record: record.store,
            })
        }
    }
}

/// Registers what a command works in with this process's store and holds the writers' lock of that
/// store, for a command that writes a stored record, and reads the manifest of the release
/// `current` names under it. A process outside a store holds nothing, registers nothing, and every
/// record is permitted.
///
/// `on_wait` runs once when an update holds a lock and the wait begins; it waits for up to
/// [`WRITERS_WAIT_SECONDS`].
///
/// # Errors
///
/// Returns what [`Store::hold_writers`] returns, and [`WriteRefused::Process`] when this process
/// could not establish the release it runs.
pub fn hold_writers(
    writing: &Writing,
    on_wait: &mut dyn FnMut(),
) -> std::result::Result<Writers, WriteRefused> {
    match this_process() {
        Err(error) => Err(WriteRefused::Process(error)),
        Ok(Running::Loose { .. }) => Ok(Writers::outside_a_store()),
        Ok(Running::Installed(installed)) => installed.store.hold_writers(
            Some(&installed.release),
            writing,
            Duration::from_secs(WRITERS_WAIT_SECONDS),
            on_wait,
        ),
    }
}

#[cfg(windows)]
impl Store {
    /// Makes `release` current: a `current` that is a junction is pointed at the release in place,
    /// in one step, and flushed. Where nothing is named `current`, as in a first install, or what
    /// is there is not a junction, a new junction is renamed over the name in one step instead, and
    /// the store's directory is flushed so the rename survives a crash. Nothing else changes, and a
    /// name that something else took meanwhile is left as it is.
    ///
    /// Where `current` is the junction this store made, a program that reads the link or walks a
    /// path through it meanwhile finds the old release or the new one whole: the junction is not
    /// replaced while it is there, so no reader can meet it half gone. A rename over it would replace the junction, and a reader whose open met the old
    /// one on its way out would be answered with access denied. A junction that this account cannot
    /// open to change is an error, and is not replaced by a rename.
    ///
    /// `update` is the update lock, so what `current` names stays what an install or an update
    /// found it to be for as long as that holds it. `install` is the install lock, taken
    /// exclusively: nothing starts a control daemon of this store while `current` changes.
    /// `writers` is the writers' lock, taken exclusively: no command writes a stored record
    /// meanwhile, and the next one to do so is judged by the release this makes current.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the junction cannot be made, pointed, renamed or flushed, and
    /// [`InstallError::Replaced`] when the release is not in this store, the store is not on an
    /// NTFS volume, or `current` was replaced by something else while it was pointed at the release.
    pub fn switch(
        &self,
        release: &ReleaseName,
        update: &StoreLock,
        install: &ExclusiveInstall,
        writers: &ExclusiveWriters,
    ) -> Result<()> {
        debug_assert_eq!(update.path, self.root.join("update.lock"));
        debug_assert_eq!(install.0.path, self.root.join("install.lock"));
        debug_assert_eq!(writers.0.path, self.root.join(WRITERS_LOCK));
        if !self.manifest(release).is_file() {
            return Err(InstallError::Replaced {
                path: self.release_directory(release),
                reason: "is not a release of this store",
            });
        }
        self.require_ntfs()?;
        // A junction a crash left beside `current` is of no use to anyone, and is taken away.
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(&format!(".{CURRENT}-")))
                {
                    let _ = std::fs::remove_dir(entry.path());
                }
            }
        }
        let target = std::path::absolute(self.release_directory(release))
            .map_err(|error| InstallError::io("resolve", self.release_directory(release), error))?;
        match windows::point_junction(&self.current_link(), &target)
            .map_err(|error| InstallError::io("point the link", self.current_link(), error))?
        {
            windows::Pointed::Done => return Ok(()),
            windows::Pointed::Moved => {
                return Err(InstallError::Replaced {
                    path: self.current_link(),
                    reason: "no longer names the junction that the switch pointed at the release",
                });
            }
            windows::Pointed::NotAJunction => {}
        }
        let temporary = self.root.join(format!(".{CURRENT}-{}", crate::new_uuid()));
        windows::create_junction(&temporary, &target)
            .map_err(|error| InstallError::io("make the link", &temporary, error))?;
        if let Err(error) = windows::replace_directory(&temporary, &self.current_link()) {
            let _ = std::fs::remove_dir(&temporary);
            return Err(InstallError::io("rename", self.current_link(), error));
        }
        sync_directory(&self.root)
    }

    /// Whether a running process holds `release`.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when its manifest cannot be opened for any reason but a
    /// holder.
    pub fn held(&self, release: &ReleaseName) -> Result<bool> {
        let path = self.manifest(release);
        windows::is_held(&path).map_err(|error| InstallError::io("open", &path, error))
    }

    /// Holds `release` for a program that is about to start from it, without waiting.
    ///
    /// The hold is the one a program of the release takes for itself, so an update that retires
    /// releases leaves this one while the pin lives. A release that is gone, or that an update is
    /// removing or replacing, is not pinned: the caller goes on without it, and never waits for it.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the manifest cannot be opened for any reason but a holder
    /// or a missing file, and [`InstallError::Manifest`] for a manifest this build does not read.
    pub fn pin(&self, release: &ReleaseName) -> Result<Option<Pin>> {
        match hold_within(self, release, Duration::ZERO) {
            Ok((file, manifest)) => Ok(Some(Pin {
                hold: Hold { file },
                manifest,
            })),
            Err(InstallError::Replaced { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Removes a release no running process holds, and says whether it did. Whatever else is at
    /// the release's name, a link or a file, is removed as a name only.
    ///
    /// A release nothing holds is renamed into `trash/` in one step. The rename is refused while
    /// any handle on a file inside the release allows no delete, which every hold does, so a hold
    /// taken after the check that nothing holds the release keeps the release where it is, and a
    /// program that opens the manifest after the rename finds no release. Only then is anything
    /// deleted. A program running from the release, or one whose working directory is inside it,
    /// holds no manifest: the rename is refused while the second is there, and the first, which the
    /// system lets be renamed, is a program the delete cannot finish removing, so the release stays
    /// in `trash/` until a later sweep.
    ///
    /// `_held` is the update lock: releases are removed by one update at a time.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the release cannot be moved or deleted for any reason but
    /// a program that has it open.
    pub fn retire(&self, release: &ReleaseName, _held: &StoreLock) -> Result<bool> {
        let directory = self.release_directory(release);
        // A release is a directory. Anything else under its name, a link above all, is not one:
        // the name is taken away and whatever it pointed at is left as it was, never followed.
        let about = std::fs::symlink_metadata(&directory)
            .map_err(|error| InstallError::io("read", &directory, error))?;
        if !about.file_type().is_dir() {
            std::fs::remove_dir(&directory)
                .or_else(|_| std::fs::remove_file(&directory))
                .map_err(|error| InstallError::io("remove", &directory, error))?;
            sync_directory(&self.versions())?;
            return Ok(true);
        }
        if self.held(release)? {
            return Ok(false);
        }
        crate::paths::create_private_directory(&self.trash()).map_err(|error| {
            InstallError::io(
                "create the store directory",
                self.trash(),
                std::io::Error::other(error),
            )
        })?;
        // The trash is opened once, as a plain directory and without following a link, and the
        // release is moved into it and removed from it through that handle.
        windows::at(windows::Moment::TrashChecked, &self.trash());
        let trash = windows::Trash::open(&self.trash())
            .map_err(|error| InstallError::io("open", self.trash(), error))?;
        let name = std::ffi::OsString::from(format!("{release}-{}", crate::new_uuid()));
        match trash.take(&directory, &name) {
            Ok(()) => {}
            Err(error) if windows::is_in_use(&error) => return Ok(false),
            Err(error) => return Err(InstallError::io("move", &directory, error)),
        }
        sync_directory(&self.versions())?;
        // What a running program keeps from being deleted stays in the trash for the next sweep.
        match trash.remove(&name) {
            Err(source) if !windows::is_in_use(&source) => {
                Err(InstallError::io("remove", self.trash().join(&name), source))
            }
            _ => Ok(true),
        }
    }

    /// Deletes what earlier removals left in `trash/` because a program was running from it, and
    /// leaves what still is.
    ///
    /// `_held` is the update lock.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Io`] when the directory cannot be read, and the first refusal that no
    /// running program caused, after everything else that could be deleted was.
    pub fn sweep_trash(&self, _held: &StoreLock) -> Result<()> {
        let path = self.trash();
        // Opened once, as a plain directory and without following a link: a junction in its place
        // is refused, and what it names is never listed.
        let trash = match windows::Trash::open(&path) {
            Ok(trash) => trash,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(InstallError::io("open", &path, error)),
        };
        trash
            .sweep()
            .map_err(|source| InstallError::io("remove", path, source))
    }
}

#[cfg(windows)]
impl Hold {
    /// Runs `command`, which is a program of the held release, with the release held until the
    /// program ends, and ends this process with its exit code. Returns only when the program could
    /// not be started, with the reason.
    ///
    /// Windows has no call that replaces a process by another, so this process stays and waits,
    /// and Ctrl+C and Ctrl+Break reach the program and not this process, which has nothing to do
    /// with them. The release is held until the program has a hold of its own, as where a process
    /// replaces itself; and if this process is ended first, the program that is
    /// left takes its own hold on starting and is refused when the release has been removed.
    pub fn run(self, command: &mut std::process::Command) -> std::io::Error {
        let ended = windows::while_interrupts_go_to_the_child(|| -> std::io::Result<i32> {
            let mut program = command.spawn()?;
            Ok(program.wait()?.code().unwrap_or(1))
        });
        match ended {
            Ok(code) => {
                drop(self);
                std::process::exit(code)
            }
            Err(error) => error,
        }
    }
}

#[cfg(windows)]
impl Pin {
    /// Runs `command` with the release held until the program has ended: see `Hold::run`.
    pub fn run(self, command: &mut std::process::Command) -> std::io::Error {
        self.hold.run(command)
    }
}

/// Reads the link at `link`, and reads it again, `CURRENT_READ_ATTEMPTS` times in all, when the answer
/// is that the name is not there or, on Unix, that it is no link. Any other answer, and the last of
/// these, is returned as it came.
fn read_link_again_if_gone(link: &Path) -> std::io::Result<PathBuf> {
    let mut attempt = 1;
    loop {
        match std::fs::read_link(link) {
            Err(error)
                if attempt < CURRENT_READ_ATTEMPTS
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                    ) =>
            {
                attempt += 1;
                std::thread::yield_now();
            }
            read => return read,
        }
    }
}

/// Flushes a directory, so a name just added to it or taken out of it survives a crash.
#[cfg(unix)]
fn sync_directory(directory: &Path) -> Result<()> {
    File::open(directory)
        .and_then(|opened| opened.sync_all())
        .map_err(|error| InstallError::io("flush", directory, error))
}

/// Flushes a directory, so a name just added to it or taken out of it survives a crash.
#[cfg(windows)]
fn sync_directory(directory: &Path) -> Result<()> {
    kr_flush::flush_directory(directory, kr_flush::NameKind::Directory)
        .map_err(|error| InstallError::io("flush", directory, error))
}

/// Deletes the sealed tree at `directory`, whether it is a release moved out of `versions/` or
/// one that was staged: its directories are given back to their owner first, since a release is
/// sealed.
///
/// Only directories are changed. A file is deleted by name and never touched by its path, because a
/// hard link to a file outside the release would carry the change there. On Windows a file whose
/// list the seal made is the one exception, since the seal denies its owner the right to change the
/// attributes that deleting a read-only file asks for: it is given back to its owner first, and a
/// link is taken away as a name whatever it leads to.
///
/// # Errors
///
/// Returns the failure to change a directory or to delete. On Windows an error that carries the
/// system's code for a file in use (access denied or a sharing violation) says a program holds
/// something of the tree, which is then left as it was; every other refusal comes without it.
pub fn remove_sealed_tree(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    fn open_to_removal(directory: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(
            directory,
            std::fs::Permissions::from_mode(crate::paths::OWNER_ONLY_DIRECTORY_MODE),
        )?;
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                open_to_removal(&entry.path())?;
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    {
        open_to_removal(directory).and_then(|()| std::fs::remove_dir_all(directory))
    }
    #[cfg(windows)]
    {
        windows::remove_tree(directory)
    }
}

/// Deletes a release that was moved out of `versions/`.
#[cfg(unix)]
fn remove_tree(directory: &Path) -> Result<()> {
    remove_sealed_tree(directory).map_err(|error| InstallError::io("remove", directory, error))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use kr_protocol::hello::PackageVersion;
    use kr_protocol::update::{
        CommitId, CompatibilityLevel, FloorSystem, FloorVersion, ManifestKind, OsFloor, Recording,
        ReleaseStore, StoreScope,
    };

    /// A store of this test's own, removed with it.
    struct TestStore {
        store: Store,
        _root: TempRoot,
    }

    struct TempRoot(PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = remove_tree(&self.0);
        }
    }

    /// A variable that is empty or is not an absolute path is one that is not set: the store is
    /// where it is with the variable absent, and an absolute path gives its own place. Windows has
    /// the one variable, macOS and Linux the home directory, and Linux also the data directory.
    #[test]
    fn a_store_root_variable_that_is_empty_or_relative_is_not_set() {
        let store_in = |variables: &[(&str, &Path)]| {
            Store::default_root_from(|name| {
                variables
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| value.as_os_str().to_owned())
            })
        };
        let given = Path::new(if cfg!(windows) {
            r"C:\kr-given"
        } else {
            "/kr-given"
        });
        let data = given.join("data");
        let no_directory = ["", "kalareach-test", "./x", ".."].map(Path::new);
        if cfg!(windows) {
            assert_eq!(store_in(&[]), None);
            for value in no_directory {
                assert_eq!(store_in(&[("LOCALAPPDATA", value)]), None, "{value:?}");
            }
            assert_eq!(
                store_in(&[("LOCALAPPDATA", given)]),
                Some(given.join("KalaReach").join("host"))
            );
            return;
        }
        let below_home = if cfg!(target_os = "macos") {
            given
                .join("Library")
                .join("Application Support")
                .join("KalaReach")
                .join("host")
        } else {
            given
                .join(".local")
                .join("share")
                .join("kalareach")
                .join("host")
        };
        assert_eq!(store_in(&[]), None);
        for value in no_directory {
            assert_eq!(store_in(&[("HOME", value)]), None, "{value:?}");
        }
        assert_eq!(store_in(&[("HOME", given)]), Some(below_home.clone()));
        if !cfg!(target_os = "macos") {
            for value in no_directory {
                assert_eq!(
                    store_in(&[("HOME", given), ("XDG_DATA_HOME", value)]),
                    Some(below_home.clone()),
                    "{value:?}"
                );
            }
            assert_eq!(
                store_in(&[("HOME", given), ("XDG_DATA_HOME", &data)]),
                Some(data.join("kalareach").join("host"))
            );
        }
    }

    fn test_store() -> TestStore {
        let root = std::env::temp_dir().join(format!("kr-store-{}", crate::new_uuid()));
        let store = Store::at(root.join("host"));
        store.create_directories().expect("the store's directories");
        crate::paths::write_owner_only_file(&store.record(), b"{}\n").expect("a record");
        TestStore {
            store,
            _root: TempRoot(root),
        }
    }

    /// The forwarder a package registers is the stable path of this installation's `kr-hook`, and
    /// only where the file is there: the one answer the daemon, the worker and a bridge's
    /// registration share.
    #[test]
    fn the_registered_forwarder_is_the_stable_path_where_the_file_exists() {
        let directory = std::env::temp_dir().join(format!("kr-forwarder-{}", crate::new_uuid()));
        std::fs::create_dir_all(&directory).expect("a directory");
        let running = Running::Loose {
            directory: directory.clone(),
        };
        assert_eq!(
            registered_forwarder_of(&running),
            None,
            "no file, no forwarder"
        );
        let path = directory.join(Program::Hook.file_name());
        std::fs::write(&path, b"forwarder").expect("the forwarder stands in");
        assert_eq!(registered_forwarder_of(&running), Some(path));
        let _ = remove_tree(&directory);
    }

    /// The hold on the current release waits for a lock it finds taken, however many tries that
    /// takes, and does not refuse the start as if the release were being removed: a probe of
    /// whether the release is held takes the manifest's lock exclusively for an instant, and so
    /// does the removal of a release that is not current. The case stands a lock in for it and lets
    /// go of it at the third wait. The hold that does not wait fails at the first.
    #[test]
    fn the_hold_on_the_current_release_waits_for_a_lock_it_finds_taken() {
        use std::cell::Cell;
        use std::rc::Rc;

        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        std::os::unix::fs::symlink(
            Path::new(VERSIONS).join(one.as_str()),
            test.store.current_link(),
        )
        .expect("current names the release");
        let probe = Rc::new(open_regular_file(&test.store.manifest(&one)).expect("the manifest"));
        assert!(
            filelock::try_take(&probe, Locking::Exclusive).expect("locks"),
            "nothing held the release"
        );
        let waits = Rc::new(Cell::new(0));
        let hook = {
            let (probe, waits) = (Rc::clone(&probe), Rc::clone(&waits));
            move || {
                waits.set(waits.get() + 1);
                if waits.get() == 3 {
                    filelock::release(&probe).expect("lets go");
                }
            }
        };
        BETWEEN_TRIES.with(|between| *between.borrow_mut() = Some(Box::new(hook)));
        let held = test.store.hold_current();
        BETWEEN_TRIES.with(|between| *between.borrow_mut() = None);

        let held = held
            .expect("the hold waits for the lock")
            .expect("a release is current");
        assert_eq!(held.release(), &one);
        assert_eq!(waits.get(), 3, "it waited for the lock until it was let go");
    }

    /// For a release of a store the forwarder is the path through `current`, which an update keeps
    /// pointing at the newest release, and not the release's own file; and none while `current`
    /// names no release.
    #[test]
    fn the_registered_forwarder_of_a_store_is_the_path_through_current() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let image = install(&test.store, &one);
        let running = Running::of_image(&image).expect("a release of the store");
        let own = test
            .store
            .release_directory(&one)
            .join("bin")
            .join(Program::Hook.file_name());
        std::fs::write(&own, b"forwarder").expect("the forwarder stands in");
        assert_eq!(
            registered_forwarder_of(&running),
            None,
            "no release is current, so the path an update keeps current names nothing"
        );
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let held = test
            .store
            .try_lock_install()
            .expect("locks")
            .expect("nothing starts a daemon");
        let writers = test
            .store
            .try_lock_writers()
            .expect("locks")
            .expect("no command is writing");
        test.store
            .switch(&one, &update, &held, &writers)
            .expect("switches");
        let through_current = test
            .store
            .root()
            .join("current/bin")
            .join(Program::Hook.file_name());
        assert_eq!(
            registered_forwarder_of(&running),
            Some(through_current.clone())
        );
        assert_ne!(registered_forwarder_of(&running), Some(own));

        // A `current` that no switch made, an absolute link to the same release: the file is there
        // through it, which is all the path walk asks, and it is not a link the store reads as
        // naming a release, so no release is asked and no forwarder is registered.
        std::fs::remove_file(test.store.current_link()).expect("current goes");
        std::os::unix::fs::symlink(
            test.store.release_directory(&one),
            test.store.current_link(),
        )
        .expect("an absolute link");
        assert!(
            through_current.is_file(),
            "the file is there through the link"
        );
        assert_eq!(registered_forwarder_of(&running), None);
    }

    fn release(name: &str) -> ReleaseName {
        ReleaseName::new(name).expect("a release name")
    }

    /// Makes a named pipe at `path`, which nothing writes to.
    fn make_pipe(path: &Path) {
        let made = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "a pipe is made at {}", path.display());
    }

    /// How long a test waits for a release to be let go of before it says what still holds it.
    ///
    /// A release is let go of when every descriptor of its hold is closed, and a program that another
    /// test starts at the moment the hold is dropped keeps a copy of the descriptor until its own
    /// program takes over. The wait ends when the release is free, so this is only the bound of a
    /// failure.
    const RELEASE_WAIT: Duration = Duration::from_secs(60);

    /// Asks `released` again until it answers yes, for as long as `within`, and on failure says which
    /// processes still have `manifest` open.
    fn wait_for_release(
        manifest: &Path,
        within: Duration,
        mut released: impl FnMut() -> bool,
    ) -> std::result::Result<(), String> {
        let deadline = Instant::now() + within;
        while !released() {
            if Instant::now() >= deadline {
                return Err(format!(
                    "{} is still held by: {}",
                    manifest.display(),
                    holders_of(manifest)
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Fails the test, saying what still holds the release, unless `released` answers yes within
    /// [`RELEASE_WAIT`].
    fn assert_released(manifest: &Path, what: &str, released: impl FnMut() -> bool) {
        if let Err(held) = wait_for_release(manifest, RELEASE_WAIT, released) {
            panic!("{what}: {held}");
        }
    }

    /// The processes that have `path` open, each by its number and its program's name.
    #[cfg(target_os = "linux")]
    fn holders_of(path: &Path) -> String {
        let Ok(path) = std::fs::canonicalize(path) else {
            return format!("{} is not there", path.display());
        };
        let mut holders = Vec::new();
        for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(number) = process
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let opens = std::fs::read_dir(process.path().join("fd"))
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| std::fs::read_link(entry.path()).is_ok_and(|to| to == path));
            if opens {
                let program = std::fs::read_to_string(process.path().join("comm"))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                holders.push(format!("process {number} ({program})"));
            }
        }
        if holders.is_empty() {
            "no process that can be seen".to_owned()
        } else {
            holders.join(", ")
        }
    }

    /// The processes that have `path` open, each by its number and its program's name.
    #[cfg(not(target_os = "linux"))]
    fn holders_of(path: &Path) -> String {
        match std::process::Command::new("/usr/sbin/lsof")
            .args(["-F", "pc", "--"])
            .arg(path)
            .output()
        {
            Ok(output) if output.status.success() => {
                let listing = String::from_utf8_lossy(&output.stdout);
                let mut holders = Vec::new();
                for line in listing.lines() {
                    if let Some(number) = line.strip_prefix('p') {
                        holders.push(format!("process {number}"));
                    } else if let (Some(name), Some(last)) =
                        (line.strip_prefix('c'), holders.last_mut())
                    {
                        last.push_str(&format!(" ({name})"));
                    }
                }
                holders.join(", ")
            }
            Ok(_) => "no process that can be seen".to_owned(),
            Err(error) => format!("lsof did not run: {error}"),
        }
    }

    fn manifest_of(release: &ReleaseName) -> String {
        let manifest = ReleaseManifest {
            kind: ManifestKind::Release,
            release: release.clone(),
            sequence: kr_protocol::scalars::U64::new(1),
            commit: CommitId::new("4254aa6e62e585478ff8dcff5518f23c7263f4ce").expect("a commit"),
            target: "aarch64-apple-darwin".to_owned(),
            os_floor: OsFloor {
                system: FloorSystem::Macos,
                version: FloorVersion {
                    major: 14,
                    minor: 0,
                },
            },
            protocol_version: PackageVersion::new(0, 48, 0),
            public_majors: vec![1],
            retained_levels: vec![CompatibilityLevel::of(PackageVersion::new(0, 48, 0))],
            shells: Vec::new(),
            agents: Vec::new(),
            dependencies: Some(kr_protocol::update::ReleaseDependencies {
                lock_sha256: kr_protocol::scalars::Digest256::from_bytes([0; 32]),
                pinned: Vec::new(),
                vectors: Vec::new(),
                prebuilt_archive: None,
            }),
            stores: vec![ReleaseStore {
                store: "registry".to_owned(),
                scope: StoreScope::Environment,
                path: "registry.sqlite".to_owned(),
                recording: Recording::SqliteTable {
                    table: "schema_version".to_owned(),
                },
                version: 7,
                migrates_from: 1,
                reads_through: None,
            }],
            files: Vec::new(),
        };
        serde_json::json!({ "signed": manifest, "signatures": [] }).to_string()
    }

    /// Puts a release in the store: a program under `bin/` and its manifest.
    fn install(store: &Store, name: &ReleaseName) -> PathBuf {
        let directory = store.release_directory(name);
        std::fs::create_dir_all(directory.join("bin")).expect("the release's bin");
        std::fs::write(store.manifest(name), manifest_of(name)).expect("the manifest");
        let program = directory.join("bin").join(Program::Kr.file_name());
        std::fs::write(&program, b"#!/bin/sh\n").expect("a program");
        program
    }

    /// A program under a store's `versions/<release>/bin/` is that release's, held, and names its
    /// own release's programs and the current ones apart; the same layout without a store record
    /// is a build outside a store.
    #[test]
    fn a_program_of_a_release_is_held_and_names_its_own_programs_and_the_current_ones() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let image = install(&test.store, &one);
        let running = Running::of_image(&image).expect("a release of the store");
        assert_eq!(running.release(), Some(&one));
        assert_eq!(running.store(), Some(&test.store));
        assert_eq!(
            running.own(Program::Worker),
            test.store
                .release_directory(&one)
                .join("bin")
                .join(Program::Worker.file_name())
        );
        assert_eq!(
            running.stable(Program::Controller),
            test.store
                .root()
                .join("current/bin")
                .join(Program::Controller.file_name())
        );
        assert_eq!(
            running.shells(),
            Some(test.store.release_directory(&one).join("shells"))
        );
        assert_eq!(running.stated_release("0.1.0"), one.as_str());
        assert!(
            test.store.held(&one).expect("asks"),
            "the program holds its release"
        );
        drop(running);
        assert_released(
            &test.store.manifest(&one),
            "the hold goes with the program",
            || !test.store.held(&one).expect("asks"),
        );

        // The control: the same layout with no store record is not a store.
        std::fs::remove_file(test.store.record()).expect("the record goes");
        let loose = Running::of_image(&image).expect("a build outside a store");
        assert_eq!(loose.release(), None);
        assert_eq!(
            loose.own(Program::Worker),
            image.with_file_name(Program::Worker.file_name())
        );
        assert_eq!(
            loose.stable(Program::Controller),
            image.with_file_name(Program::Controller.file_name())
        );
    }

    /// A held release is never removed; one nobody holds is, and it is moved out of `versions/`
    /// first.
    #[test]
    fn a_held_release_is_never_removed_and_one_nobody_holds_is() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let image = install(&test.store, &one);
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let running = Running::of_image(&image).expect("held");
        assert!(
            !test.store.retire(&one, &update).expect("asks"),
            "a held release stays"
        );
        assert!(test.store.manifest(&one).is_file());
        drop(running);
        assert_released(
            &test.store.manifest(&one),
            "the control: nobody holds it now, and it goes",
            || test.store.retire(&one, &update).expect("removes"),
        );
        assert!(!test.store.release_directory(&one).exists());
        assert_eq!(
            std::fs::read_dir(test.store.trash())
                .expect("the trash")
                .count(),
            0,
            "nothing of it is left in the trash"
        );
    }

    /// A program a test starts, ended and reaped when the test ends. It reads from a pipe this test
    /// holds the other end of, so it also ends when the test's process does, however that ends.
    struct Started(std::process::Child);

    impl Drop for Started {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A program started while a hold is open has a copy of its descriptor, and the release stays
    /// held for as long as that program keeps the copy, whether the holder drops the hold or its
    /// process ends; once the program has let go, the release goes.
    #[test]
    fn a_release_stays_held_while_a_program_started_with_its_hold_keeps_a_copy() {
        use std::process::Stdio;

        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let image = install(&test.store, &one);
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let running = Running::of_image(&image).expect("held");
        let Running::Installed(installed) = &running else {
            panic!("a release of the store");
        };
        let copy = installed
            ._hold
            .try_clone()
            .expect("the descriptor is copied");
        let program = Started(
            std::process::Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::from(copy))
                .stderr(Stdio::null())
                .spawn()
                .expect("the program starts"),
        );
        drop(running);

        assert!(
            test.store.held(&one).expect("asks"),
            "the program's copy holds the release"
        );
        assert!(
            !test.store.retire(&one, &update).expect("asks"),
            "a held release stays"
        );
        // The wait ends at its bound while the copy lives, and names the program that keeps it.
        let manifest = test.store.manifest(&one);
        let still = wait_for_release(&manifest, Duration::from_millis(100), || {
            test.store.retire(&one, &update).expect("asks")
        })
        .expect_err("the copy is still there");
        let (_, holders) = still.split_once("held by: ").expect("it names the holders");
        let number = program.0.id().to_string();
        assert!(
            holders
                .split(|character: char| !character.is_ascii_digit())
                .any(|word| word == number),
            "{still}"
        );
        assert!(manifest.is_file(), "nothing of the release was removed");

        drop(program);
        assert_released(
            &manifest,
            "the control: the program has let go, and the release goes",
            || test.store.retire(&one, &update).expect("removes"),
        );
        assert!(!test.store.release_directory(&one).exists());
    }

    /// Asking whether a release is held takes a lock to find out, and lets go of it at once: a
    /// program started at that moment keeps a copy of the descriptor, and the lock must not go with
    /// the copy, or a question would hold the release it asked about.
    #[test]
    fn asking_whether_a_release_is_held_leaves_nothing_held_though_the_descriptor_is_copied() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let path = test.store.manifest(&one);
        let asked = File::open(&path).expect("the question opens the manifest");
        let copy = asked.try_clone().expect("a program started now has a copy");

        assert!(probe_is_free(&asked).expect("asks"), "nothing holds it");
        drop(asked);
        let program = File::open(&path).expect("a program opens its manifest");
        assert!(
            rustix::fs::flock(&program, rustix::fs::FlockOperation::NonBlockingLockShared).is_ok(),
            "the copy keeps no lock: a program takes its hold at once"
        );
        drop(program);

        // The control: a hold makes the same question answer that it is held.
        let hold = File::open(&path).expect("a program opens its manifest");
        rustix::fs::flock(&hold, rustix::fs::FlockOperation::NonBlockingLockShared)
            .expect("the hold");
        let again = File::open(&path).expect("the question opens the manifest");
        assert!(!probe_is_free(&again).expect("asks"), "a hold is seen");
        drop(copy);
    }

    /// Removing a release follows no link: a name that is a link is taken away and what it pointed
    /// at is left as it was, and a release whose files are hard links to files elsewhere goes as
    /// names only, those files keeping their contents and their modes.
    #[test]
    fn removing_a_release_follows_no_link_and_touches_nothing_outside_it() {
        use std::os::unix::fs::PermissionsExt as _;

        let test = test_store();
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let outside = test
            .store
            .root()
            .parent()
            .expect("the test's own directory")
            .join("outside");
        std::fs::create_dir_all(outside.join("release/bin")).expect("a directory elsewhere");
        let mode_of =
            |path: &Path| std::fs::metadata(path).expect("there").permissions().mode() & 0o777;

        // A name that is a link to a whole release elsewhere.
        let one = release("0.1.0+aaaaaaaaaaaa");
        std::fs::write(outside.join("release/release.json"), manifest_of(&one)).expect("written");
        std::fs::write(outside.join("release/bin/kr"), b"#!/bin/sh\n").expect("written");
        std::fs::set_permissions(
            outside.join("release"),
            std::fs::Permissions::from_mode(0o555),
        )
        .expect("read-only");
        std::os::unix::fs::symlink(outside.join("release"), test.store.release_directory(&one))
            .expect("a link under the release's name");
        assert!(test.store.retire(&one, &update).expect("removes the name"));
        assert!(
            std::fs::symlink_metadata(test.store.release_directory(&one)).is_err(),
            "the name is gone"
        );
        assert_eq!(mode_of(&outside.join("release")), 0o555, "not followed");
        assert!(outside.join("release/bin/kr").is_file(), "nothing removed");
        std::fs::set_permissions(
            outside.join("release"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("writable again");

        // A release whose program is a hard link to a file elsewhere.
        let two = release("0.2.0+bbbbbbbbbbbb");
        let program = install(&test.store, &two);
        std::fs::write(outside.join("shared"), b"shared contents").expect("written");
        std::fs::set_permissions(
            outside.join("shared"),
            std::fs::Permissions::from_mode(0o444),
        )
        .expect("read-only");
        std::fs::remove_file(&program).expect("the copy goes");
        std::fs::hard_link(outside.join("shared"), &program).expect("a hard link");
        assert!(test.store.retire(&two, &update).expect("removes"));
        assert!(!test.store.release_directory(&two).exists());
        assert_eq!(
            std::fs::read(outside.join("shared")).expect("still there"),
            b"shared contents"
        );
        assert_eq!(mode_of(&outside.join("shared")), 0o444, "its mode is kept");
    }

    /// A release's file that is a link or a pipe is refused at once, never followed or waited for,
    /// and a program whose release is being removed or replaced waits for that a bound only.
    #[test]
    fn a_link_or_a_pipe_is_refused_and_a_removal_that_never_ends_is_waited_for_a_bound() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let image = install(&test.store, &one);
        let path = test.store.manifest(&one);
        let kind_of = |error: Option<std::io::Error>| error.map(|error| error.kind());

        // The control: the regular file opens and reads whole, and a limit is kept.
        assert!(open_regular_file(&path).is_ok());
        assert_eq!(
            read_regular_file(&path, 1 << 20).expect("reads"),
            manifest_of(&one).into_bytes()
        );
        assert_eq!(
            kind_of(read_regular_file(&path, 4).err()),
            Some(std::io::ErrorKind::InvalidData),
            "a file longer than its limit is refused"
        );

        // A link, and a pipe nothing writes to: refused, not followed and not waited for.
        let elsewhere = test.store.root().join("elsewhere.json");
        std::fs::write(&elsewhere, manifest_of(&one)).expect("a file elsewhere");
        let link = test.store.root().join("link.json");
        std::os::unix::fs::symlink(&elsewhere, &link).expect("a link");
        assert_eq!(
            kind_of(open_regular_file(&link).err()),
            Some(std::io::ErrorKind::InvalidData)
        );
        let pipe = test.store.root().join("pipe.json");
        make_pipe(&pipe);
        let began = Instant::now();
        assert_eq!(
            kind_of(open_regular_file(&pipe).err()),
            Some(std::io::ErrorKind::InvalidData)
        );
        assert!(
            kind_of(read_regular_file(&pipe, 1 << 20).err()).is_some(),
            "a pipe is not read"
        );
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "and not waited for"
        );
        // A program whose release has a pipe for its manifest does not start, and does not wait.
        std::fs::remove_file(&path).expect("the manifest goes");
        make_pipe(&path);
        assert!(Running::of_image(&image).is_err());
        assert!(test.store.held(&one).is_err(), "nor is a pipe locked");
        std::fs::remove_file(&path).expect("the pipe goes");
        std::fs::write(&path, manifest_of(&one)).expect("the manifest is back");

        // A removal that holds the manifest and never ends: a start waits its bound and refuses,
        // and once the removal lets go it holds.
        let removal = File::open(&path).expect("the removal opens the manifest");
        rustix::fs::flock(
            &removal,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        )
        .expect("the removal holds it");
        let opened = File::open(&path).expect("a program opens its manifest");
        let began = Instant::now();
        assert!(matches!(
            hold_opened_within(opened, path.clone(), &one, Duration::from_millis(200)),
            Err(InstallError::Replaced { .. })
        ));
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "a bound, and no more"
        );
        drop(removal);
        let opened = File::open(&path).expect("a program opens its manifest");
        // A program another test starts while the removal's lock is held keeps a copy of it until
        // its own program takes over, so the start waits for the lock rather than for a time.
        assert!(hold_opened_within(opened, path, &one, RELEASE_WAIT).is_ok());
    }

    /// A program that opened its manifest while its release was being removed does not run: once
    /// its lock is granted, the path no longer names the file it locked.
    #[test]
    fn a_program_whose_release_went_while_it_started_refuses_to_run() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let path = test.store.manifest(&one);

        // The control: opened and locked with nothing in between, it is the release's manifest.
        let opened = File::open(&path).expect("a program opens its manifest");
        let (held, manifest) = hold_opened(opened, path.clone(), &one).expect("held");
        assert_eq!(manifest.release, one);
        drop(held);

        // Opened, then the release moved out of `versions/` as a removal moves it.
        let opened = File::open(&path).expect("a program opens its manifest");
        let aside = test.store.trash().join("moved");
        std::fs::rename(test.store.release_directory(&one), &aside).expect("moved aside");
        assert!(matches!(
            hold_opened(opened, path.clone(), &one),
            Err(InstallError::Replaced { .. })
        ));

        // Opened, then another manifest put at the same path: the name is the same, the file is
        // not, and the lock is on the file.
        std::fs::rename(&aside, test.store.release_directory(&one)).expect("moved back");
        let opened = File::open(&path).expect("a program opens its manifest");
        std::fs::remove_file(&path).expect("the manifest goes");
        std::fs::write(&path, manifest_of(&one)).expect("another manifest at its path");
        assert!(matches!(
            hold_opened(opened, path, &one),
            Err(InstallError::Replaced { .. })
        ));

        // And a program whose release has gone altogether does not start.
        let image = test
            .store
            .release_directory(&one)
            .join("bin")
            .join(Program::Kr.file_name());
        std::fs::remove_dir_all(test.store.release_directory(&one)).expect("gone");
        std::fs::create_dir_all(image.parent().expect("bin")).expect("an empty bin");
        assert!(matches!(
            Running::of_image(&image),
            Err(InstallError::Replaced { .. })
        ));
    }

    /// Whether the file system the store is on exchanges two names, as the switch asks it to.
    ///
    /// The probe makes two links in the directory beside the store's root, which is on the same file
    /// system and is removed with the rest of the fixture, and asks for the same exchange.
    #[cfg(target_os = "macos")]
    fn names_can_be_exchanged_where(store_root: &Path) -> bool {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;

        let beside = store_root.parent().expect("the store is in a directory");
        let first = beside.join("exchange-probe-first");
        let second = beside.join("exchange-probe-second");
        std::os::unix::fs::symlink("first", &first).expect("a link");
        std::os::unix::fs::symlink("second", &second).expect("a link");
        match renameat_with(CWD, &first, CWD, &second, RenameFlags::EXCHANGE) {
            Ok(()) => true,
            Err(Errno::NOTSUP) => false,
            Err(error) => panic!("asking the file system to exchange two names failed: {error}"),
        }
    }

    /// The switch replaces `current` in one rename, and names only releases of the store.
    #[test]
    fn the_switch_renames_one_link_over_current() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let two = release("0.2.0+bbbbbbbbbbbb");
        install(&test.store, &one);
        install(&test.store, &two);
        assert_eq!(test.store.current().expect("reads"), None);
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let held = test
            .store
            .try_lock_install()
            .expect("locks")
            .expect("nothing starts a daemon");
        let writers = test
            .store
            .try_lock_writers()
            .expect("locks")
            .expect("no command is writing");
        test.store
            .switch(&one, &update, &held, &writers)
            .expect("switches");
        assert_eq!(test.store.current().expect("reads"), Some(one.clone()));
        test.store
            .switch(&two, &update, &held, &writers)
            .expect("switches");
        assert_eq!(test.store.current().expect("reads"), Some(two.clone()));
        assert_eq!(
            std::fs::read_link(test.store.current_link()).expect("a link"),
            Path::new("versions").join(two.as_str()),
            "the link is relative, so the store can move"
        );
        assert_eq!(
            test.store.releases().expect("lists"),
            vec![one.clone(), two.clone()]
        );
        // The control: a release that is not in the store is never made current.
        let absent = release("0.3.0+cccccccccccc");
        assert!(
            test.store
                .switch(&absent, &update, &held, &writers)
                .is_err()
        );
        assert_eq!(test.store.current().expect("reads"), Some(two));
        let leftovers: Vec<_> = std::fs::read_dir(test.store.root())
            .expect("the store")
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
            .collect();
        // Only an exchange leaves the link it swapped out, which on macOS is every switch over a
        // `current` that exists, and the next switch takes it away. The refused switch took none.
        // A temporary directory on a file system that cannot exchange names gets the rename and
        // leaves none, so the file system is asked first.
        #[cfg(target_os = "macos")]
        let exchanges = names_can_be_exchanged_where(test.store.root());
        #[cfg(not(target_os = "macos"))]
        let exchanges = false;
        assert_eq!(
            leftovers.len(),
            usize::from(exchanges),
            "no temporary link is left behind but the one an exchange swapped out: {leftovers:?}"
        );
        #[cfg(target_os = "macos")]
        if exchanges {
            assert_eq!(
                std::fs::read_link(leftovers[0].path()).expect("a link"),
                Path::new("versions").join(one.as_str()),
                "the exchange left the link `current` was"
            );
        }
    }

    /// A link that a crash left beside `current` names no release `current` could take, and the next
    /// switch takes it away.
    #[test]
    fn a_link_a_crashed_switch_left_beside_current_is_taken_away_by_the_next_switch() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let held = test
            .store
            .try_lock_install()
            .expect("locks")
            .expect("nothing starts a daemon");
        let writers = test
            .store
            .try_lock_writers()
            .expect("locks")
            .expect("no command is writing");
        let left = test.store.root().join(".current-left-by-a-crash");
        std::os::unix::fs::symlink(Path::new(VERSIONS).join(one.as_str()), &left)
            .expect("a link a crash left");
        test.store
            .switch(&one, &update, &held, &writers)
            .expect("switches");
        assert!(
            std::fs::symlink_metadata(&left).is_err(),
            "the leftover link is gone"
        );
        assert_eq!(test.store.current().expect("reads"), Some(one));
    }

    /// A link kept beside `current` names a release and holds nothing: the release it names is
    /// removed as any other, the store still lists and reads what it should, and the next switch
    /// takes the link away.
    #[test]
    fn a_link_kept_beside_current_holds_no_release_and_the_next_switch_takes_it_away() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let two = release("0.2.0+bbbbbbbbbbbb");
        install(&test.store, &one);
        install(&test.store, &two);
        let update = test
            .store
            .try_lock_update()
            .expect("locks")
            .expect("nothing else updates");
        let held = test
            .store
            .try_lock_install()
            .expect("locks")
            .expect("nothing starts a daemon");
        let writers = test
            .store
            .try_lock_writers()
            .expect("locks")
            .expect("no command is writing");
        test.store
            .switch(&one, &update, &held, &writers)
            .expect("switches");
        test.store
            .switch(&two, &update, &held, &writers)
            .expect("switches");
        // The link the second switch swapped out on macOS, and the same state made by hand elsewhere.
        let kept = test.store.root().join(".current-kept");
        if std::fs::read_dir(test.store.root())
            .expect("the store")
            .filter_map(std::result::Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().starts_with(".current-"))
        {
            std::os::unix::fs::symlink(Path::new(VERSIONS).join(one.as_str()), &kept)
                .expect("a kept link");
        }
        assert!(
            test.store.retire(&one, &update).expect("removes"),
            "the release a kept link names is removed as any other"
        );
        assert_eq!(test.store.releases().expect("lists"), vec![two.clone()]);
        assert_eq!(test.store.current().expect("reads"), Some(two.clone()));
        test.store
            .switch(&two, &update, &held, &writers)
            .expect("switches");
        let names_one = std::fs::read_dir(test.store.root())
            .expect("the store")
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".current-"))
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .any(|target| target.ends_with(one.as_str()));
        assert!(
            !names_one,
            "the next switch took the link that named it away"
        );
        assert_eq!(test.store.current().expect("reads"), Some(two));
    }

    /// One update at a time: the update lock is refused while another holds it.
    #[test]
    fn one_update_at_a_time() {
        let test = test_store();
        let first = test.store.try_lock_update().expect("locks").expect("free");
        assert!(test.store.try_lock_update().expect("asks").is_none());
        drop(first);
        assert_released(
            &test.store.root().join("update.lock"),
            "the update lock goes with its holder",
            || test.store.try_lock_update().expect("asks").is_some(),
        );
    }

    /// A running program that holds a copy of an open file and runs no other program, as one does
    /// that another thread started while a lock on the file was held: the copy shares the open
    /// file, and so the lock, until the program ends.
    fn program_with_a_copy_of(file: &File) -> Started {
        use std::process::Stdio;

        let copy = file.try_clone().expect("a copy of the file");
        Started(
            std::process::Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::from(copy))
                .stderr(Stdio::null())
                .spawn()
                .expect("the program starts"),
        )
    }

    /// The update lock ends with its holder, though a program keeps a copy of its file: the next
    /// ask for it is not refused.
    #[test]
    fn the_update_lock_ends_with_its_holder_though_a_program_keeps_a_copy_of_its_file() {
        let test = test_store();
        let update = test.store.try_lock_update().expect("locks").expect("free");
        let _program = program_with_a_copy_of(&update.file);
        assert!(
            test.store.try_lock_update().expect("asks").is_none(),
            "the control: the holder has it"
        );
        drop(update);
        assert!(
            test.store.try_lock_update().expect("asks").is_some(),
            "the update lock is free once its holder ended"
        );
    }

    /// The install lock ends with its holder, though a program keeps a copy of its file.
    #[test]
    fn the_install_lock_ends_with_its_holder_though_a_program_keeps_a_copy_of_its_file() {
        let test = test_store();
        let install = test.store.try_lock_install().expect("locks").expect("free");
        let _program = program_with_a_copy_of(&install.0.file);
        assert!(
            test.store.try_lock_install().expect("asks").is_none(),
            "the control: the holder has it"
        );
        drop(install);
        assert!(
            test.store.try_lock_install().expect("asks").is_some(),
            "the install lock is free once its holder ended"
        );
    }

    /// The writers' lock ends with its holder, though a program keeps a copy of its file.
    #[test]
    fn the_writers_lock_ends_with_its_holder_though_a_program_keeps_a_copy_of_its_file() {
        let test = test_store();
        let writers = test.store.try_lock_writers().expect("locks").expect("free");
        let _program = program_with_a_copy_of(&writers.0.file);
        assert!(
            test.store.try_lock_writers().expect("asks").is_none(),
            "the control: the holder has it"
        );
        drop(writers);
        assert!(
            test.store.try_lock_writers().expect("asks").is_some(),
            "the writers' lock is free once its holder ended"
        );
    }

    /// Removes a release while a program that another thread started keeps a copy of the lock the
    /// removal holds on the manifest, with the trash made unusable when `fails`. Says what the
    /// removal answered and whether the manifest, opened by this case before the removal, reads
    /// free once the removal ended.
    fn manifest_after_a_removal_with_a_copy(fails: bool) -> (Result<bool>, bool) {
        use std::cell::RefCell;
        use std::rc::Rc;

        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let update = test.store.try_lock_update().expect("locks").expect("free");
        if fails {
            std::fs::remove_dir(test.store.trash()).expect("the trash goes");
            std::fs::write(test.store.trash(), b"not a directory").expect("a file in its place");
        }
        let reader = Rc::new(File::open(test.store.manifest(&one)).expect("the manifest"));
        let program = Rc::new(RefCell::new(None));
        let hook = {
            let (reader, program) = (Rc::clone(&reader), Rc::clone(&program));
            move |locked: &File| {
                assert!(
                    rustix::fs::flock(&*reader, rustix::fs::FlockOperation::NonBlockingLockShared)
                        .is_err(),
                    "the control: the removal holds the manifest"
                );
                *program.borrow_mut() = Some(program_with_a_copy_of(locked));
            }
        };
        AFTER_REMOVAL_LOCK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let removed = test.store.retire(&one, &update);
        AFTER_REMOVAL_LOCK.with(|slot| *slot.borrow_mut() = None);
        assert!(
            program.borrow().is_some(),
            "the program ran while the lock was held"
        );
        let free = rustix::fs::flock(
            &*reader,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        )
        .is_ok();
        (removed, free)
    }

    /// A removal that is done holds no lock on the manifest it took away, though a program keeps a
    /// copy of its file.
    #[test]
    fn a_removal_that_is_done_leaves_no_lock_though_a_program_keeps_a_copy_of_the_manifest() {
        let (removed, free) = manifest_after_a_removal_with_a_copy(false);
        assert!(removed.expect("removes"), "the release went");
        assert!(free, "the lock is free once the removal ended");
    }

    /// A removal that fails after it took the lock holds none once it has ended, though a program
    /// keeps a copy of the manifest's file.
    #[test]
    fn a_removal_that_fails_leaves_no_lock_though_a_program_keeps_a_copy_of_the_manifest() {
        let (removed, free) = manifest_after_a_removal_with_a_copy(true);
        removed.expect_err("the trash cannot be made");
        assert!(free, "the lock is free once the removal ended");
    }

    /// A hold attempt that fails after it takes the shared lock leaves no lock on the manifest,
    /// though a program keeps a copy of its file.
    #[test]
    fn a_hold_attempt_that_fails_after_it_takes_the_lock_leaves_none_though_a_program_keeps_a_copy()
    {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        let two = release("0.2.0+bbbbbbbbbbbb");
        install(&test.store, &one);
        let path = test.store.manifest(&one);
        let opened = File::open(&path).expect("a program opens its manifest");
        let _program = program_with_a_copy_of(&opened);
        std::fs::write(&path, manifest_of(&two)).expect("the manifest names another release");
        assert!(matches!(
            hold_opened_within(opened, path, &one, Duration::ZERO),
            Err(InstallError::Replaced { .. })
        ));
        assert!(
            !test.store.held(&one).expect("asks"),
            "the failed attempt left no lock"
        );
    }

    /// A hold attempt that finds its release gone from its path after it took the shared lock
    /// leaves no lock on the manifest, though a program keeps a copy of its file.
    #[test]
    fn a_hold_attempt_that_finds_its_release_gone_leaves_no_lock_though_a_program_keeps_a_copy() {
        let test = test_store();
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let path = test.store.manifest(&one);
        let opened = File::open(&path).expect("a program opens its manifest");
        let _program = program_with_a_copy_of(&opened);
        let aside = test.store.trash().join("moved");
        std::fs::rename(test.store.release_directory(&one), &aside).expect("moved aside");
        assert!(matches!(
            hold_opened_within(opened, path, &one, Duration::ZERO),
            Err(InstallError::Replaced { .. })
        ));
        let moved = File::open(aside.join(MANIFEST_FILE)).expect("the moved manifest");
        assert!(
            probe_is_free(&moved).expect("asks"),
            "the failed attempt left no lock"
        );
    }

    /// The roots a daemon records are read back whole, a path of any bytes included.
    #[test]
    fn the_roots_a_daemon_served_are_read_back() {
        use std::os::unix::ffi::OsStrExt as _;

        let test = test_store();
        let odd = PathBuf::from(OsStr::from_bytes(b"/tmp/state-\xff"));
        test.store
            .record_roots(Path::new("/tmp/runtime"), &odd)
            .expect("records");
        test.store
            .record_roots(Path::new("/tmp/runtime-two"), Path::new("/tmp/state-two"))
            .expect("records");
        // The same state root recorded again replaces its record rather than adding one.
        test.store
            .record_roots(Path::new("/tmp/runtime-again"), &odd)
            .expect("records");
        let mut recorded: Vec<(PathBuf, PathBuf)> = test
            .store
            .recorded_roots()
            .expect("reads")
            .into_iter()
            .map(|roots| (roots.runtime_root, roots.state_root))
            .collect();
        recorded.sort();
        assert_eq!(
            recorded,
            vec![
                (PathBuf::from("/tmp/runtime-again"), odd),
                (
                    PathBuf::from("/tmp/runtime-two"),
                    PathBuf::from("/tmp/state-two")
                ),
            ]
        );
    }

    /// A program in a release being installed or removed does not start, however deep in the
    /// staging or the trash it is: an update unpacks under `staging/<run>/<top>/`, and an install
    /// copies under `staging/<run>/release/`.
    #[test]
    fn a_program_in_the_staging_or_the_trash_does_not_start() {
        let test = test_store();
        let kr = Program::Kr.file_name();
        for image in [
            test.store
                .trash()
                .join("0.1.0+aaaaaaaaaaaa-x/bin")
                .join(&kr),
            test.store.staging().join("run/bin").join(&kr),
            test.store
                .staging()
                .join("run/kalareach-aarch64-apple-darwin-0.1.0+aaaaaaaaaaaa/bin")
                .join(&kr),
            test.store.staging().join("run/release/bin").join(&kr),
            test.store.staging().join(&kr),
        ] {
            assert!(
                matches!(
                    Running::of_image(&image),
                    Err(InstallError::Replaced { .. })
                ),
                "{}",
                image.display()
            );
        }
        // A program inside a release but not in its `bin/` would run it without holding it.
        let one = release("0.1.0+aaaaaaaaaaaa");
        install(&test.store, &one);
        let inside = test
            .store
            .release_directory(&one)
            .join("share/bin")
            .join(&kr);
        assert!(matches!(
            Running::of_image(&inside),
            Err(InstallError::Replaced { .. })
        ));
        // The controls: the same layouts without a store record are builds outside a store, and
        // the release's own program is its release's.
        let program = test.store.release_directory(&one).join("bin").join(&kr);
        assert_eq!(
            Running::of_image(&program).expect("held").release(),
            Some(&one)
        );
        std::fs::remove_file(test.store.record()).expect("the record goes");
        for image in [
            test.store.staging().join("run/release/bin").join(&kr),
            inside,
        ] {
            assert!(
                matches!(Running::of_image(&image), Ok(Running::Loose { .. })),
                "{}",
                image.display()
            );
        }
    }
}
