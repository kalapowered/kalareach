//! The service start: a per-user definition that has this user's own service manager start the
//! control daemon.
//!
//! Section 7 lets `kr new` request startup of the configured per-user controller on a host that
//! was set up for it, and this module is that setup and that request. `kr host startup --set
//! service` writes one definition of the control daemon as a per-user service, records exactly
//! what it wrote, and has the manager take it. `kr new` asks the manager to start it when no daemon
//! answers. `kr host startup --clear` removes exactly what was written. `kr new` installs nothing:
//! it starts what the setup installed, and a definition that has gone, that kr did not write, or
//! that was changed after kr wrote it stops the command with its name and the setup action. It is
//! never written again from there.
//!
//! | Platform | Manager | Definition | `kr new` asks it with |
//! | --- | --- | --- | --- |
//! | macOS | launchd | `~/Library/LaunchAgents/kr-controller-<environment>.plist` | `launchctl kickstart -p` |
//! | Linux | the systemd user manager | `kr-controller-<environment>.service` in `$XDG_CONFIG_HOME/systemd/user`, `~/.config` by default | `systemctl --user start` |
//!
//! On macOS the definition is loaded into the user's graphical domain on a host whose sessions are
//! desktop-bound by default, and into the background domain on one whose sessions are headless.
//! The daemon's domain is its login context: in the graphical domain it has what that login has,
//! the login keychain among it, and it ends with the login, as a desktop-bound session does; in the
//! background domain it has no Aqua access and outlives the graphical login, as a headless session
//! does. A host with no graphical login has no graphical domain at all. So the daemon runs where the
//! sessions it creates by default run, and a definition in the other domain is out of date.
//!
//! The daemon it defines is the `kr-controller` installed beside this command, told this
//! installation's own runtime and state roots, working in the environment's state directory and
//! writing to the same `controller.log` the standalone start's daemon writes to. The manager starts
//! it when asked, and never again after it ends; on Linux a unit that carries the boot choice
//! (`kr host startup --set service --boot`) also has the manager start it when the manager itself
//! starts, at login or, where lingering is on, at boot. It takes the environment's
//! singleton lock and advances its generation like any other daemon, and the manager starts one
//! process for a job however many commands ask at once, so several first commands meet one daemon.
//!
//! The record is `controller-service.json` in the environment's state directory, owner-only: the
//! manager, the label, the domain, the file and its exact contents. The file on disk is compared
//! with it rather than assumed, and a file under the label with no record is not kr's to replace or
//! remove. Only a regular file is moved, and it is moved aside before it is checked for replacing or
//! removing, so what was checked is exactly what is replaced or removed; one that turns out not to
//! be what kr wrote goes back by a link, which never replaces a file that took its place, or stays
//! aside, and the command says where.
//!
//! What the manager would run has to be exactly the definition as well, by one rule for each
//! manager. launchd must hold the job from kr's file, running exactly its program, arguments and
//! working directory, or hold nothing, in which case the start request loads it; the check before a
//! start request and the request itself each decide from what launchd holds when they ask. The user
//! manager is asked everything through `systemctl --user`, so every question and request reaches
//! the one manager; it must load the unit cleanly from kr's file, have nothing to reload, and read
//! no drop-in for it with a line that could set a command or the start type, so the command comes
//! from kr's file alone; and what it prints must agree: one command, the file's program, words and
//! flags, started as the file says. Whatever else a drop-in sets, such as the daemon's environment
//! or limits, is the host's and the person's.
//!
//! kr never ends a daemon, and never asks a manager to: it loads a definition, asks for a start and,
//! for the boot choice, has the unit enabled and takes that back by removing the one link the
//! enable made, and nothing else. The unit ends the daemon alone when it stops or restarts
//! (`KillMode=process`): a worker in the unit's own control group keeps running. A manager holding
//! another form of the job, or another definition under its
//! label, is named with its remedy, `launchctl bootout` or the drop-ins to look in, which is the
//! person's to apply. Removing a definition leaves a running daemon running: launchd keeps its job
//! until its domain ends, and the user manager keeps a running unit whose file has gone until it
//! stops.
//!
//! Every change `kr host startup` makes and every start request holds the environment's
//! `controller-service.lock` while it looks at or changes the definition or the manager's job, and
//! a change holds it until the configuration document is written too, so none of them acts on what
//! another has just changed. The lock is taken before the document's own lock, never after it.
//!
//! A failure says what kr derived and its own words, as every failure of this command does
//! ([`kr_client::shown`]): the file this installation writes the definition to, the record and the
//! lock in the state directory, the label and the domain in the only forms kr writes them, numbers,
//! and the managers' own fixed vocabularies of load states, start types and settings. It never
//! repeats what a manager printed, a file a manager names, a drop-in's name or what it holds, or a
//! path read back from the record. It says which of these differs instead, and the command that
//! shows it: `launchctl print` for a job, `systemctl --user cat` for a unit and its drop-ins. The
//! setup's own report is not a failure: it names each drop-in the user manager applies besides the
//! definition by its path, as content the person asked for, on standard output alone
//! ([`crate::output`]).
//!
//! [`kr_client::shown`]: mod@kr_client::shown

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{Permit, Written};
use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::ids::EnvironmentId;
use serde::{Deserialize, Serialize};

use crate::error::{CliError, Result};
use crate::output::Line;

// A build of the command line with the `testing` feature reads the desktop through a reader that holds
// the seam of a test run's stand-in service manager: the feature reaches the worker crate's own
// through the controller's, and a build in which it did not does not compile.
#[cfg(feature = "testing")]
const _: bool = kr_controller::desktop::READER_HOLDS_THE_STAND_IN_SEAM;

/// The file in an environment's state directory that records the definition `kr host startup`
/// wrote.
pub const RECORD_FILE: &str = "controller-service.json";

/// The file in an environment's state directory whose lock setup, removal and a start request
/// hold.
pub const LOCK_FILE: &str = "controller-service.lock";

/// The version of the record this build writes and reads.
pub const RECORD_VERSION: u32 = 1;

/// The record, as a release's manifest lists it and at the version this build writes it.
pub const WRITTEN: Written = Written {
    store: "controller-service",
    version: RECORD_VERSION,
};

/// The largest record, or definition, this build reads: far more than it ever writes.
const READ_LIMIT: u64 = 64 * 1024;

/// What the service start's lock protects, as the sentence that names its holder ends.
const SERVICE_LOCK_HOLDS: &str = "sets up, removes or starts this environment's daemon";

/// How long a command waits for another to finish with the service start before it says who holds
/// it: long enough for every command the other puts to the manager to have answered.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// How long one command put to the service manager is given to answer.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MANAGER_BOUND: Duration = Duration::from_secs(10);

/// The most of what a manager's command prints, on each stream, that is kept.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const OUTPUT_LIMIT: usize = 256 * 1024;

/// What a person does to have the definition written again, or written for the first time.
pub const SETUP_ACTION: &str = "run kr host startup --set service";

/// The service manager a definition is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Manager {
    /// macOS's launchd.
    Launchd,
    /// The systemd user manager.
    Systemd,
}

impl Manager {
    /// The manager's name, as it names itself.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launchd => "launchd",
            Self::Systemd => "systemd",
        }
    }
}

/// What every label kr writes starts with; the environment's identifier follows it.
const LABEL_PREFIX: &str = "kr-controller-";

/// The label the service manager knows an environment's daemon by: its job's label on macOS, its
/// unit's name, without the suffix, on Linux.
#[must_use]
pub fn label(environment: &EnvironmentPaths) -> String {
    format!("{LABEL_PREFIX}{}", environment.environment_id())
}

/// A label as a sentence says it: [`LABEL_PREFIX`] and an environment's identifier, the only label
/// kr writes, and a placeholder for any other.
fn label_said(label: &str) -> Shown {
    label
        .strip_prefix(LABEL_PREFIX)
        .and_then(|environment| environment.parse::<EnvironmentId>().ok())
        .map_or_else(
            || Shown::said("[a label kr does not write]"),
            |environment| shown!("kr-controller-{}", environment),
        )
}

/// A launchd domain as a sentence says it: the user's graphical or background domain with the
/// user's number, the only domains kr loads a definition into, and a placeholder for any other.
fn domain_said(domain: &str) -> Shown {
    let user = |prefix: &str| {
        domain
            .strip_prefix(prefix)
            .and_then(|uid| uid.parse::<u32>().ok())
    };
    match (user("gui/"), user("user/")) {
        (Some(uid), _) => shown!("gui/{}", uid),
        (None, Some(uid)) => shown!("user/{}", uid),
        (None, None) => Shown::said("[a domain kr does not load into]"),
    }
}

/// What the manager calls a job or a unit, as a sentence says it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn target_said(manager: Manager, label: &str, domain: Option<&str>) -> Shown {
    match manager {
        Manager::Launchd => shown!(
            "{}/{}",
            domain_said(domain.unwrap_or_default()),
            label_said(label)
        ),
        Manager::Systemd => shown!("{}.service", label_said(label)),
    }
}

/// One definition of an environment's daemon, as this installation writes it.
#[derive(Clone, PartialEq, Eq)]
pub struct Definition {
    /// The manager it is for.
    pub manager: Manager,
    /// The label the manager knows it by.
    pub label: String,
    /// The launchd domain it is loaded into. Linux has one user manager, and no domain.
    pub domain: Option<String>,
    /// Where the file is.
    pub path: PathBuf,
    /// The file's exact contents.
    pub contents: String,
    /// The program it runs, the first of its arguments.
    pub program: String,
    /// Every argument it runs the program with, the program first.
    pub arguments: Vec<String>,
    /// The directory the program runs in.
    pub working_directory: String,
}

impl Definition {
    /// What `launchctl` and `systemctl` call it: `<domain>/<label>`, or `<label>.service`.
    #[must_use]
    pub fn target(&self) -> String {
        target(self.manager, &self.label, self.domain.as_deref())
    }

    /// What the manager calls it, as a sentence says it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn target_said(&self) -> Shown {
        target_said(self.manager, &self.label, self.domain.as_deref())
    }

    /// The definition this installation writes for `environment`, loaded into `domain` where the
    /// manager has domains.
    ///
    /// # Errors
    ///
    /// Returns [`CliError::HostUnavailable`] when where this command is installed cannot be read,
    /// and [`CliError::Usage`] when a path the definition names cannot be written into one.
    pub fn write_for(environment: &EnvironmentPaths, domain: Option<String>) -> Result<Self> {
        let program = crate::startup::daemon_program()?;
        let state = environment.state_dir();
        let arguments = vec![
            text(&program)?.to_owned(),
            "--runtime-dir".to_owned(),
            text(environment.runtime_root())?.to_owned(),
            "--state-dir".to_owned(),
            text(environment.state_root())?.to_owned(),
        ];
        let log = state.join(crate::startup::LOG_FILE);
        platform::render(
            &label(environment),
            domain,
            arguments,
            text(state)?,
            text(&log)?,
        )
    }

    /// The same definition with the boot choice: its unit gains an install section, so that the
    /// user's service manager starts the daemon when that manager itself starts. Only the unit
    /// text changes; the manager is asked to enable it by [`install`].
    #[must_use]
    pub fn with_boot(mut self) -> Self {
        if !self.boots() {
            self.contents.push_str(BOOT_SECTION);
        }
        self
    }

    /// Whether the definition carries the boot choice.
    #[must_use]
    pub fn boots(&self) -> bool {
        self.contents.ends_with(BOOT_SECTION)
    }
}

/// The text the boot choice adds to the end of a unit: fixed words and nothing else.
pub const BOOT_SECTION: &str = "\n[Install]\nWantedBy=default.target\n";

/// The file in an environment's state directory that records the link the enable of the boot
/// choice made, beside the definition's record. Its own file, so that the definition's record keeps
/// its form.
#[cfg(target_os = "linux")]
pub const LINK_RECORD_FILE: &str = "controller-service-link.json";

/// The version of the link's record.
#[cfg(target_os = "linux")]
const LINK_RECORD_VERSION: u32 = 1;

/// The folder beside a unit's file that holds the link which an enable of [`BOOT_SECTION`] makes:
/// the install section's one fixed target is `default.target`, so there is one link and one place.
#[cfg(target_os = "linux")]
const WANTS_FOLDER: &str = "default.target.wants";

/// The one link that the enable of the boot choice made: where it is and which unit file it
/// names. It counts only while it fits the definition's record, and only that link is ever removed
/// by it; a link the enable did not make, or one that was there before, is nobody's to remove but
/// the person's.
#[cfg(target_os = "linux")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkRecord {
    version: u32,
    unit: PathBuf,
    link: PathBuf,
}

#[cfg(target_os = "linux")]
impl LinkRecord {
    fn path(environment: &EnvironmentPaths) -> PathBuf {
        environment.state_dir().join(LINK_RECORD_FILE)
    }

    /// What the file holds, where it is there and is one this release wrote.
    fn read(environment: &EnvironmentPaths) -> Option<Self> {
        let bytes = kr_ipc::paths::read_owner_only_file(&Self::path(environment), READ_LIMIT)
            .ok()
            .flatten()?;
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(|record| record.version == LINK_RECORD_VERSION)
    }

    fn write(environment: &EnvironmentPaths, unit: &Path, link: &Path) -> Result<()> {
        let record = Self {
            version: LINK_RECORD_VERSION,
            unit: unit.to_path_buf(),
            link: link.to_path_buf(),
        };
        let contents = serde_json::to_vec_pretty(&record).map_err(|error| {
            CliError::Other(shown!(
                "the record of the enable's link could not be written: {}",
                Shown::json(&error)
            ))
        })?;
        kr_ipc::paths::write_owner_only_file(&Self::path(environment), &contents)
            .map_err(CliError::Ipc)
    }

    fn delete(environment: &EnvironmentPaths) -> Result<()> {
        let path = Self::path(environment);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CliError::Ipc(kr_ipc::IpcError::io("remove", &path, error))),
        }
    }

    /// Whether the record fits the definition's record: it names the unit file that record names
    /// now, and its path still is a link to that file.
    fn fits(&self, record: &Record) -> bool {
        self.unit == record.path && points_at(&self.link, &record.path)
    }
}

/// Where the enable of the unit at `unit` makes its link.
#[cfg(target_os = "linux")]
fn link_for(unit: &Path) -> Option<PathBuf> {
    Some(unit.parent()?.join(WANTS_FOLDER).join(unit.file_name()?))
}

/// Whether `link` is a link that points at the file `unit`.
#[cfg(target_os = "linux")]
fn points_at(link: &Path, unit: &Path) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|metadata| metadata.file_type().is_symlink())
        && std::fs::read_link(link).is_ok_and(|target| {
            // A relative target leads from the folder that holds the link, not from the folder this
            // command runs in; an absolute one stands as it is.
            let target = link
                .parent()
                .map_or_else(|| target.clone(), |folder| folder.join(&target));
            target == unit || same_file(&target, unit)
        })
}

/// What the store's record says about where this host keeps its keys, as the boot choice reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys {
    /// The record names the owner-only directory: a manager that starts at boot can open it.
    Directory,
    /// The record names the system's keyring, which opens only while someone is signed in.
    Keyring,
    /// No record: the first start has not chosen yet.
    NotChosen,
    /// The record is there and cannot be read.
    Unreadable,
}

impl Keys {
    /// Reads the record an environment's first start made, and nothing else.
    #[must_use]
    pub fn of(environment: &EnvironmentPaths) -> Self {
        match kr_crypto::store::recorded_store_kind(&environment.secrets_dir()) {
            Ok(Some(kr_crypto::store::StoreKind::FileFallback)) => Self::Directory,
            Ok(Some(kr_crypto::store::StoreKind::Platform)) => Self::Keyring,
            Ok(None) => Self::NotChosen,
            Err(_) => Self::Unreadable,
        }
    }
}

impl Keys {
    /// The word `kr host startup --json` says it with.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Directory => "directory",
            Self::Keyring => "keyring",
            Self::NotChosen => "not_chosen",
            Self::Unreadable => "unreadable",
        }
    }
}

/// What `kr host startup --json` reports of the boot choice: where the host's keys are and whether
/// the choice is offered, and where it is, whether a user manager answers (null where it is not
/// offered). None off Linux, which has no boot choice.
#[must_use]
pub fn boot_report(environment: &EnvironmentPaths) -> Option<crate::output::Document> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let keys = Keys::of(environment);
    let refusal = boot_refusal(crate::linger::account_number(), true, keys);
    // Whether a user manager answers: one bounded question to the manager itself, since having
    // the program proves only that it is installed. It is asked only where the choice is offered:
    // a command that selects or reads the start of a host that cannot take the choice runs no
    // service manager tool. The member has three states: true or false where the tool answered or
    // is not installed, and null where it was asked and gave no answer in time, with the reason in
    // `manager_unread` beside it.
    #[cfg(target_os = "linux")]
    let (manager, manager_unread): (Option<bool>, Option<Shown>) = if refusal.is_none() {
        match platform::answers() {
            Ok(answered) => (Some(answered), None),
            Err(why) => (None, Some(why)),
        }
    } else {
        (None, None)
    };
    #[cfg(not(target_os = "linux"))]
    let (manager, manager_unread): (Option<bool>, Option<Shown>) = (None, None);
    Some(
        crate::output::Document::new()
            .with("keys", keys.word())
            .with("offered", refusal.is_none())
            .with("manager", manager)
            .with("manager_unread", manager_unread)
            .with("reason", refusal),
    )
}

/// Why the boot choice is refused for the user `uid` where the host's keys are as `keys` says, on
/// the system named by `linux`, or none when it is allowed. Nothing is read or written here.
#[must_use]
pub fn boot_refusal(uid: u32, linux: bool, keys: Keys) -> Option<Shown> {
    if !linux {
        return Some(Shown::said(
            "the boot start is for Linux: the systemd user manager starts the daemon at boot",
        ));
    }
    if uid == 0 {
        return Some(Shown::said(
            "the boot start is set up as your own user, never as root: run this again as the \
             user the host belongs to",
        ));
    }
    match keys {
        Keys::Directory => None,
        Keys::Keyring => Some(Shown::said(
            "this host keeps its keys in the system's keyring, which opens only while someone is \
             signed in, so it cannot start at boot",
        )),
        Keys::NotChosen => Some(Shown::said(
            "this host has not chosen where it keeps its keys yet: start the host once with \
             kr host restart, then choose the boot start again",
        )),
        Keys::Unreadable => Some(Shown::said(
            "the record of where this host keeps its keys cannot be read, so the boot start is \
             not set up",
        )),
    }
}

/// What the manager calls a job or a unit.
fn target(manager: Manager, label: &str, domain: Option<&str>) -> String {
    match manager {
        Manager::Launchd => format!("{}/{label}", domain.unwrap_or_default()),
        Manager::Systemd => format!("{label}.service"),
    }
}

/// The record of the definition `kr host startup` wrote.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The version of this record.
    pub version: u32,
    /// The manager the definition is for.
    pub manager: Manager,
    /// The label the manager knows it by.
    pub label: String,
    /// The launchd domain it was loaded into.
    pub domain: Option<String>,
    /// Where the file is.
    pub path: PathBuf,
    /// What was written there.
    pub contents: String,
}

kr_client::debug_fields!(Record { version, manager });

impl Record {
    /// What the manager calls the job or unit this record names.
    #[must_use]
    pub fn target(&self) -> String {
        target(self.manager, &self.label, self.domain.as_deref())
    }

    /// What the manager calls the job or unit this record names, as a sentence says it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn target_said(&self) -> Shown {
        target_said(self.manager, &self.label, self.domain.as_deref())
    }

    /// Whether the unit kr wrote carries the boot choice: the record holds its exact text, and
    /// the text holds the install section.
    #[must_use]
    pub fn boots(&self) -> bool {
        self.contents.ends_with(BOOT_SECTION)
    }

    /// The record of `definition`.
    fn of(definition: &Definition) -> Self {
        Self {
            version: RECORD_VERSION,
            manager: definition.manager,
            label: definition.label.clone(),
            domain: definition.domain.clone(),
            path: definition.path.clone(),
            contents: definition.contents.clone(),
        }
    }

    /// Where an environment's record is.
    fn path(environment: &EnvironmentPaths) -> PathBuf {
        environment.state_dir().join(RECORD_FILE)
    }

    /// Where an environment's record is, as a sentence says it.
    fn said(environment: &EnvironmentPaths) -> Shown {
        Shown::within(environment.state_dir(), RECORD_FILE)
    }

    /// Reads an environment's record: none when it has none, and what is wrong with it when it
    /// cannot be used.
    ///
    /// # Errors
    ///
    /// Returns a sentence when a record is there and cannot be read as one this build wrote.
    pub fn read(environment: &EnvironmentPaths) -> std::result::Result<Option<Self>, Shown> {
        let path = Self::path(environment);
        let bytes = match kr_ipc::paths::read_owner_only_file(&path, READ_LIMIT) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(error) => {
                return Err(shown!(
                    "the record {} cannot be read: {}",
                    Self::said(environment),
                    Shown::ipc(&error)
                ));
            }
        };
        let record: Self = serde_json::from_slice(&bytes).map_err(|error| {
            shown!(
                "the record {} is not one this build writes: {}",
                Self::said(environment),
                Shown::json(&error)
            )
        })?;
        if record.version != RECORD_VERSION {
            return Err(shown!(
                "the record {} is at version {}, which this build does not read",
                Self::said(environment),
                record.version
            ));
        }
        Ok(Some(record))
    }

    fn write(environment: &EnvironmentPaths, definition: &Definition) -> Result<()> {
        let contents = serde_json::to_vec_pretty(&Self::of(definition)).map_err(|error| {
            CliError::Other(shown!(
                "the record could not be written: {}",
                Shown::json(&error)
            ))
        })?;
        kr_ipc::paths::write_owner_only_file(&Self::path(environment), &contents)
            .map_err(CliError::Ipc)
    }
}

/// The service start's lock for one environment, held for as long as its holder looks at or
/// changes the definition or the manager's job.
pub struct Lock {
    file: std::fs::File,
}

kr_client::debug_as_name!(Lock);

impl Drop for Lock {
    fn drop(&mut self) {
        // On Unix the lock belongs to the open file, not to this descriptor: a program started while
        // it is held can keep a copy of the descriptor until its exec, or for as long as it runs
        // where it inherits the file. Letting go here frees the lock for every copy, so the next
        // command takes it at once and not when the last copy closes. On Windows the system's
        // release at close can lag, so its documentation asks for an explicit unlock.
        let _ = self.file.unlock();
    }
}

/// Takes an environment's service lock for a change `kr host startup` makes, which holds it until
/// the configuration document is written as well.
///
/// # Errors
///
/// Returns [`CliError::HostUnavailable`] when another command holds it for longer than the wait,
/// or it cannot be taken.
pub fn lock(environment: &EnvironmentPaths) -> Result<Lock> {
    Lock::take(environment).map_err(CliError::HostUnavailable)
}

impl Lock {
    /// Takes the environment's lock, waiting [`LOCK_WAIT`] for another command to finish with it.
    fn take(environment: &EnvironmentPaths) -> std::result::Result<Self, Shown> {
        Self::take_within(environment, LOCK_FILE, SERVICE_LOCK_HOLDS, LOCK_WAIT)
    }

    /// Takes the lock on the file `file` in the environment's state directory, waiting at most
    /// `wait`. `holds` finishes the sentence that says what the holder is doing: "while it ...".
    ///
    /// The lock is the operating system's, on an open file, so a command that ends however it ends
    /// lets go of it. The file stays where it is.
    pub(crate) fn take_within(
        environment: &EnvironmentPaths,
        file: &'static str,
        holds: &'static str,
        wait: Duration,
    ) -> std::result::Result<Self, Shown> {
        let path = environment.state_dir().join(file);
        let said = Shown::within(environment.state_dir(), file);
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .map_err(|error| shown!("{} could not be opened: {}", said, Shown::io(&error)))?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(shown!(
                        "another kr command has held {} for {} seconds while it {}",
                        said,
                        wait.as_secs(),
                        holds
                    ));
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(shown!(
                        "{} could not be locked: {}",
                        said,
                        Shown::io(&error)
                    ));
                }
            }
        }
    }
}

/// What the file where a definition belongs turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The file is what this installation writes, and the record says kr wrote it.
    Matches,
    /// There is no file.
    Missing,
    /// kr wrote the file and it has been changed since.
    Changed,
    /// A file kr did not write is where the definition belongs.
    Foreign,
    /// kr wrote the file and nobody changed it, but this installation writes something else now:
    /// another program, other directories, another domain, or the text of an earlier release.
    Outdated,
    /// kr wrote the file and nobody changed it, and it is what an earlier release wrote for this
    /// installation's paths: this release's text without the line that ends the daemon alone. A
    /// start goes on with it; a stop of the daemon ends the sessions.
    Earlier,
    /// The file is exactly what this installation writes, and kr has no record of writing it.
    Unrecorded,
}

impl State {
    /// The state's wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Matches => "matches",
            Self::Missing => "missing",
            Self::Changed => "changed",
            Self::Foreign => "foreign",
            Self::Outdated => "outdated",
            Self::Earlier => "earlier",
            Self::Unrecorded => "unrecorded",
        }
    }

    /// The state that a wire word names, where it names one of the seven.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        [
            Self::Matches,
            Self::Missing,
            Self::Changed,
            Self::Foreign,
            Self::Outdated,
            Self::Earlier,
            Self::Unrecorded,
        ]
        .into_iter()
        .find(|state| state.as_str() == word)
    }

    /// What is wrong with the definition a sentence names as `path`, and what a person does about
    /// it.
    #[must_use]
    pub fn trouble(self, path: &Shown) -> Option<Shown> {
        match self {
            Self::Matches => None,
            Self::Missing => Some(shown!(
                "the service definition {} is missing; {} to write it again",
                *path,
                SETUP_ACTION
            )),
            Self::Changed => Some(shown!(
                "the service definition {} was changed after kr wrote it; restore it or remove \
                 it, then {}",
                *path,
                SETUP_ACTION
            )),
            Self::Foreign => Some(shown!(
                "{} is a service definition kr did not write, under the label this environment's \
                 daemon has; remove it, then {}",
                *path,
                SETUP_ACTION
            )),
            Self::Outdated => Some(shown!(
                "the service definition {} is unchanged since kr wrote it, and this release would \
                 write it differently: kr wrote it for other paths, or an earlier release wrote \
                 it; {} to write it again",
                *path,
                SETUP_ACTION
            )),
            Self::Earlier => Some(shown!(
                "the service definition {} is an earlier release's; when the daemon stops (a \
                 stop, a restart, an update or a crash), the sessions end with it; {} to write \
                 this release's",
                *path,
                SETUP_ACTION
            )),
            Self::Unrecorded => Some(shown!(
                "the service definition {} is what kr writes, and kr has no record of writing it; \
                 {} to record it",
                *path,
                SETUP_ACTION
            )),
        }
    }
}

/// A definition's file, and how a sentence names it and a file moved aside from it.
enum Place<'a> {
    /// The file this installation writes the definition to, which kr derives from the home
    /// directory and the environment: a sentence says it whole.
    Derived(&'a Path),
    /// A file only the record names: a sentence names the record, which the person can read,
    /// rather than repeat a path read back from it.
    Recorded {
        /// The file.
        path: &'a Path,
        /// The record, as a sentence says it.
        record: Shown,
    },
}

impl<'a> Place<'a> {
    /// The file the record names, which is [`Place::Derived`] where it is `derived`, the file this
    /// installation writes the definition to.
    fn recorded(path: &'a Path, derived: Option<&Path>, environment: &EnvironmentPaths) -> Self {
        if derived == Some(path) {
            Self::Derived(path)
        } else {
            Self::Recorded {
                path,
                record: Record::said(environment),
            }
        }
    }

    /// The file.
    fn path(&self) -> &'a Path {
        match self {
            Self::Derived(path) | Self::Recorded { path, .. } => path,
        }
    }

    /// The file, as a sentence says it.
    fn said(&self) -> Shown {
        match self {
            Self::Derived(path) => Shown::root(path),
            Self::Recorded { record, .. } => shown!("the file the record {} names", *record),
        }
    }

    /// A file moved aside from it, as a sentence says it: whole where the file is said whole,
    /// since its name is made from the file's, and otherwise by where it is.
    fn aside(&self, aside: &Path) -> Shown {
        match self {
            Self::Derived(_) => Shown::root(aside),
            Self::Recorded { .. } => {
                Shown::said("beside that file, under a name that ends in .kr-moving")
            }
        }
    }
}

/// Compares the file at `path` with what kr recorded writing there and with what this
/// installation writes now, `expected`.
///
/// kr writes a definition owner-only, as a regular file, so anything else at the path, a link or a
/// file others may write, is not what kr wrote.
fn state(path: &Path, record: Option<&Record>, expected: &Definition) -> State {
    let bytes = match kr_ipc::paths::read_owner_only_file(path, READ_LIMIT) {
        Ok(None) => return State::Missing,
        Ok(Some(bytes)) => bytes,
        Err(_) if record.is_some() => return State::Changed,
        Err(_) => return State::Foreign,
    };
    let current = expected.path == path && bytes == expected.contents.as_bytes();
    match record {
        Some(record) if bytes == record.contents.as_bytes() => {
            if current {
                State::Matches
            } else if is_an_earlier_releases_unit(path, record, expected) {
                // Remove at the full release: its page asks for a fresh installation, and no earlier text is then supported.
                State::Earlier
            } else {
                State::Outdated
            }
        }
        Some(_) => State::Changed,
        None if current => State::Unrecorded,
        None => State::Foreign,
    }
}

/// Whether a unit that equals its record is the one an earlier release wrote, and nobody changed,
/// for this installation: a systemd unit at the path this installation derives, the record's manager
/// and label being the expected ones, the record carrying no boot section, and the record's text
/// being this release's text without the one fixed line that no earlier release wrote. Anything
/// else that differs from this release's text stays outdated.
fn is_an_earlier_releases_unit(path: &Path, record: &Record, expected: &Definition) -> bool {
    expected.manager == Manager::Systemd
        && expected.path == path
        && record.manager == expected.manager
        && record.label == expected.label
        && record.domain == expected.domain
        && !record.boots()
        && platform::earlier_text(expected).is_some_and(|earlier| earlier == record.contents)
}

/// What moving a definition aside for a check found.
#[derive(PartialEq, Eq)]
enum Moved {
    /// Nothing was there.
    Nothing,
    /// What is there is not a regular file, so it is not what kr wrote, and it was not moved.
    NotRegular,
    /// The file is at this name beside where it was.
    Aside(PathBuf),
}

impl std::fmt::Debug for Moved {
    /// What was done with the file in the way. Never where it was put, which is a path.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Nothing => formatter.write_str("Nothing"),
            Self::NotRegular => formatter.write_str("NotRegular"),
            Self::Aside(_) => formatter.write_str("Aside(..)"),
        }
    }
}

/// Moves the regular file at `place` to a name of its own beside it, so that what is checked next
/// is exactly what will be replaced or removed.
///
/// On Windows the rename is tried again while another program holds the file, as
/// [`kr_flush::retry_while_held`] says, and what is at the name is looked at again before every
/// attempt: something other than a regular file that takes the name while the rename waits is
/// never moved.
fn move_aside(place: &Place<'_>) -> std::result::Result<Moved, Shown> {
    let path = place.path();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let aside = path.with_file_name(format!(".{name}.{}.kr-moving", kr_ipc::new_uuid()));
    // What a look before an attempt decided instead of a move, when it decided.
    let mut looked = None;
    let moved = kr_flush::retry_while_held(|| match std::fs::symlink_metadata(path) {
        Ok(about) if about.file_type().is_file() => std::fs::rename(path, &aside),
        Ok(_) => {
            looked = Some(Ok(Moved::NotRegular));
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            looked = Some(Ok(Moved::Nothing));
            Ok(())
        }
        Err(error) => {
            looked = Some(Err(shown!(
                "{} could not be read: {}",
                place.said(),
                Shown::io(&error)
            )));
            Ok(())
        }
    });
    if let Some(looked) = looked {
        return looked;
    }
    match moved {
        Ok(()) => Ok(Moved::Aside(aside)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Moved::Nothing),
        Err(error) => Err(shown!(
            "{} could not be moved: {}",
            place.said(),
            Shown::io(&error)
        )),
    }
}

/// Puts a file moved aside back where it was, unless something has taken its place since, and
/// says where it is otherwise.
///
/// It goes back by a publication that never replaces, so a file written there meanwhile is never
/// replaced: a link elsewhere, and on Windows a rename that does not replace, tried again while
/// another program holds the file, since a file given its name by a link there can be held by the
/// system for a minute and more. What was moved is left where it is when it is no longer a regular
/// file, which is what something replacing it in the moment before it was moved leaves; it is
/// looked at before every attempt, since on Windows the name it was moved to can be taken while the
/// publication waits.
fn put_back(aside: &Path, place: &Place<'_>) -> std::result::Result<(), Shown> {
    let mut irregular = false;
    let put = kr_flush::retry_while_held(|| {
        if !std::fs::symlink_metadata(aside).is_ok_and(|about| about.file_type().is_file()) {
            irregular = true;
            return Ok(());
        }
        kr_flush::publish_without_replacing(aside, place.path())
    });
    if irregular {
        return Err(shown!(
            "it is at {}, because it is not a regular file and kr puts back only what it can link",
            place.aside(aside)
        ));
    }
    put.and_then(|()| match std::fs::remove_file(aside) {
        // On Windows the publication took the name it was moved to already.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    })
    .map_err(|error| {
        shown!(
            "it is at {}, because it could not be put back at {}: {}",
            place.aside(aside),
            place.said(),
            Shown::io(&error)
        )
    })
}

/// Whether a file moved aside is exactly `contents`, read as kr writes a definition: owner-only
/// and regular.
fn moved_is(aside: &Path, contents: &str) -> bool {
    kr_ipc::paths::read_owner_only_file(aside, READ_LIMIT)
        .is_ok_and(|bytes| bytes.as_deref() == Some(contents.as_bytes()))
}

/// What the service start has on this host for an environment, for a person to read.
#[derive(Clone, PartialEq, Eq)]
pub struct Inspection {
    /// The manager.
    pub manager: Manager,
    /// The label.
    pub label: String,
    /// The launchd domain the definition is, or would be, loaded into.
    pub domain: Option<String>,
    /// Where the definition is, or belongs.
    pub path: PathBuf,
    /// Where it is, as a sentence says it.
    pub said: Shown,
    /// What the file there is.
    pub state: State,
    /// Whether kr recorded writing it.
    pub recorded: bool,
    /// Whether the recorded unit carries the boot choice.
    pub boot: bool,
    /// Whether the manager, asked now, says that the unit is enabled, or why it could not be asked.
    /// Only asked where the boot choice is recorded: a record alone says what was chosen, not what
    /// the manager holds. A manager that did not answer is no "not enabled".
    pub boot_enabled: std::result::Result<bool, Shown>,
    /// Whether the host's keys record, read now, names another place than the owner-only directory:
    /// a later first start chose the keyring. A boot unit then cannot open the keys before someone
    /// signs in. Only asked where the boot choice is recorded, and true only where the record was
    /// read: a record that cannot be read says nothing of where the keys are.
    pub boot_keys_moved: bool,
}

impl Inspection {
    /// The inspection as a command's `--json` output reports it: the label and the domain as this
    /// program writes them, and the definition's place as a sentence says it. The member `boot`
    /// is there only where the boot choice is.
    #[must_use]
    pub fn json(&self) -> crate::output::Document {
        let mut document = crate::output::Document::new()
            .with("manager", self.manager.as_str())
            .with("label", label_said(&self.label))
            .with("domain", self.domain.as_deref().map(domain_said))
            .with("path", self.said.clone())
            .with("state", self.state.as_str())
            .with("recorded", self.recorded);
        if self.boot {
            document.set("boot", true);
            // `boot_enabled` is null where the manager could not be asked, with the reason beside
            // it, as the definition says why it could not be established.
            document.set("boot_enabled", self.boot_enabled.as_ref().ok().copied());
            document.set(
                "boot_enabled_unread",
                self.boot_enabled.as_ref().err().cloned(),
            );
            document.set("boot_keys_moved", self.boot_keys_moved);
        }
        document
    }

    /// The inspection as a sentence for a person.
    #[must_use]
    pub fn describe(&self) -> Shown {
        let job = match &self.domain {
            Some(domain) => shown!(
                "the job {} in {}",
                label_said(&self.label),
                domain_said(domain)
            ),
            None => shown!("the unit {}.service", label_said(&self.label)),
        };
        let found = self
            .state
            .trouble(&self.said)
            .unwrap_or_else(|| shown!("defined in {}, which matches what kr wrote", self.said));
        let boot = match (self.boot, &self.boot_enabled) {
            (true, Ok(true)) => Shown::said(
                " It is enabled, so the user's service manager starts it when that manager starts.",
            ),
            (true, Ok(false)) => Shown::said(
                " The boot start is chosen, but the manager does not say that the unit is enabled, \
                 so nothing starts it when the manager starts; kr host startup --set service \
                 --boot enables it.",
            ),
            (true, Err(why)) => shown!(
                " The boot start is chosen, but kr could not read whether the unit is enabled, so \
                 it could not read whether the host starts at boot: {}",
                *why
            ),
            (false, _) => Shown::said(""),
        };
        let keys = if self.boot && self.boot_keys_moved {
            " The record of where the host keeps its keys no longer names the owner-only directory, \
             so the unit cannot open the keys when the system starts; kr host startup --set \
             service takes the boot start back."
        } else {
            ""
        };
        shown!(
            "{} starts {}; {}{}{}",
            self.manager.as_str(),
            job,
            found,
            boot,
            keys
        )
    }
}

/// Inspects what the service start has for an environment: the recorded definition, or, where
/// `selected` says the service start is chosen and nothing is recorded, where one would be. The
/// domain is the one the environment's default execution profile implies now. An environment with
/// neither a record nor the choice has nothing to inspect, and nothing is changed either way.
///
/// Returns none when there is nothing to inspect, and why not when what is there cannot be
/// established.
#[must_use]
pub fn inspect(
    environment: &EnvironmentPaths,
    selected: bool,
) -> Option<std::result::Result<Inspection, Shown>> {
    let record = match Record::read(environment) {
        Ok(record) => record,
        Err(why) => return Some(Err(why)),
    };
    let manager = platform::MANAGER?;
    if record.is_none() && !selected {
        return None;
    }
    let expected = match platform::domain_for(environment)
        .and_then(|domain| Definition::write_for(environment, domain))
    {
        Ok(expected) if record.as_ref().is_some_and(Record::boots) => expected.with_boot(),
        Ok(expected) => expected,
        Err(error) => return Some(Err(shown!("{}", error))),
    };
    let path = record
        .as_ref()
        .map_or_else(|| expected.path.clone(), |record| record.path.clone());
    let said = Place::recorded(&path, Some(&expected.path), environment).said();
    // The manager is asked, once and within its bound, where the record has the boot choice.
    #[cfg(target_os = "linux")]
    let boot_enabled: std::result::Result<bool, Shown> = match record.as_ref() {
        Some(record) if record.boots() => platform::enabled_read(record),
        _ => Ok(false),
    };
    #[cfg(not(target_os = "linux"))]
    let boot_enabled: std::result::Result<bool, Shown> = Ok(false);
    Some(Ok(Inspection {
        manager: record.as_ref().map_or(manager, |record| record.manager),
        label: label(environment),
        domain: record
            .as_ref()
            .map_or_else(|| expected.domain.clone(), |record| record.domain.clone()),
        state: state(&path, record.as_ref(), &expected),
        said,
        path,
        recorded: record.is_some(),
        boot: record.as_ref().is_some_and(Record::boots),
        boot_enabled,
        boot_keys_moved: record.as_ref().is_some_and(Record::boots)
            && Keys::of(environment) == Keys::Keyring,
    }))
}

/// What `kr host startup --set service` did.
pub struct Installed {
    /// What a person should know about what the manager holds.
    pub notes: Vec<Line>,
}

/// Notes in this program's own words, as lines for the person.
fn told(notes: Vec<Shown>) -> impl Iterator<Item = Line> {
    notes
        .into_iter()
        .map(|note| crate::stdout_line!("{}", note))
}

/// What the setup tells a person when the user manager applies drop-ins to the definition, which
/// it names `said`, besides it: each drop-in by its path, as the manager listed it. The setup is
/// asked to name them, so they are content the person asked for, which no failure repeats.
#[cfg(any(target_os = "linux", test))]
fn applied_drop_ins(said: Shown, drop_ins: &[PathBuf]) -> Line {
    let paths = drop_ins
        .iter()
        .map(|drop_in| kr_client::shown::spelled(drop_in))
        .collect::<Vec<_>>()
        .join(", ");
    crate::stdout_line!(
        "the user manager runs {} as kr wrote it, and applies what else these drop-ins set for \
         it: {}",
        said,
        crate::output::Asked::text(crate::output::Request::Startup, &paths)
    )
}

/// Writes the definition of an environment's daemon, records it, and has the manager take it.
///
/// Nothing is written over a definition kr did not write or one changed since it did, and neither
/// the command nor the manager starts the daemon here. The caller holds the environment's service
/// lock, which is why it is asked for. `permit` is the release's leave to write the record at the
/// version this build writes it ([`WRITTEN`]), asked for before anything is changed.
///
/// # Errors
///
/// Returns [`CliError::Usage`] when this host has no service manager to write for, and when a
/// definition kr may not replace is where this one belongs, both with nothing written; and what
/// failed otherwise, with what was written left recorded for `--clear`.
///
/// With `boot` the unit also carries an install section, and the manager is asked to enable it
/// once it has read the unit: nothing is written where the boot choice is refused ([`boot_refusal`]
/// says when). Without `boot`, a unit that carried the choice is replaced by the plain one, and its
/// enable is taken back first.
pub fn install(
    environment: &EnvironmentPaths,
    _held: &Lock,
    permit: &Permit<'_>,
    boot: bool,
) -> Result<Installed> {
    permit.require(&WRITTEN)?;
    if boot
        && let Some(why) = boot_refusal(
            crate::linger::account_number(),
            cfg!(target_os = "linux"),
            Keys::of(environment),
        )
    {
        return Err(CliError::Usage(why));
    }
    platform::available()?;
    let domain = platform::domain_for(environment)?;
    let mut expected = Definition::write_for(environment, domain)?;
    if boot {
        expected = expected.with_boot();
    }
    // Before a unit is written or enabled: a program, or a folder above it or above the unit, that
    // another account can write would get that account's own program started as this user.
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        crate::writers::refuse_unit(
            Path::new(&expected.program),
            &expected.path,
            home.as_deref(),
            kr_ipc::paths::current_uid(),
        )
        .map_err(CliError::Usage)?;
    }
    let record = Record::read(environment).map_err(CliError::Usage)?;
    if let Some(record) = &record
        && record.path != expected.path
    {
        return Err(CliError::Usage(shown!(
            "the service definition kr wrote for this environment is not {}, where this command \
             would write it, but the file the record {} names; run kr host startup --clear with \
             the home that wrote it first",
            Shown::root(&expected.path),
            Record::said(environment)
        )));
    }
    let place = Place::Derived(&expected.path);
    // What taking back an earlier enable has to say.
    let mut link_notes: Vec<Shown> = Vec::new();
    // First of all, before the unit's record or the unit is written or changed: a record of a link
    // that does not fit what stands now is deleted, so that this installation cannot make it count
    // again.
    #[cfg(target_os = "linux")]
    link_notes.extend(forget_stale_link_record(environment, record.as_ref())?);
    let before = state(&expected.path, record.as_ref(), &expected);
    let refused =
        |state: State| {
            CliError::Usage(state.trouble(&place.said()).unwrap_or_else(|| {
                shown!("the service definition {} is what kr wrote", place.said())
            }))
        };
    match (before, &record) {
        (State::Foreign | State::Changed, _) => return Err(refused(before)),
        (State::Matches | State::Unrecorded, _) => {}
        (State::Missing, _) => {
            if let Some(parent) = expected.path.parent() {
                // Made for this user alone, so that the folders this command makes pass the
                // check of who can write them when it runs again.
                kr_ipc::paths::create_dir_all_owner_only(parent).map_err(|error| {
                    CliError::Ipc(kr_ipc::IpcError::io("create", parent, error))
                })?;
            }
            publish(&expected)?;
        }
        (State::Outdated | State::Earlier, Some(record)) => {
            // An enable the old unit made is taken back while that unit still stands, when the
            // new one does not carry the choice.
            if record.boots() && !expected.boots() {
                link_notes.extend(disable_boot(environment, record)?.unwrap_or_default());
            }
            // The file is moved aside and checked once it is out of the way, so a file changed
            // since it was read above goes back rather than being replaced.
            let aside = match move_aside(&place).map_err(CliError::HostUnavailable)? {
                Moved::Aside(aside) => aside,
                Moved::Nothing => return Err(refused(State::Missing)),
                Moved::NotRegular => return Err(refused(State::Changed)),
            };
            if !moved_is(&aside, &record.contents) {
                return Err(match put_back(&aside, &place) {
                    Ok(()) => refused(State::Changed),
                    Err(where_it_is) => CliError::Usage(shown!(
                        "the service definition {} was changed after kr wrote it; {}",
                        place.said(),
                        where_it_is
                    )),
                });
            }
            if let Err(error) = publish(&expected) {
                if let Err(where_it_is) = put_back(&aside, &place) {
                    return Err(CliError::HostUnavailable(shown!(
                        "{}; the earlier one: {}",
                        error,
                        where_it_is
                    )));
                }
                return Err(error);
            }
            let _ = std::fs::remove_file(&aside);
        }
        (State::Outdated | State::Earlier, None) => return Err(refused(State::Foreign)),
    }
    let mut notes: Vec<Line> = told(link_notes).collect();
    // The job the earlier definition was loaded as, in a domain this one is not loaded into, is
    // left to its domain; the person is told what it is doing.
    if let Some(record) = &record
        && record.target() != expected.target()
    {
        notes.extend(told(platform::release(record)));
    }
    Record::write(environment, &expected)?;
    notes.extend(platform::take(&expected)?);
    #[cfg(target_os = "linux")]
    if expected.boots() {
        // The link this enable makes is the one thing kr takes back: it is recorded only where it
        // is new and points at this unit's file, whatever the enable came to. One that was there
        // before, or points elsewhere, is not kr's.
        let link = link_for(&expected.path);
        let existed = link
            .as_deref()
            .is_some_and(|link| std::fs::symlink_metadata(link).is_ok());
        let enabled = platform::enable(&expected);
        if let Some(link) = link
            && !existed
            && points_at(&link, &expected.path)
            && let Err(error) = LinkRecord::write(environment, &expected.path, &link)
        {
            return Err(take_back_unrecorded_link(&link, &error));
        }
        enabled.map_err(CliError::HostUnavailable)?;
        // The manager's exit status alone does not say that the unit is enabled: its own answer is
        // read once, and the link and its record stand as they are where it does not say so.
        if !platform::enabled_unit(&expected.target(), &expected.target_said()) {
            return Err(CliError::HostUnavailable(shown!(
                "the user's service manager took the call to enable the unit {} and does not show \
                 it as enabled; the link and its record stand as they are, so that the next run \
                 sees what is true",
                expected.target_said()
            )));
        }
        notes.extend(told(vec![Shown::said(
            "the unit is enabled: the user's service manager starts the daemon when that manager \
             starts, at boot where lingering is on (kr host linger shows it) and at login otherwise",
        )]));
    }
    Ok(Installed { notes })
}

/// Takes back the enable that the boot choice made, while the unit's file is still exactly what kr
/// wrote: it removes the one link that the enable made, by the link's own record. Gives what a
/// person should know where it did, and none where it did not. A record without the choice, and a
/// file changed since, are none of its business, and the enable stays as it is.
///
/// # Errors
///
/// Returns [`CliError::HostUnavailable`] when the link could not be removed or the manager not
/// told, with the file and the record left as they were so that the command can be run again.
fn disable_boot(environment: &EnvironmentPaths, record: &Record) -> Result<Option<Vec<Shown>>> {
    if !record.boots() || !moved_is(&record.path, &record.contents) {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    {
        take_back_link(environment, record)
            .map(Some)
            .map_err(CliError::HostUnavailable)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = environment;
        Ok(None)
    }
}

/// Removes the one link the enable made, where the link's record fits the definition's record, and
/// has the manager read its units again. The manager's own `disable` is never asked: it removes
/// every link of the unit, also one that someone else added. A record that does not fit removes
/// nothing, and is deleted, with a sentence that says what was found.
#[cfg(target_os = "linux")]
fn take_back_link(
    environment: &EnvironmentPaths,
    record: &Record,
) -> std::result::Result<Vec<Shown>, Shown> {
    let Some(recorded) = LinkRecord::read(environment) else {
        return Ok(Vec::new());
    };
    let failed = |error: CliError| shown!("{}", error);
    if !recorded.fits(record) {
        LinkRecord::delete(environment).map_err(failed)?;
        return Ok(vec![stale_link_record_said(record)]);
    }
    std::fs::remove_file(&recorded.link).map_err(|error| {
        shown!(
            "the link {} could not be removed: {}",
            Shown::root(&recorded.link),
            Shown::io(&error)
        )
    })?;
    platform::reread()?;
    LinkRecord::delete(environment).map_err(failed)?;
    Ok(Vec::new())
}

/// Publishes a definition where none is, and never over one that appeared meanwhile.
fn publish(definition: &Definition) -> Result<()> {
    kr_ipc::paths::create_new_owner_only_file(&definition.path, definition.contents.as_bytes())
        .map_err(|error| {
            CliError::Usage(shown!(
                "the service definition {} could not be written, and whatever is there now is \
                 left as it is: {}",
                Shown::root(&definition.path),
                Shown::ipc(&error)
            ))
        })
}

/// What removing the service start's definition did.
#[derive(Default)]
pub struct Removal {
    /// Every file removed.
    pub removed: Vec<PathBuf>,
    /// Every file left where it was, and why.
    pub left: Vec<(PathBuf, Shown)>,
    /// What a person should know about what the manager still holds.
    pub notes: Vec<Line>,
}

/// Removes exactly what `kr host startup --set service` wrote for an environment, and its record,
/// without ending a daemon the manager is running.
///
/// An environment with no record has nothing of the service start's to remove. A definition
/// changed after kr wrote it is no longer kr's to remove, and is left, with its record gone. The
/// manager is not asked to do anything: what it holds is left to it, and the person is told. The
/// caller holds the environment's service lock, which is why it is asked for.
///
/// # Errors
///
/// Returns [`CliError::Usage`] when the record cannot be read, and what failed while removing.
pub fn remove(environment: &EnvironmentPaths, _held: &Lock) -> Result<Removal> {
    let Some(record) = Record::read(environment).map_err(CliError::Usage)? else {
        #[cfg(target_os = "linux")]
        return forget_link_without_unit(environment);
        #[cfg(not(target_os = "linux"))]
        return Ok(Removal::default());
    };
    // Said whole where it is the file this installation writes the definition to, which is where
    // kr wrote it unless the home directory has changed since.
    let derived = platform::definition_path(&label(environment)).ok();
    let place = Place::recorded(&record.path, derived.as_deref(), environment);
    let mut removal = Removal::default();
    // The enable of the boot choice is taken back first, while the unit's file still stands.
    #[cfg(target_os = "linux")]
    match disable_boot(environment, &record)? {
        Some(taken) => removal.notes.extend(told(taken)),
        None if record.boots() => removal.notes.extend(told(vec![shown!(
            "the unit {} was changed after kr wrote it, so its enable is left as it is: \
             systemctl --user disable takes it back",
            record.target_said()
        )])),
        None => {}
    }
    let changed =
        Shown::said("it was changed after kr wrote it, so it is no longer kr's to remove");
    match move_aside(&place).map_err(CliError::HostUnavailable)? {
        Moved::Nothing => {}
        Moved::NotRegular => removal.left.push((record.path.clone(), changed)),
        Moved::Aside(aside) if moved_is(&aside, &record.contents) => {
            std::fs::remove_file(&aside)
                .map_err(|error| CliError::Ipc(kr_ipc::IpcError::io("remove", &aside, error)))?;
            removal.removed.push(record.path.clone());
        }
        Moved::Aside(aside) => match put_back(&aside, &place) {
            Ok(()) => removal.left.push((record.path.clone(), changed)),
            Err(where_it_is) => removal
                .left
                .push((aside, shown!("{}; {}", changed, where_it_is))),
        },
    }
    removal.notes.extend(told(platform::release(&record)));
    let record_file = Record::path(environment);
    std::fs::remove_file(&record_file)
        .map_err(|error| CliError::Ipc(kr_ipc::IpcError::io("remove", &record_file, error)))?;
    removal.removed.push(record_file);
    removal.notes.extend(told(platform::forget(&record)));
    // Every link of the unit that stands now is one that kr did not make, or did not record.
    #[cfg(target_os = "linux")]
    removal.notes.extend(told(links_left(&record.path)));
    Ok(removal)
}

/// What removing does where there is no record of a unit: a record of a link with no record of the
/// unit names nothing that kr may remove, so it is deleted, with a sentence that says so.
#[cfg(target_os = "linux")]
fn forget_link_without_unit(environment: &EnvironmentPaths) -> Result<Removal> {
    let mut removal = Removal::default();
    if LinkRecord::read(environment).is_some() {
        LinkRecord::delete(environment)?;
        removal
            .notes
            .extend(told(vec![link_record_without_unit_said()]));
    }
    Ok(removal)
}

/// The enable made `link` and its record could not be written: the link is removed again, so that
/// no link stands that kr holds no record of, and the command fails with what happened. Where the
/// link cannot be removed either, the words name it and say that kr holds no record of it.
#[cfg(target_os = "linux")]
fn take_back_unrecorded_link(link: &Path, why: &CliError) -> CliError {
    match std::fs::remove_file(link) {
        Ok(()) => {
            // The manager reads its units again; a failure of that read changes nothing here.
            let _ = platform::reread();
            CliError::HostUnavailable(shown!(
                "the enable made the link {} and its record could not be written ({}), so kr \
                 removed it again: the unit is not enabled",
                Shown::root(link),
                *why
            ))
        }
        Err(error) => CliError::HostUnavailable(shown!(
            "the enable made the link {}, its record could not be written ({}) and the link could \
             not be removed ({}): kr holds no record of it, so remove it yourself",
            Shown::root(link),
            *why,
            Shown::io(&error)
        )),
    }
}

/// What is said, for each link of the unit that `--clear` leaves standing, and why.
#[cfg(target_os = "linux")]
fn links_left(unit: &Path) -> Vec<Shown> {
    let (Some(folder), Some(name)) = (unit.parent(), unit.file_name()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "wants" || extension == "requires")
        })
        .map(|folder| folder.join(name))
        .filter(|link| {
            std::fs::symlink_metadata(link).is_ok_and(|metadata| metadata.file_type().is_symlink())
        })
        .collect();
    found.sort();
    found
        .iter()
        .map(|link| {
            shown!(
                "the link {} of the unit stays: kr holds no record of making it, so it is not \
                 kr's to remove",
                Shown::root(link)
            )
        })
        .collect()
}

/// What is said where a record of the enable's link does not fit the unit's record.
#[cfg(target_os = "linux")]
fn stale_link_record_said(record: &Record) -> Shown {
    shown!(
        "the record of the enable's link did not fit the unit {} (it names another unit file, or \
         its path is no link to this one), so nothing was removed by it and the record is deleted",
        record.target_said()
    )
}

/// What is said where a record of the enable's link stands with no record of the unit.
#[cfg(target_os = "linux")]
fn link_record_without_unit_said() -> Shown {
    Shown::said(
        "a record of an enable's link was found with no record of the unit, so nothing was removed \
         by it and the record is deleted",
    )
}

/// Looks at the record of the enable's link before an installation writes or changes anything: a
/// record that does not fit what stands now (no link, a link to another file, or no record of the
/// unit beside it) is deleted, so that an installation cannot make an old record count again and
/// have `--clear` remove a link that another party made. Gives the sentence that says so.
#[cfg(target_os = "linux")]
fn forget_stale_link_record(
    environment: &EnvironmentPaths,
    record: Option<&Record>,
) -> Result<Option<Shown>> {
    let Some(recorded) = LinkRecord::read(environment) else {
        return Ok(None);
    };
    let said = match record {
        Some(record) if recorded.fits(record) => return Ok(None),
        Some(record) => stale_link_record_said(record),
        None => link_record_without_unit_said(),
    };
    LinkRecord::delete(environment)?;
    Ok(Some(said))
}

/// Why `kr new` did not have the manager start the daemon.
#[derive(Debug)]
pub enum Refusal {
    /// The service start is not set up as it has to be: what is wrong, and the setup action.
    NotSetUp(Shown),
    /// The manager could not be asked, or refused at once: its command could not be run, or it ran
    /// and ended with a failure. Nothing was asked of the manager that it may still be doing.
    Failed(Shown),
    /// The manager was asked to start the daemon and did not answer within its bound: the request
    /// may still be carried out.
    NoAnswer(Shown),
}

impl Refusal {
    /// Whether the manager was asked to start the daemon and did not answer in time, so that the
    /// daemon may still start.
    #[must_use]
    pub const fn may_still_start(&self) -> bool {
        matches!(self, Self::NoAnswer(_))
    }
}

/// A daemon the manager was asked to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The manager.
    pub manager: Manager,
    /// The process it runs the daemon as, when it said.
    pub pid: Option<u32>,
    /// Whether the manager's own policy for the job was read, when it was asked, and holds no
    /// restart: the daemon it runs is not started again when it ends. False where the policy was
    /// not read, or may start the daemon again: a unit's drop-in can set `Restart`, and launchd can
    /// hold a job that was loaded with `KeepAlive`. A unit that another unit starts by name is not
    /// read, and neither are the other launchd keys that start a job (`StartInterval`,
    /// `StartCalendarInterval`, `StartOnMount`, `WatchPaths`, `QueueDirectories`, `Sockets`,
    /// `MachServices`, `LaunchEvents`).
    pub no_restart: bool,
}

/// A definition checked for a start request, with the environment's lock held until the request
/// has been made.
pub struct Verified {
    record: Record,
    expected: Definition,
    /// The earlier release's unit's file, as a sentence says it, where the checked definition is
    /// one.
    earlier: Option<Shown>,
    _lock: Lock,
}

/// Checks the definition kr wrote for an environment before `kr new` asks the manager to start
/// the daemon from it, and holds the environment's lock until it has.
///
/// One that is not exactly what kr recorded writing and what this installation writes now, in the
/// domain the environment's default execution profile implies, is a refusal with the setup action,
/// and so is a manager holding anything under its label but that definition. A unit that an
/// earlier release wrote, and nobody changed, is not: the start goes on, and
/// [`Verified::earlier_release`] says so to a caller that has to refuse it. Nothing is written or
/// started, the daemon's log included.
///
/// # Errors
///
/// Returns the refusal.
pub fn verify(environment: &EnvironmentPaths) -> std::result::Result<Verified, Refusal> {
    let not_set_up = || {
        Refusal::NotSetUp(shown!(
            "startup.controller is service and no service definition was written for this \
             environment; {}",
            SETUP_ACTION
        ))
    };
    let read = || {
        Record::read(environment)
            .map_err(|why| Refusal::NotSetUp(shown!("{}; {}", why, SETUP_ACTION)))
    };
    // An environment that never had a definition written has no lock file to take either.
    read()?.ok_or_else(not_set_up)?;
    let lock = Lock::take(environment).map_err(Refusal::Failed)?;
    let record = read()?.ok_or_else(not_set_up)?;
    if platform::MANAGER != Some(record.manager) {
        return Err(Refusal::NotSetUp(shown!(
            "the service definition kr recorded is for {}, which this host does not start \
             daemons with; {}",
            record.manager.as_str(),
            SETUP_ACTION
        )));
    }
    let expected = platform::domain_for(environment)
        .and_then(|domain| Definition::write_for(environment, domain))
        .map(|expected| {
            if record.boots() {
                expected.with_boot()
            } else {
                expected
            }
        })
        .map_err(|error| Refusal::NotSetUp(shown!("{}; {}", error, SETUP_ACTION)))?;
    let found = state(&record.path, Some(&record), &expected);
    let place = Place::recorded(&record.path, Some(&expected.path), environment);
    let earlier = (found == State::Earlier).then(|| place.said());
    if earlier.is_none()
        && let Some(trouble) = found.trouble(&place.said())
    {
        return Err(Refusal::NotSetUp(trouble));
    }
    // What the manager holds, last: it has to be this definition, or nothing yet.
    platform::check(&record, &expected)?;
    Ok(Verified {
        record,
        expected,
        earlier,
        _lock: lock,
    })
}

impl Verified {
    /// The file of the unit, as a sentence says it, where the checked definition is an earlier
    /// release's unit. A start goes on from it. A caller that stops the daemon first has to say
    /// that the stop ends the sessions: the unit does not end the daemon alone.
    #[must_use]
    pub fn earlier_release(&self) -> Option<&Shown> {
        self.earlier.as_ref()
    }

    /// The manager that the checked definition is for, which a start request is made to.
    #[must_use]
    pub const fn manager(&self) -> Manager {
        self.record.manager
    }

    /// Asks the manager to start the daemon from the checked definition, loading it first where
    /// the manager holds nothing under its label, and lets go of the environment's lock.
    ///
    /// A daemon the manager is already running is the one it reports.
    ///
    /// # Errors
    ///
    /// Returns the refusal.
    pub fn start(self) -> std::result::Result<Asked, Refusal> {
        platform::start(&self.record, &self.expected)
    }
}

/// A path as the text a definition names it by: UTF-8, absolute, with no control character and no
/// space at either end, which is every path either manager can be told exactly.
fn text(path: &Path) -> Result<&str> {
    let refused = |why: &'static str| {
        CliError::Usage(shown!(
            "{} cannot be written into a service definition: {}",
            Shown::root(path),
            why
        ))
    };
    let text = path.to_str().ok_or_else(|| refused("it is not UTF-8"))?;
    if !path.is_absolute() {
        return Err(refused("it is not absolute"));
    }
    if text.chars().any(char::is_control) {
        return Err(refused("it holds a control character"));
    }
    if text.trim() != text {
        return Err(refused("it starts or ends with a space"));
    }
    Ok(text)
}

/// Why a command put to the service manager gave no answer.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug)]
struct Unanswered {
    /// What happened, as a sentence says it.
    why: Shown,
    /// Whether the command was run and did not answer within its bound: the manager was asked. A
    /// command that could not be run, or whose answer could not be read, did not ask it.
    timed_out: bool,
    /// Whether the program is not installed: the one reason that is no failure of a manager that is
    /// there. A build for tests that refuses to start the tool counts as the program not being there.
    /// Only the Linux reader of the manager's answer asks.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    not_installed: bool,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Unanswered {
    fn not_asked(why: Shown) -> Self {
        Self {
            why,
            timed_out: false,
            not_installed: false,
        }
    }

    fn not_installed(why: Shown) -> Self {
        Self {
            not_installed: true,
            ..Self::not_asked(why)
        }
    }

    /// What a start request that got no answer is: a manager that was asked and did not answer
    /// may still carry the request out, and one that could not be asked has been asked nothing.
    fn refusal(self) -> Refusal {
        if self.timed_out {
            Refusal::NoAnswer(self.why)
        } else {
            Refusal::Failed(self.why)
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl From<Unanswered> for Shown {
    fn from(unanswered: Unanswered) -> Self {
        unanswered.why
    }
}

/// Runs one command put to the service manager within [`MANAGER_BOUND`], with `environment` set
/// for it, and returns its answer or why there was none. `asked` is the command as a sentence says
/// it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run(
    program: &str,
    arguments: &[&str],
    environment: &[(&str, &std::ffi::OsStr)],
    asked: &Shown,
) -> std::result::Result<std::process::Output, Unanswered> {
    run_within(MANAGER_BOUND, program, arguments, environment, asked)
}

/// [`run`] with the bound given.
///
/// What it prints is read while it runs, so an answer of any size cannot stall it. One that does
/// not answer in time is ended and collected: it is this process's own child.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_within(
    bound: Duration,
    program: &str,
    arguments: &[&str],
    environment: &[(&str, &std::ffi::OsStr)],
    asked: &Shown,
) -> std::result::Result<std::process::Output, Unanswered> {
    // A build with the `testing` feature starts a run's stand-in service manager in the place of
    // `launchctl` when the run names one, and then refuses a command of any service-manager program
    // in a run that names a stand-in or in a marked installation: a substitution that did not
    // happen reaches that second check with the real program.
    #[cfg(feature = "testing")]
    let program = match kr_ipc::testing::manager_stand_in::substituted(Path::new(program)) {
        Ok(program) => program,
        Err(refusal) => {
            return Err(Unanswered::not_installed(shown!(
                "{}: {}",
                *asked,
                Shown::said(refusal)
            )));
        }
    };
    #[cfg(feature = "testing")]
    {
        if let Some(refusal) = kr_ipc::testing::manager_stand_in::refusal_after(&program) {
            return Err(Unanswered::not_installed(shown!(
                "{}: {}",
                *asked,
                Shown::said(refusal)
            )));
        }
    }
    // A build with the `testing` feature does not run a `launchctl` command that changes the
    // manager when the run did not ask for the account's own launchd.
    #[cfg(feature = "testing")]
    {
        if let Some(refusal) = kr_ipc::testing::account_launchd::refusal_given(
            kr_ipc::testing::account_launchd::asked(),
            &program,
            arguments,
        ) {
            return Err(Unanswered::not_installed(shown!(
                "{}: {}",
                *asked,
                Shown::said(refusal)
            )));
        }
    }
    let mut child = std::process::Command::new(program)
        .args(arguments)
        .envs(environment.iter().copied())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| {
            let why = shown!("{} could not be run: {}", *asked, Shown::io(&error));
            if error.kind() == std::io::ErrorKind::NotFound {
                Unanswered::not_installed(why)
            } else {
                Unanswered::not_asked(why)
            }
        })?;
    let readers = child
        .stdout
        .take()
        .map(aside)
        .transpose()
        .and_then(|printed| Ok((printed, child.stderr.take().map(aside).transpose()?)));
    let (printed, said) = match readers {
        Ok(readers) => readers,
        Err(error) => {
            // This process's own child, not collected yet, so the number is still its.
            let _ = child.kill();
            let _ = child.wait();
            return Err(Unanswered::not_asked(shown!(
                "{}: its answer could not be read: {}",
                *asked,
                Shown::io(&error)
            )));
        }
    };
    let deadline = Instant::now() + bound;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet, so the number is still its.
                let _ = child.kill();
                let _ = child.wait();
                return Err(Unanswered {
                    why: shown!(
                        "{} did not answer within {} seconds",
                        *asked,
                        bound.as_secs()
                    ),
                    timed_out: true,
                    not_installed: false,
                });
            }
        }
    };
    // The command ended on its own; a program it started may still hold a pipe, so a reader is
    // waited for a short time only.
    let joined = |reader: Option<crate::child_output::Collected>| {
        reader
            .map(|reader| reader.finish(crate::child_output::GRACE).bytes)
            .unwrap_or_default()
    };
    Ok(std::process::Output {
        status,
        stdout: joined(printed),
        stderr: joined(said),
    })
}

/// Reads a pipe on a thread of its own, keeping at most [`OUTPUT_LIMIT`] bytes of it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn aside(
    pipe: impl std::io::Read + Send + 'static,
) -> std::io::Result<crate::child_output::Collected> {
    crate::child_output::collect(pipe, OUTPUT_LIMIT, "service manager answer")
}

/// What a command that answered with a failure is said to have done: how it ended. What it printed
/// is the manager's own text, which is not repeated; the command, run again, shows it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn refused(asked: &Shown, output: &std::process::Output) -> Shown {
    shown!("{} ended with {}", *asked, output.status)
}

/// Whether two paths name the same file, reading through links where both are there.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn same_file(one: &Path, other: &Path) -> bool {
    match (std::fs::canonicalize(one), std::fs::canonicalize(other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => one == other,
    }
}

#[cfg(target_os = "macos")]
mod platform {
    //! launchd.

    use std::path::{Path, PathBuf};

    use kr_client::shown;
    use kr_client::shown::Shown;
    use kr_ipc::paths::EnvironmentPaths;
    use kr_protocol::identity::WorkerProfile;

    use super::{
        Asked, Definition, Line, Manager, Record, Refusal, SETUP_ACTION, Unanswered, domain_said,
        label_said, refused, run, same_file, text,
    };
    use crate::error::{CliError, Result};

    /// The manager this platform's definitions are for.
    pub(super) const MANAGER: Option<Manager> = Some(Manager::Launchd);

    const LAUNCHCTL: &str = "/bin/launchctl";

    /// What `launchctl print` exits with for a domain that does not exist.
    const NO_SUCH_DOMAIN: i32 = 112;

    /// What `launchctl print` exits with for a job the domain does not have.
    const NOT_LOADED: i32 = 113;

    /// launchd is always there; what it needs is the domain, and that is asked when it is chosen.
    ///
    /// A build with the `testing` feature refuses where the run did not ask for the account's own
    /// launchd, before a definition is written: the file is loaded by launchd at the next login. A
    /// run that names a stand-in service manager needs no such ask, since it reaches no launchd.
    pub(super) fn available() -> Result<()> {
        #[cfg(feature = "testing")]
        {
            if !kr_ipc::testing::account_launchd::asked()
                && !kr_ipc::testing::manager_stand_in::names_a_stand_in()
            {
                return Err(CliError::Usage(Shown::said(
                    kr_ipc::testing::account_launchd::REFUSAL,
                )));
            }
        }
        Ok(())
    }

    /// What a definition carries of the run's asking for the account's own launchd: under the
    /// `testing` feature, the variable with the value `1` when the run asked, so that the daemon the
    /// service starts asks too, and nothing otherwise. No shipped build writes it.
    #[cfg(feature = "testing")]
    pub(super) fn asked_entries(asked: bool) -> String {
        if asked {
            format!(
                "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>{}</key>\n\t\t<string>1</string>\n\t</dict>\n",
                kr_ipc::testing::account_launchd::VARIABLE
            )
        } else {
            String::new()
        }
    }

    /// The domain the environment's default execution profile implies: the graphical domain for a
    /// host whose sessions are desktop-bound, the background domain for a headless one.
    ///
    /// The profile is the one the configuration document chooses, or else the one the platform
    /// establishes, read here the way the daemon reads it.
    pub(super) fn domain_for(environment: &EnvironmentPaths) -> Result<Option<String>> {
        let profile = match kr_controller::config::open(environment).chosen_worker_profile() {
            Some(profile) => profile,
            None => kr_controller::desktop::default_profile(&kr_controller::desktop::current(
                kr_ipc::identity::boot_identity()?,
            )),
        };
        let uid = kr_ipc::paths::current_uid();
        let domain = match profile {
            WorkerProfile::DesktopBound => format!("gui/{uid}"),
            WorkerProfile::HeadlessUser => format!("user/{uid}"),
        };
        let asked = shown!("launchctl print {}", domain_said(&domain));
        match run(LAUNCHCTL, &["print", &domain], &[], &asked) {
            Ok(output) if output.status.success() => Ok(Some(domain)),
            Ok(output) => Err(CliError::Usage(shown!(
                "this environment's sessions are {} by default, so its daemon belongs in {}, and \
                 launchd has no such domain here: {}",
                profile.as_str(),
                domain_said(&domain),
                refused(&asked, &output)
            ))),
            Err(unanswered) => Err(CliError::HostUnavailable(unanswered.into())),
        }
    }

    /// The session type a job in `domain` loads into.
    fn session_type(domain: &str) -> &'static str {
        if domain.starts_with("gui/") {
            "Aqua"
        } else {
            "Background"
        }
    }

    /// Where the job definition labelled `label` is written: the user's LaunchAgents directory.
    pub(super) fn definition_path(label: &str) -> Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or_else(|| {
                CliError::Usage(Shown::said(
                    "HOME is not set to a directory, so there is no LaunchAgents directory to \
                     write the definition in",
                ))
            })?;
        Ok(home
            .join("Library/LaunchAgents")
            .join(format!("{label}.plist")))
    }

    /// Writes the job definition.
    pub(super) fn render(
        label: &str,
        domain: Option<String>,
        arguments: Vec<String>,
        working_directory: &str,
        log: &str,
    ) -> Result<Definition> {
        let domain = domain.ok_or_else(|| {
            CliError::Usage(Shown::said(
                "a launchd definition is loaded into a domain, and none was named",
            ))
        })?;
        let path = definition_path(label)?;
        let string = |value: &str| format!("\t<string>{}</string>\n", escaped(value));
        let mut contents = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <!-- The KalaReach control daemon, started when a kr command finds none running. \
             kr host startup wrote this file and kr host startup --clear removes it. -->\n\
             <plist version=\"1.0\">\n<dict>\n",
        );
        contents.push_str("\t<key>Label</key>\n");
        contents.push_str(&string(label));
        contents.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
        for argument in &arguments {
            contents.push_str(&format!("\t{}", string(argument)));
        }
        contents.push_str("\t</array>\n");
        contents.push_str("\t<key>RunAtLoad</key>\n\t<false/>\n");
        contents.push_str("\t<key>KeepAlive</key>\n\t<false/>\n");
        contents.push_str("\t<key>LimitLoadToSessionType</key>\n");
        contents.push_str(&string(session_type(&domain)));
        contents.push_str("\t<key>ProcessType</key>\n");
        contents.push_str(&string("Interactive"));
        contents.push_str("\t<key>WorkingDirectory</key>\n");
        contents.push_str(&string(working_directory));
        contents.push_str("\t<key>Umask</key>\n\t<integer>63</integer>\n");
        #[cfg(feature = "testing")]
        contents.push_str(&asked_entries(kr_ipc::testing::account_launchd::asked()));
        contents.push_str("\t<key>StandardOutPath</key>\n");
        contents.push_str(&string(log));
        contents.push_str("\t<key>StandardErrorPath</key>\n");
        contents.push_str(&string(log));
        contents.push_str("</dict>\n</plist>\n");
        text(&path)?;
        Ok(Definition {
            manager: Manager::Launchd,
            label: label.to_owned(),
            domain: Some(domain),
            path,
            contents,
            program: arguments[0].clone(),
            arguments,
            working_directory: working_directory.to_owned(),
        })
    }

    /// No release before this one wrote a job definition that this one writes differently.
    pub(super) fn earlier_text(_definition: &Definition) -> Option<String> {
        None
    }

    /// Text as an XML property list's string holds it.
    fn escaped(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// The process `launchctl kickstart -p` printed, read as the controller reads it: the last
    /// number in the output, so that a sentence naming the process gives it too.
    pub(super) fn kickstart_pid(printed: &[u8]) -> Option<u32> {
        kr_controller::supervision::parse_pid(&String::from_utf8_lossy(printed))
    }

    /// What launchd holds under one target.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Job {
        NotLoaded,
        Loaded(Loaded),
    }

    /// A job launchd holds, as `launchctl print` describes it.
    #[derive(Default, PartialEq, Eq)]
    pub(super) struct Loaded {
        path: Option<PathBuf>,
        program: Option<String>,
        arguments: Vec<String>,
        working_directory: Option<String>,
        pid: Option<u32>,
        /// What the description says of keeping the job alive: some true where its properties line
        /// holds `keepalive` or a field's name holds it, some false where it lists its properties
        /// and `keepalive` is none of them, none where it lists no properties, so that nothing is
        /// known.
        keep_alive: Option<bool>,
    }

    kr_client::debug_fields!(Loaded { pid });

    impl Loaded {
        /// Everything read of the job, part by part, for the tests that hold the reading to what
        /// launchd printed.
        #[cfg(test)]
        pub(super) fn parts(&self) -> String {
            format!(
                "{:?} {:?} {:?} {:?} {:?}",
                self.path, self.program, self.arguments, self.working_directory, self.pid
            )
        }
    }

    impl Loaded {
        /// Reads what `launchctl print <domain>/<label>` printed for a loaded job.
        ///
        /// The job's own fields are at the first level of the description, one tab in; its
        /// arguments are the lines two tabs in under `arguments = {`.
        pub(super) fn read(printed: &str) -> Self {
            let mut loaded = Self::default();
            let mut in_arguments = false;
            for line in printed.lines() {
                if in_arguments {
                    match line.strip_prefix("\t\t") {
                        Some(argument) => loaded.arguments.push(argument.to_owned()),
                        None => in_arguments = false,
                    }
                    continue;
                }
                let Some((name, value)) = line.strip_prefix('\t').and_then(|field| {
                    (!field.starts_with('\t'))
                        .then(|| field.split_once(" = "))
                        .flatten()
                }) else {
                    continue;
                };
                match name {
                    "path" => loaded.path = Some(PathBuf::from(value)),
                    "program" => loaded.program = Some(value.to_owned()),
                    "working directory" => loaded.working_directory = Some(value.to_owned()),
                    "pid" => loaded.pid = value.trim().parse().ok(),
                    "arguments" if value == "{" => in_arguments = true,
                    "properties" => {
                        let kept = value.to_ascii_lowercase().contains("keepalive");
                        loaded.keep_alive = Some(kept || loaded.keep_alive == Some(true));
                    }
                    _ if name.to_ascii_lowercase().contains("keepalive") => {
                        loaded.keep_alive = Some(true);
                    }
                    _ => {}
                }
            }
            loaded
        }

        /// Whether launchd said that it does not keep the job alive: its description lists its
        /// properties, and `keepalive` is none of them. A description that lists none says nothing,
        /// and launchd may start the job again.
        pub(super) fn without_restart(&self) -> bool {
            self.keep_alive == Some(false)
        }

        /// What launchd would run otherwise than `definition` says, in words of kr's own: another
        /// program, other arguments or another working directory. Nothing, when it would run
        /// exactly that.
        fn differences(&self, definition: &Definition) -> Vec<&'static str> {
            let mut differences = Vec::new();
            if self.program.as_deref() != Some(definition.program.as_str()) {
                differences.push("another program");
            }
            if self.arguments != definition.arguments {
                differences.push("other arguments");
            }
            if !self.working_directory.as_deref().is_some_and(|directory| {
                same_file(
                    Path::new(directory),
                    Path::new(&definition.working_directory),
                )
            }) {
                differences.push("another working directory");
            }
            differences
        }

        /// Whether it was loaded from the file at `path`.
        fn from(&self, path: &Path) -> bool {
            self.path
                .as_deref()
                .is_some_and(|from| same_file(from, path))
        }
    }

    /// What launchd holds under `target`, which a sentence names as `said`.
    fn job(target: &str, said: &Shown) -> std::result::Result<Job, Shown> {
        let asked = shown!("launchctl print {}", *said);
        let output = run(LAUNCHCTL, &["print", target], &[], &asked)?;
        match output.status.code() {
            Some(0) => Ok(Job::Loaded(Loaded::read(&String::from_utf8_lossy(
                &output.stdout,
            )))),
            Some(NO_SUCH_DOMAIN | NOT_LOADED) => Ok(Job::NotLoaded),
            _ => Err(refused(&asked, &output)),
        }
    }

    /// Loads the definition at `path` into `domain`. The path is where this installation writes the
    /// definition, which the check before a start request finds the record to name as well.
    fn load(domain: &str, path: &Path) -> std::result::Result<(), Shown> {
        let asked = shown!(
            "launchctl bootstrap {} {}",
            domain_said(domain),
            Shown::root(path)
        );
        let output = run(
            LAUNCHCTL,
            &["bootstrap", domain, &path.display().to_string()],
            &[],
            &asked,
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(refused(&asked, &output))
        }
    }

    /// Why what launchd holds under a definition's label is not exactly that definition, when it is
    /// not: another definition's job, or an earlier form of this one. Either way the remedy is the
    /// person's own `launchctl bootout`, which also ends any daemon the job runs, so kr names it
    /// and does not run it. What launchd printed about the job is not repeated: `launchctl print`
    /// shows it.
    fn held_otherwise(loaded: &Loaded, definition: &Definition) -> Option<Shown> {
        let target = definition.target_said();
        let remedy = shown!(
            "launchctl bootout {} removes it, and ends the daemon it runs if it runs one",
            target
        );
        if !loaded.from(&definition.path) {
            return Some(shown!(
                "launchd holds a job labelled {} in {} from a definition other than the one kr \
                 wrote, {}; launchctl print {} names that definition, and {}",
                label_said(&definition.label),
                domain_said(definition.domain.as_deref().unwrap_or_default()),
                Shown::root(&definition.path),
                target,
                remedy
            ));
        }
        let differences = loaded.differences(definition);
        if differences.is_empty() {
            return None;
        }
        let process = loaded.pid.map_or_else(
            || Shown::said(""),
            |pid| shown!(", which runs as process {}", pid),
        );
        Some(shown!(
            "launchd holds an earlier form of {}{}, with {} than the definition kr wrote; \
             launchctl print {} shows what it runs, and {}",
            target,
            process,
            Shown::joined(differences.into_iter().map(Shown::said), " and "),
            target,
            remedy
        ))
    }

    /// That launchd holds exactly `definition` once it has been loaded, or what it holds instead.
    pub(super) fn loaded_as_written(
        found: &Job,
        definition: &Definition,
    ) -> std::result::Result<(), Shown> {
        let why = match found {
            Job::Loaded(loaded) => match held_otherwise(loaded, definition) {
                None => return Ok(()),
                Some(why) => why,
            },
            Job::NotLoaded => Shown::said("it holds nothing under that label"),
        };
        Err(shown!(
            "launchd does not hold the definition just loaded as {}: {}",
            definition.target_said(),
            why
        ))
    }

    /// Has launchd hold the definition just written, with the environment's service lock held: it is
    /// loaded where launchd holds nothing under its label. Anything else launchd holds there is
    /// named with its remedy, and the definition stays written and recorded.
    pub(super) fn take(definition: &Definition) -> Result<Vec<Line>> {
        let domain = definition.domain.as_deref().unwrap_or_default();
        let target = definition.target();
        let said = definition.target_said();
        let failed = CliError::HostUnavailable;
        if let Job::Loaded(loaded) = job(&target, &said).map_err(failed)? {
            return match held_otherwise(&loaded, definition) {
                None => Ok(Vec::new()),
                Some(why) => Err(CliError::HostUnavailable(shown!(
                    "{}; then run kr host startup --set service again. The definition is written \
                     and recorded, and kr host startup --clear removes it",
                    why
                ))),
            };
        }
        load(domain, &definition.path).map_err(failed)?;
        loaded_as_written(&job(&target, &said).map_err(failed)?, definition).map_err(failed)?;
        Ok(Vec::new())
    }

    /// What a start request does with what launchd holds under the definition's label.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Next {
        /// Nothing is held yet: the definition is loaded first.
        Load,
        /// Exactly the definition is held: the job is started.
        Start,
    }

    /// Decides [`Next`] from what launchd holds: anything but exactly the definition, or nothing,
    /// is a refusal naming its remedy. The check before a start request and the start request
    /// itself both decide by this, each from what launchd holds when it asks.
    pub(super) fn next(found: &Job, expected: &Definition) -> std::result::Result<Next, Refusal> {
        match found {
            Job::NotLoaded => Ok(Next::Load),
            Job::Loaded(loaded) => match held_otherwise(loaded, expected) {
                None => Ok(Next::Start),
                Some(why) => Err(Refusal::NotSetUp(shown!("{}; then {}", why, SETUP_ACTION))),
            },
        }
    }

    /// Checks, for a start request, that launchd holds exactly the checked definition under its
    /// label, or nothing yet.
    pub(super) fn check(
        record: &Record,
        expected: &Definition,
    ) -> std::result::Result<(), Refusal> {
        next(
            &job(&record.target(), &record.target_said()).map_err(Refusal::Failed)?,
            expected,
        )
        .map(|_| ())
    }

    /// What launchd still holds of a definition kr is removing, or has moved away from, told
    /// rather than changed: launchd keeps a job it loaded until its domain ends, and a job that
    /// runs a daemon keeps it running.
    pub(super) fn release(record: &Record) -> Vec<Shown> {
        let target = record.target();
        let said = record.target_said();
        match job(&target, &said) {
            Ok(Job::NotLoaded) => Vec::new(),
            Ok(Job::Loaded(loaded)) if !loaded.from(&record.path) => Vec::new(),
            Ok(Job::Loaded(Loaded { pid: Some(pid), .. })) => vec![shown!(
                "the daemon launchd started (process {}) keeps serving, and launchd keeps its \
                 job {} until its domain ends",
                pid,
                said
            )],
            Ok(Job::Loaded(_)) => vec![shown!(
                "launchd keeps the job {} until its domain ends; kr asks it to start nothing \
                 more, though a start requested earlier may still complete",
                said
            )],
            Err(why) => vec![shown!("launchd could not be asked about {}: {}", said, why)],
        }
    }

    /// Nothing to tell launchd once a definition's file has gone: it read the file when it loaded
    /// it.
    pub(super) fn forget(_record: &Record) -> Vec<Shown> {
        Vec::new()
    }

    /// Asks launchd to start the job the record names, with the environment's service lock held
    /// since the check. It is loaded first where launchd holds nothing under its label, as after a
    /// restart until the domain has loaded it again.
    ///
    /// The lock keeps other kr commands out, not other `launchctl` callers, so what launchd holds
    /// is decided again here, from what it holds now.
    pub(super) fn start(
        record: &Record,
        expected: &Definition,
    ) -> std::result::Result<Asked, Refusal> {
        let domain = record.domain.as_deref().unwrap_or_default();
        let target = record.target();
        let said = record.target_said();
        let found = job(&target, &said).map_err(Refusal::Failed)?;
        // The job as launchd holds it for this start: what it held, or what it holds once the
        // definition is loaded. Its properties are read from this description.
        let held = if next(&found, expected)? == Next::Load {
            load(domain, &record.path).map_err(Refusal::Failed)?;
            let loaded = job(&target, &said).map_err(Refusal::Failed)?;
            loaded_as_written(&loaded, expected).map_err(Refusal::Failed)?;
            loaded
        } else {
            found
        };
        let asked = shown!("launchctl kickstart -p {}", said);
        let output = run(LAUNCHCTL, &["kickstart", "-p", &target], &[], &asked)
            .map_err(Unanswered::refusal)?;
        if !output.status.success() {
            return Err(Refusal::Failed(refused(&asked, &output)));
        }
        Ok(Asked {
            manager: Manager::Launchd,
            pid: kickstart_pid(&output.stdout),
            no_restart: matches!(&held, Job::Loaded(loaded) if loaded.without_restart()),
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    //! The systemd user manager.
    //!
    //! Every question kr puts to it and every request it makes go through `systemctl --user`, each
    //! from the same environment with the runtime directory set, so each makes `systemctl`'s own
    //! choice of manager, its own socket or a bus, the same way: while the managers and the bus
    //! stay as they are, all of them reach the same one. What the manager holds is read from
    //! `systemctl show`'s key=value lines, and the drop-ins it names are read from disk.

    use std::path::{Path, PathBuf};

    use kr_client::shown;
    use kr_client::shown::Shown;
    use kr_ipc::paths::EnvironmentPaths;

    use super::{
        Asked, Definition, Line, Manager, READ_LIMIT, Record, Refusal, SETUP_ACTION, Unanswered,
        applied_drop_ins, refused, run, same_file, text,
    };
    use crate::error::{CliError, Result};

    /// The manager this platform's definitions are for.
    pub(super) const MANAGER: Option<Manager> = Some(Manager::Systemd);

    /// The load states the user manager reports, which a sentence says as they are.
    const LOAD_STATES: [&str; 7] = [
        "stub",
        "loaded",
        "not-found",
        "bad-setting",
        "error",
        "merged",
        "masked",
    ];

    /// The ways a service is started, which a sentence says as they are.
    const START_TYPES: [&str; 8] = [
        "simple",
        "exec",
        "forking",
        "oneshot",
        "dbus",
        "notify",
        "notify-reload",
        "idle",
    ];

    /// The properties `systemctl show` lists a service's commands under, which a sentence says as
    /// they are.
    const COMMAND_PROPERTIES: [&str; 8] = [
        "ExecConditionEx",
        "ExecStartPreEx",
        "ExecStartEx",
        "ExecStartPostEx",
        "ExecReloadEx",
        "ExecReloadPostEx",
        "ExecStopEx",
        "ExecStopPostEx",
    ];

    /// The settings that set a service's commands, where they search for a program, or how it is
    /// started, which a sentence says in these spellings.
    const COMMAND_SETTINGS: [&str; 10] = [
        "ExecCondition",
        "ExecStartPre",
        "ExecStart",
        "ExecStartPost",
        "ExecReload",
        "ExecReloadPost",
        "ExecStop",
        "ExecStopPost",
        "ExecSearchPath",
        "Type",
    ];

    /// A value the user manager printed, as a sentence says it: as it is when it is one of `known`,
    /// and `otherwise` when it is not.
    fn listed(value: &str, known: &[&'static str], otherwise: &'static str) -> Shown {
        Shown::said(
            known
                .iter()
                .copied()
                .find(|known| *known == value)
                .unwrap_or(otherwise),
        )
    }

    /// A key a drop-in sets, as a sentence says it: one of [`COMMAND_SETTINGS`] in its own
    /// spelling, compared without regard to case as the scan compares it, and otherwise what the
    /// scan found of every such key.
    fn setting_said(key: &str) -> Shown {
        Shown::said(
            COMMAND_SETTINGS
                .iter()
                .copied()
                .find(|known| known.eq_ignore_ascii_case(key))
                .unwrap_or("a setting whose name starts with Exec"),
        )
    }

    const SYSTEMCTL: &str = "systemctl";

    /// The runtime directory the user manager answers in: `XDG_RUNTIME_DIR` where it names one,
    /// and otherwise the one systemd gives this user.
    fn runtime_directory() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", kr_ipc::paths::current_uid())))
    }

    /// `systemctl --user` with the arguments given and the runtime directory set, never paging
    /// and never asking for a password, which a sentence names as `asked`.
    fn systemctl(
        arguments: &[&str],
        asked: &Shown,
    ) -> std::result::Result<std::process::Output, Shown> {
        systemctl_telling(arguments, asked).map_err(Shown::from)
    }

    /// [`systemctl`], with why there was no answer told apart: a command that could not be run, or
    /// one that did not answer in time.
    fn systemctl_telling(
        arguments: &[&str],
        asked: &Shown,
    ) -> std::result::Result<std::process::Output, Unanswered> {
        let mut all = vec!["--user", "--no-pager", "--no-ask-password"];
        all.extend_from_slice(arguments);
        let runtime = runtime_directory();
        run(
            SYSTEMCTL,
            &all,
            &[("XDG_RUNTIME_DIR", runtime.as_os_str())],
            asked,
        )
    }

    fn succeeded(
        arguments: &[&str],
        asked: &Shown,
    ) -> std::result::Result<std::process::Output, Shown> {
        let output = systemctl(arguments, asked)?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(refused(asked, &output))
        }
    }

    /// Has the user manager read every unit file again.
    fn reload() -> std::result::Result<(), Shown> {
        succeeded(
            &["daemon-reload"],
            &Shown::said("systemctl --user daemon-reload"),
        )
        .map(|_| ())
    }

    /// Whether a user manager answers: one that answers a property query exists. Having the
    /// `systemctl` program proves only that it is installed.
    pub(super) fn available() -> Result<()> {
        succeeded(
            &["show", "--property=Version", "--value"],
            &Shown::said("systemctl --user show --property=Version --value"),
        )
        .map(|_| ())
        .map_err(|why| {
            CliError::Usage(shown!(
                "this host has no user service manager to start the daemon: {}; kr host startup \
                 --set standalone has kr new start it itself instead",
                why
            ))
        })
    }

    /// Whether a user manager answers a property query, told in three ways: `Ok(true)` where it
    /// answered, `Ok(false)` where the tool ended with a failure or is not installed, and the reason
    /// where it gave no answer: it was asked and did not answer within its bound, it could not be
    /// started for another reason than that it is not installed, or its output could not be read.
    /// Such a reason says nothing of whether a manager runs.
    pub(super) fn answers() -> std::result::Result<bool, Shown> {
        match systemctl_telling(
            &["show", "--property=Version", "--value"],
            &Shown::said("systemctl --user show --property=Version --value"),
        ) {
            Ok(output) => Ok(output.status.success()),
            Err(unanswered) if unanswered.not_installed => Ok(false),
            Err(unanswered) => Err(unanswered.why),
        }
    }

    /// The user manager has no domains to choose between.
    pub(super) fn domain_for(_environment: &EnvironmentPaths) -> Result<Option<String>> {
        Ok(None)
    }

    /// A value as a unit file's command line takes it: one quoted word, with the specifier
    /// character doubled. The command carries the prefix that turns environment expansion off, so
    /// a dollar sign is taken as it is.
    pub(super) fn word(value: &str) -> String {
        let escaped = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        format!("\"{escaped}\"")
    }

    /// A path as a unit file's path setting takes it, with its specifier character doubled.
    fn setting(value: &str) -> String {
        value.replace('%', "%%")
    }

    /// Where the unit labelled `label` is written: the user unit directory under the configuration
    /// home.
    pub(super) fn definition_path(label: &str) -> Result<PathBuf> {
        let configuration = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|home| home.is_absolute())
                    .map(|home| home.join(".config"))
            })
            .ok_or_else(|| {
                CliError::Usage(Shown::said(
                    "neither XDG_CONFIG_HOME nor HOME names a directory, so there is no user unit \
                     directory to write the definition in",
                ))
            })?;
        Ok(configuration
            .join("systemd/user")
            .join(format!("{label}.service")))
    }

    /// The line that tells the manager to end the daemon alone when the unit stops, which keeps a
    /// worker in the unit's own control group running. Releases before this one wrote no such line.
    const KILL_MODE_LINE: &str = "KillMode=process\n";

    /// The text of the unit. With `earlier` it is the text that a release before this one wrote for
    /// the same arguments: this release's text without [`KILL_MODE_LINE`], and nothing else
    /// different.
    fn unit_text(
        label: &str,
        arguments: &[String],
        working_directory: &str,
        log: &str,
        earlier: bool,
    ) -> String {
        // `:` before the program turns environment expansion off for the whole command line.
        let mut command = vec![word(&format!(":{}", arguments[0]))];
        command.extend(arguments[1..].iter().map(|argument| word(argument)));
        format!(
            "# The KalaReach control daemon, started when a kr command finds none running.\n\
             # kr host startup wrote this file and kr host startup --clear removes it.\n\
             [Unit]\n\
             Description=KalaReach control daemon {label}\n\
             \n\
             [Service]\n\
             Type=exec\n\
             ExecStart={}\n\
             WorkingDirectory={}\n\
             UMask=0077\n\
             StandardOutput=append:{}\n\
             StandardError=append:{}\n\
             Restart=no\n\
             {}",
            command.join(" "),
            setting(working_directory),
            setting(log),
            setting(log),
            if earlier { "" } else { KILL_MODE_LINE },
        )
    }

    /// The text that a release before this one wrote for the unit that `definition` is, where this
    /// one writes it with the same arguments and the same log.
    pub(super) fn earlier_text(definition: &Definition) -> Option<String> {
        let log = Path::new(&definition.working_directory).join(crate::startup::LOG_FILE);
        Some(unit_text(
            &definition.label,
            &definition.arguments,
            &definition.working_directory,
            text(&log).ok()?,
            true,
        ))
    }

    /// Writes the unit.
    pub(super) fn render(
        label: &str,
        _domain: Option<String>,
        arguments: Vec<String>,
        working_directory: &str,
        log: &str,
    ) -> Result<Definition> {
        let path = definition_path(label)?;
        let contents = unit_text(label, &arguments, working_directory, log, false);
        text(&path)?;
        Ok(Definition {
            manager: Manager::Systemd,
            label: label.to_owned(),
            domain: None,
            path,
            contents,
            program: arguments[0].clone(),
            arguments,
            working_directory: working_directory.to_owned(),
        })
    }

    /// The property that lists the command the daemon runs as.
    const START: &str = "ExecStartEx";

    /// The flag a command carries when its line starts with `:`: no environment expansion.
    const NO_ENVIRONMENT_EXPANSION: &str = "no-env-expand";

    /// How the unit kr writes is started.
    const START_TYPE: &str = "exec";

    /// The load state of a unit the manager read without a fault.
    const LOADED: &str = "loaded";

    /// What the user manager holds under one unit name, as `systemctl show` prints it.
    #[derive(Default, PartialEq, Eq)]
    pub(super) struct Unit {
        pub(super) load_state: String,
        pub(super) fragment: Option<PathBuf>,
        pub(super) drop_ins: Vec<PathBuf>,
        /// Why the drop-in list could not be read back, when it could not.
        pub(super) unread_drop_ins: Option<Shown>,
        pub(super) need_reload: bool,
        pub(super) start_type: String,
        /// Every `Exec…Ex` line printed, the property and the command as `systemctl show` prints
        /// it; a property that lists no command prints no line.
        pub(super) commands: Vec<(String, String)>,
        pub(super) pid: Option<u32>,
        /// The `Restart` the manager holds for the unit, with every drop-in applied: none where it
        /// printed no such line.
        pub(super) restart: Option<String>,
        /// The `RestartForceExitStatus` it holds, which restarts the unit whatever `Restart` says
        /// where it lists a status: empty where it lists none, none where it printed no such line.
        pub(super) restart_forced: Option<String>,
    }

    impl Unit {
        /// Reads the key=value lines `systemctl show` printed for a unit.
        pub(super) fn read(printed: &str) -> Self {
            let mut unit = Self::default();
            for line in printed.lines() {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                match key {
                    "LoadState" => value.clone_into(&mut unit.load_state),
                    "FragmentPath" => {
                        unit.fragment = (!value.is_empty()).then(|| PathBuf::from(value));
                    }
                    "DropInPaths" => match drop_ins(value) {
                        Ok(paths) => unit.drop_ins = paths,
                        Err(why) => unit.unread_drop_ins = Some(why),
                    },
                    "NeedDaemonReload" => unit.need_reload = value == "yes",
                    "Type" => value.clone_into(&mut unit.start_type),
                    "MainPID" => unit.pid = value.parse().ok().filter(|pid| *pid != 0),
                    "Restart" => unit.restart = Some(value.to_owned()),
                    "RestartForceExitStatus" => unit.restart_forced = Some(value.to_owned()),
                    _ if key.starts_with("Exec") && key.ends_with("Ex") => {
                        unit.commands.push((key.to_owned(), value.to_owned()));
                    }
                    _ => {}
                }
            }
            unit
        }

        /// Whether the manager said that it does not start the unit again when its process ends:
        /// `Restart=no` and no status that forces a restart. A manager that printed either line
        /// otherwise, or did not print it, says nothing of the kind.
        pub(super) fn restarts_no_more(&self) -> bool {
            self.restart.as_deref() == Some("no") && self.restart_forced.as_deref() == Some("")
        }

        /// Why the user manager would not run the definition kr wrote as kr wrote it, when it
        /// would not, with how many drop-ins it reads for the unit and the two commands that show
        /// a person what a difference does not repeat: the files it reads for the unit, and what
        /// it holds.
        pub(super) fn difference(&self, definition: &Definition) -> Option<Shown> {
            let why = self.differs(definition)?;
            let unit = definition.target_said();
            Some(shown!(
                "{}; {}; systemctl --user cat {} shows the files it reads for it, and systemctl \
                 --user show {} what it holds",
                why,
                self.reads(),
                unit,
                unit
            ))
        }

        /// The rule: the manager loads the unit cleanly from kr's file, has read that file since
        /// it last changed, and reads no drop-in for it that sets a command or how it is started,
        /// so the command comes from kr's byte-checked file alone; and what it prints agrees: one
        /// command, the file's, with its program, words and flags as kr wrote them, started the
        /// way the file says. Whatever else a drop-in sets for the unit, its environment, limits
        /// or timeouts, is the host's and the person's own, and kr leaves it to them.
        ///
        /// A difference is said by what differs, in kr's words and the manager's own fixed
        /// vocabularies: the file the manager loads the unit from, a drop-in's name, what a
        /// drop-in holds and a command the manager prints are never repeated.
        fn differs(&self, definition: &Definition) -> Option<Shown> {
            let name = definition.target_said();
            let file = Shown::root(&definition.path);
            let load_state = listed(
                &self.load_state,
                &LOAD_STATES,
                "[a load state this build does not list]",
            );
            match &self.fragment {
                Some(fragment) if same_file(fragment, &definition.path) => {}
                Some(_) => {
                    return Some(shown!(
                        "the user manager loads {} from a file other than the definition kr \
                         wrote, {}",
                        name,
                        file
                    ));
                }
                None => {
                    return Some(shown!(
                        "the user manager has not read the definition kr wrote, {} ({} is {})",
                        file,
                        name,
                        load_state
                    ));
                }
            }
            if self.load_state != LOADED {
                return Some(shown!(
                    "the user manager holds {} as {}, not as the definition kr wrote loaded \
                     cleanly",
                    name,
                    load_state
                ));
            }
            if self.need_reload {
                return Some(shown!(
                    "the user manager has not read {} since it last changed",
                    file
                ));
            }
            if self.unread_drop_ins.is_some() {
                return Some(shown!(
                    "kr cannot check what the user manager reads for {}",
                    name
                ));
            }
            let mut problems = Vec::new();
            let setters: Vec<Shown> = self
                .drop_ins
                .iter()
                .filter_map(|drop_in| match read_drop_in(drop_in) {
                    Ok(contents) => command_key(&contents)
                        .map(|key| shown!("one of them sets {}", setting_said(&key))),
                    Err(why) => Some(shown!("kr cannot read one of them: {}", why)),
                })
                .collect();
            if !setters.is_empty() {
                problems.push(shown!(
                    "the command for {} has to come from the definition kr wrote alone, and a \
                     drop-in it reads for it may set it: {}",
                    name,
                    Shown::joined(setters, ", ")
                ));
            }
            let written = printed(definition);
            let starts = self
                .commands
                .iter()
                .filter(|(property, _)| property == START)
                .count();
            let mut held: Vec<Shown> = self
                .commands
                .iter()
                .filter(|(property, command)| {
                    !(property == START && starts == 1 && command.starts_with(&written))
                })
                .map(|(property, command)| {
                    let property_said = listed(
                        property,
                        &COMMAND_PROPERTIES,
                        "[a command property this build does not list]",
                    );
                    if property != START {
                        shown!("{} with a command", property_said)
                    } else if command.starts_with(&written) {
                        shown!("{} with the command kr wrote", property_said)
                    } else {
                        shown!("{} with a command kr did not write", property_said)
                    }
                })
                .collect();
            if starts == 0 {
                held.push(shown!("{} with no command", START));
            }
            if self.start_type != START_TYPE {
                held.push(shown!(
                    "Type={}",
                    listed(
                        &self.start_type,
                        &START_TYPES,
                        "[a start type this build does not list]"
                    )
                ));
            }
            if !held.is_empty() {
                problems.push(shown!(
                    "the user manager would not run {} as kr wrote it: it holds {}, where kr wrote \
                     one {} command and Type={}, and no other command",
                    name,
                    Shown::joined(held, ", "),
                    START,
                    START_TYPE
                ));
            }
            (!problems.is_empty()).then(|| Shown::joined(problems, "; "))
        }

        /// How many drop-ins the manager reads for the unit: their names and what they hold are
        /// not repeated.
        pub(super) fn reads(&self) -> Shown {
            if let Some(why) = &self.unread_drop_ins {
                return shown!(
                    "kr cannot read back which drop-ins it reads for it: {}",
                    *why
                );
            }
            match self.drop_ins.len() {
                0 => Shown::said("it reads no drop-in for it"),
                1 => Shown::said("it reads one drop-in for it"),
                count => shown!("it reads {} drop-ins for it", count),
            }
        }
    }

    /// A drop-in's text, read as the manager reads it and no further than [`READ_LIMIT`].
    fn read_drop_in(path: &std::path::Path) -> std::result::Result<String, Shown> {
        use std::io::Read as _;

        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(READ_LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|error| Shown::io(&error))?;
        if bytes.len() as u64 > READ_LIMIT {
            return Err(shown!(
                "it is larger than the {} bytes kr reads",
                READ_LIMIT
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The characters systemd's unit-file parser takes for whitespace.
    const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];

    /// The kind of line ending a byte is, as systemd's line reader tells them apart.
    fn ending(byte: u8) -> u8 {
        match byte {
            b'\n' => 1,
            b'\r' => 2,
            0 => 4,
            _ => 0,
        }
    }

    /// A drop-in's lines as systemd's line reader splits them. A line ends at a line feed, a
    /// carriage return or a NUL; the bytes that follow belong to the same ending while each kind
    /// appears once and no NUL has come, so "\r\n" is one ending and "\n\n" is two.
    fn physical_lines(text: &str) -> Vec<&str> {
        let bytes = text.as_bytes();
        let mut lines = Vec::new();
        let (mut start, mut at) = (0, 0);
        while at < bytes.len() {
            let kind = ending(bytes[at]);
            if kind == 0 {
                at += 1;
                continue;
            }
            lines.push(&text[start..at]);
            let mut seen = kind;
            at += 1;
            while at < bytes.len() && seen & 4 == 0 {
                let next = ending(bytes[at]);
                if next == 0 || next & seen != 0 {
                    break;
                }
                seen |= next;
                at += 1;
            }
            start = at;
        }
        if start < bytes.len() {
            lines.push(&text[start..]);
        }
        lines
    }

    /// Whether a line ends in a backslash that no backslash before it escapes.
    fn ends_escaped(line: &str) -> bool {
        line.chars()
            .fold(false, |escaped, character| !escaped && character == '\\')
    }

    /// A drop-in's lines as systemd's unit-file parser reads them: a comment line is dropped
    /// wherever it is, a byte-order mark at the start of a line is dropped the first time, and a
    /// line that ends in an unescaped backslash goes on into the next, the backslash read as a
    /// space.
    fn logical_lines(text: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut continuation: Option<String> = None;
        let mut mark_seen = false;
        for mut line in physical_lines(text) {
            if line.trim_start_matches(WHITESPACE).starts_with(['#', ';']) {
                continue;
            }
            if !mark_seen && let Some(rest) = line.strip_prefix('\u{feff}') {
                line = rest;
                mark_seen = true;
            }
            let mut joined = continuation.take().unwrap_or_default();
            joined.push_str(line);
            if ends_escaped(&joined) {
                joined.pop();
                joined.push(' ');
                continuation = Some(joined);
            } else {
                lines.push(joined);
            }
        }
        lines.extend(continuation);
        lines
    }

    /// The key a line assigns, if it assigns one: what comes before its first `=`, trimmed.
    fn key_of(line: &str) -> Option<&str> {
        let line = line.trim_matches(WHITESPACE);
        if line.is_empty() || line.starts_with(['#', ';', '[']) {
            return None;
        }
        line.split_once('=')
            .map(|(key, _)| key.trim_matches(WHITESPACE))
    }

    /// The key in a drop-in that could set the daemon's command or how it is started: a key that
    /// starts with `Exec`, or `Type`, compared without regard to case.
    ///
    /// The drop-in is read twice: as systemd's parser reads it, with its line endings, comment
    /// lines, byte-order mark and continued lines, and line by line with each line taken on its
    /// own. A key either reading finds counts, and any section counts, so the scan can refuse a
    /// drop-in the manager would read as harmless and never passes one that sets either.
    pub(super) fn command_key(contents: &str) -> Option<String> {
        let logical = logical_lines(contents);
        logical
            .iter()
            .map(String::as_str)
            .chain(physical_lines(contents))
            .filter_map(key_of)
            .find(|key| {
                let key = key.to_ascii_lowercase();
                key.starts_with("exec") || key == "type"
            })
            .map(str::to_owned)
    }

    /// How `systemctl show` begins printing the command a definition names, up to its flags: the
    /// program, the words joined by single spaces, and the flag the `:` prefix sets.
    pub(super) fn printed(definition: &Definition) -> String {
        format!(
            "{{ path={} ; argv[]={} ; flags={NO_ENVIRONMENT_EXPANSION} ; ",
            definition.program,
            definition.arguments.join(" ")
        )
    }

    /// The characters that make `systemctl show` quote a name it prints.
    const QUOTED_FOR: &str = " \t\n\r\"\\`$*?['()<>|&;!";

    /// The drop-in files a `DropInPaths` value lists.
    ///
    /// `systemctl show` separates the names with single spaces and prints each as a shell reads
    /// it: as it is when it holds no space and no character a shell treats specially, and
    /// otherwise in double quotes with `"`, `\`, `` ` `` and `$` escaped by a backslash. A control
    /// character is escaped another way, which is not read back: such a list is refused rather
    /// than guessed at, and the refusal says why without repeating the list.
    pub(super) fn drop_ins(printed: &str) -> std::result::Result<Vec<PathBuf>, Shown> {
        let unreadable = |why: &'static str| shown!("the list systemctl printed {}", why);
        let mut paths = Vec::new();
        let mut rest = printed;
        while !rest.is_empty() {
            if let Some(quoted) = rest.strip_prefix('"') {
                let mut path = String::new();
                let mut characters = quoted.char_indices();
                let end = loop {
                    match characters.next() {
                        Some((at, '"')) => break at + 1,
                        Some((_, '\\')) => match characters.next() {
                            Some((_, escaped @ ('"' | '\\' | '`' | '$'))) => path.push(escaped),
                            _ => {
                                return Err(unreadable(
                                    "escapes a character kr does not read back",
                                ));
                            }
                        },
                        Some((_, character)) if character.is_control() => {
                            return Err(unreadable("holds a control character"));
                        }
                        Some((_, character)) => path.push(character),
                        None => return Err(unreadable("ends inside a quoted name")),
                    }
                };
                paths.push(PathBuf::from(path));
                rest = &quoted[end..];
            } else {
                let end = rest.find(' ').unwrap_or(rest.len());
                let word = &rest[..end];
                if word.is_empty() {
                    return Err(unreadable("holds an empty name"));
                }
                if word
                    .chars()
                    .any(|character| character.is_control() || QUOTED_FOR.contains(character))
                {
                    return Err(unreadable("prints unquoted a name that needs quotes"));
                }
                paths.push(PathBuf::from(word));
                rest = &rest[end..];
            }
            match rest.strip_prefix(' ') {
                Some("") => return Err(unreadable("ends with a space")),
                Some(after) => rest = after,
                None if rest.is_empty() => {}
                None => return Err(unreadable("runs two names together")),
            }
        }
        Ok(paths)
    }

    /// What the user manager holds under the unit `name`, which a sentence names as `said`.
    fn unit(name: &str, said: &Shown) -> std::result::Result<Unit, Shown> {
        let output = succeeded(&["show", name], &shown!("systemctl --user show {}", *said))?;
        Ok(Unit::read(&String::from_utf8_lossy(&output.stdout)))
    }

    /// What the user manager holds of the process of the unit `name` and of what restarts it, as
    /// `systemctl show` prints those properties. They are asked for by name: `systemctl show`
    /// leaves out a property that is empty unless it is named, and a `RestartForceExitStatus` that
    /// lists no status is the empty one.
    fn started(name: &str, said: &Shown) -> std::result::Result<Unit, Shown> {
        let output = succeeded(
            &[
                "show",
                "--property=MainPID",
                "--property=Restart",
                "--property=RestartForceExitStatus",
                name,
            ],
            &shown!("systemctl --user show {}", *said),
        )?;
        Ok(Unit::read(&String::from_utf8_lossy(&output.stdout)))
    }

    /// Has the user manager read the definition just written, and checks that it would run it as
    /// kr wrote it. What it holds otherwise is named with where the drop-ins it reads are shown,
    /// and the definition stays written and recorded. Drop-ins it applies besides are named too.
    pub(super) fn take(definition: &Definition) -> Result<Vec<Line>> {
        let failed = CliError::HostUnavailable;
        reload().map_err(failed)?;
        let said = definition.target_said();
        let found = unit(&definition.target(), &said).map_err(failed)?;
        match found.difference(definition) {
            None if found.drop_ins.is_empty() => Ok(Vec::new()),
            None => Ok(vec![applied_drop_ins(said, &found.drop_ins)]),
            Some(why) => Err(CliError::HostUnavailable(shown!(
                "{}; then run kr host startup --set service again. The definition is written and \
                 recorded, and kr host startup --clear removes it",
                why
            ))),
        }
    }

    /// Checks, for a start request, that the user manager would run the checked definition as kr
    /// wrote it, and has read it since it last changed.
    pub(super) fn check(
        record: &Record,
        expected: &Definition,
    ) -> std::result::Result<(), Refusal> {
        let found = unit(&record.target(), &record.target_said()).map_err(Refusal::Failed)?;
        match found.difference(expected) {
            None => Ok(()),
            Some(why) => Err(Refusal::NotSetUp(shown!("{}; then {}", why, SETUP_ACTION))),
        }
    }

    /// Has the user manager start the unit when it starts itself, once it has read the unit.
    pub(super) fn enable(definition: &Definition) -> std::result::Result<(), Shown> {
        let said = definition.target_said();
        succeeded(
            &["enable", &definition.target()],
            &shown!("systemctl --user enable {}", said),
        )
        .map(|_| ())
    }

    /// Whether the user manager says that the unit the record names is enabled: one bounded call.
    /// A manager that answers that the unit is not enabled gives `Ok(false)`; a manager that does
    /// not answer, or says something that is no state of a unit, gives why.
    pub(super) fn enabled_read(record: &Record) -> std::result::Result<bool, Shown> {
        enabled_unit_read(&record.target(), &record.target_said())
    }

    /// [`enabled_read`] for the unit that `target` names, which `said` says as a sentence does.
    pub(super) fn enabled_unit_read(
        target: &str,
        said: &Shown,
    ) -> std::result::Result<bool, Shown> {
        let asked = shown!("systemctl --user is-enabled {}", *said);
        let output = systemctl(&["is-enabled", target], &asked)?;
        let answer = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() {
            return Ok(answer == "enabled");
        }
        // The command ends with a failure for a unit that is not enabled, and says the state of
        // the unit on its output: that is an answer. Anything else is no answer.
        match answer.as_str() {
            "disabled" | "masked" | "masked-runtime" | "linked" | "linked-runtime" | "bad"
            | "not-found" => Ok(false),
            _ => Err(refused(&asked, &output)),
        }
    }

    /// [`enabled_unit_read`], with a manager that does not answer taken as not enabled: for the
    /// caller that only asks whether to enable the unit.
    pub(super) fn enabled_unit(target: &str, said: &Shown) -> bool {
        enabled_unit_read(target, said).unwrap_or(false)
    }

    /// Has the user manager read its units again, after the link [`enable`] made was removed. The
    /// manager's own `disable` is never asked: it removes every link of the unit, also one that
    /// someone else added.
    pub(super) fn reread() -> std::result::Result<(), Shown> {
        reload()
    }

    /// What the user manager still holds of a definition kr is removing, told rather than changed:
    /// a running daemon keeps its unit until it stops.
    pub(super) fn release(record: &Record) -> Vec<Shown> {
        let said = record.target_said();
        match unit(&record.target(), &said) {
            Ok(Unit { pid: Some(pid), .. }) => vec![shown!(
                "the daemon the user manager started (process {}) keeps serving, and the manager \
                 keeps its unit {} until that daemon stops",
                pid,
                said
            )],
            Ok(_) => Vec::new(),
            Err(why) => vec![shown!(
                "the user manager could not be asked about {}: {}",
                said,
                why
            )],
        }
    }

    /// Tells the user manager that the unit's file has gone.
    pub(super) fn forget(_record: &Record) -> Vec<Shown> {
        match reload() {
            Ok(()) => Vec::new(),
            Err(why) => vec![shown!(
                "the user manager was not told the definition has gone, and forgets it at its \
                 next reload: {}",
                why
            )],
        }
    }

    /// Asks the user manager to start the unit the record names, with the environment's service
    /// lock held since the check.
    pub(super) fn start(
        record: &Record,
        _expected: &Definition,
    ) -> std::result::Result<Asked, Refusal> {
        let name = record.target();
        let said = record.target_said();
        let asked = shown!("systemctl --user start {}", said);
        let output = systemctl_telling(&["start", &name], &asked).map_err(Unanswered::refusal)?;
        if !output.status.success() {
            return Err(Refusal::Failed(refused(&asked, &output)));
        }
        // One read gives the process and the policy. A read that failed gives neither.
        let found = started(&name, &said).ok();
        Ok(Asked {
            manager: Manager::Systemd,
            pid: found.as_ref().and_then(|found| found.pid),
            no_restart: found.as_ref().is_some_and(Unit::restarts_no_more),
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    //! No per-user service manager this build writes definitions for.

    use std::path::PathBuf;

    use kr_client::shown::Shown;
    use kr_ipc::paths::EnvironmentPaths;

    use super::{Asked, Definition, Line, Manager, Record, Refusal};
    use crate::error::{CliError, Result};

    pub(super) const MANAGER: Option<Manager> = None;

    /// Why the service start cannot be set up here, and what to do instead.
    const UNSUPPORTED: &str = "the service start writes a per-user launchd job on macOS or a \
                               systemd user unit on Linux, and this platform has neither; start \
                               the control daemon, kr-controller, for this environment";

    fn unsupported() -> CliError {
        CliError::Usage(Shown::said(UNSUPPORTED))
    }

    pub(super) fn available() -> Result<()> {
        Err(unsupported())
    }

    pub(super) fn domain_for(_environment: &EnvironmentPaths) -> Result<Option<String>> {
        Err(unsupported())
    }

    pub(super) fn definition_path(_label: &str) -> Result<PathBuf> {
        Err(unsupported())
    }

    pub(super) fn render(
        _label: &str,
        _domain: Option<String>,
        _arguments: Vec<String>,
        _working_directory: &str,
        _log: &str,
    ) -> Result<Definition> {
        Err(unsupported())
    }

    pub(super) fn earlier_text(_definition: &Definition) -> Option<String> {
        None
    }

    pub(super) fn take(_definition: &Definition) -> Result<Vec<Line>> {
        Err(unsupported())
    }

    pub(super) fn check(
        _record: &Record,
        _expected: &Definition,
    ) -> std::result::Result<(), Refusal> {
        Err(Refusal::NotSetUp(Shown::said(UNSUPPORTED)))
    }

    pub(super) fn release(_record: &Record) -> Vec<Shown> {
        Vec::new()
    }

    pub(super) fn forget(_record: &Record) -> Vec<Shown> {
        Vec::new()
    }

    pub(super) fn start(
        _record: &Record,
        _expected: &Definition,
    ) -> std::result::Result<Asked, Refusal> {
        Err(Refusal::NotSetUp(Shown::said(UNSUPPORTED)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shown::marker::{MARKER, assert_unmarked, failure_renderings};

    /// A label as kr writes one, for an environment of the tests' own.
    const LABEL: &str = "kr-controller-0d15ea5e-0000-4000-8000-000000000001";

    /// A definition written at `path` with `contents`, for the comparisons below.
    fn definition(path: &Path, contents: &str) -> Definition {
        Definition {
            manager: Manager::Launchd,
            label: LABEL.to_owned(),
            domain: Some("gui/501".to_owned()),
            path: path.to_path_buf(),
            contents: contents.to_owned(),
            program: "/opt/kr/kr-controller".to_owned(),
            arguments: vec![
                "/opt/kr/kr-controller".to_owned(),
                "--state-dir".to_owned(),
                "/state".to_owned(),
            ],
            working_directory: "/state/dir".to_owned(),
        }
    }

    /// KR-REQ-07.12, KR-REQ-26.04: the file where a definition belongs is compared with what kr
    /// recorded writing and with what this installation writes, and only a file that is both is
    /// one a command may start the daemon from.
    #[cfg(unix)]
    #[test]
    fn a_definition_is_what_kr_recorded_writing_or_it_is_named_for_what_it_is() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let written = definition(&path, "the definition\n");
        let record = Record::of(&written);

        assert_eq!(state(&path, Some(&record), &written), State::Missing);
        assert_eq!(state(&path, None, &written), State::Missing);

        kr_ipc::paths::write_owner_only_file(&path, written.contents.as_bytes()).expect("writes");
        assert_eq!(state(&path, Some(&record), &written), State::Matches);
        assert_eq!(
            state(&path, None, &written),
            State::Unrecorded,
            "exactly what this installation writes, with no record of kr writing it"
        );
        let elsewhere = definition(&path, "another program's definition\n");
        assert_eq!(
            state(&path, Some(&record), &elsewhere),
            State::Outdated,
            "what kr wrote, unchanged, but not what this installation writes now"
        );

        kr_ipc::paths::write_owner_only_file(&path, b"the definition, edited\n").expect("edits");
        assert_eq!(state(&path, Some(&record), &written), State::Changed);
        assert_eq!(state(&path, None, &written), State::Foreign);

        kr_ipc::paths::write_owner_only_file(&path, written.contents.as_bytes()).expect("writes");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("widens");
        assert_eq!(
            state(&path, None, &written),
            State::Foreign,
            "kr writes a definition owner-only, so one others can write is not kr's"
        );
        assert_eq!(state(&path, Some(&record), &written), State::Changed);

        std::fs::remove_file(&path).expect("removes");
        std::os::unix::fs::symlink(host.root().join("elsewhere"), &path).expect("links");
        assert_eq!(
            state(&path, None, &written),
            State::Foreign,
            "a link is not followed"
        );
    }

    /// Every state but a match names the file and the setup action.
    #[test]
    fn every_trouble_names_the_file_and_what_to_do() {
        let path = PathBuf::from(format!(
            "/home/someone/.config/systemd/user/{LABEL}.service"
        ));
        // The file as the rendering rule shows it, which on Windows puts every name after the root
        // in that platform's separator.
        let said = Shown::root(&path);
        assert!(said.as_str().ends_with(&format!("{LABEL}.service")));
        assert_eq!(State::Matches.trouble(&said), None);
        for state in [
            State::Missing,
            State::Changed,
            State::Foreign,
            State::Outdated,
            State::Earlier,
            State::Unrecorded,
        ] {
            let trouble = state.trouble(&said).expect("a trouble");
            assert!(
                trouble.as_str().contains(said.as_str()) && trouble.as_str().contains(SETUP_ACTION),
                "{}: {trouble}",
                state.as_str()
            );
        }
    }

    /// A record is read back as it was written, and one this build does not write is refused
    /// rather than guessed at.
    #[test]
    fn a_record_is_read_back_as_written_and_another_version_is_refused() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        assert_eq!(Record::read(&environment), Ok(None));
        let written = definition(&host.root().join(format!("{LABEL}.plist")), "contents\n");
        Record::write(&environment, &written).expect("writes the record");
        let read = Record::read(&environment)
            .expect("reads the record")
            .expect("a record");
        assert_eq!(read, Record::of(&written));
        assert_eq!(read.target(), format!("gui/501/{LABEL}"));

        let mut other = serde_json::to_value(&read).expect("encodes");
        other["version"] = serde_json::json!(RECORD_VERSION + 1);
        kr_ipc::paths::write_owner_only_file(
            &Record::path(&environment),
            other.to_string().as_bytes(),
        )
        .expect("writes another version");
        assert!(
            Record::read(&environment)
                .expect_err("refused")
                .as_str()
                .contains("at version"),
        );
    }

    /// Setup, removal and a start request exclude one another: a second holder waits, and says who
    /// holds the lock when its wait runs out.
    #[test]
    fn one_command_at_a_time_holds_the_service_start() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let held = Lock::take_within(&environment, LOCK_FILE, SERVICE_LOCK_HOLDS, Duration::ZERO)
            .expect("the first takes it");
        let refused = Lock::take_within(
            &environment,
            LOCK_FILE,
            SERVICE_LOCK_HOLDS,
            Duration::from_millis(100),
        )
        .expect_err("the second waits and gives up");
        assert!(refused.as_str().contains(LOCK_FILE), "{refused}");
        drop(held);
        Lock::take_within(&environment, LOCK_FILE, SERVICE_LOCK_HOLDS, Duration::ZERO)
            .expect("free once the first lets go");
    }

    /// The lock is free the moment its holder lets go, whatever else still names the file.
    ///
    /// A program a command starts while it holds the lock can be given a descriptor onto the same
    /// open file, and the lock lives on that open file, so a holder that only closed its own
    /// descriptor would leave the lock held by a program that has nothing to do with it. Here the
    /// started program is given exactly such a descriptor, and the next take, which waits for
    /// nothing, is told what the release itself did and not what a close or an exec happened to
    /// do. Unix only: the program is `/bin/cat` with the locked file as its output, and on Windows
    /// the lock belongs to the handle that took it.
    #[cfg(unix)]
    #[test]
    fn the_lock_is_free_once_its_holder_lets_go_though_a_started_program_still_holds_a_copy() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let held = Lock::take_within(&environment, LOCK_FILE, SERVICE_LOCK_HOLDS, Duration::ZERO)
            .expect("the holder takes it");
        let copy = held
            .file
            .try_clone()
            .expect("a second descriptor onto the locked file");
        // It reads from a pipe this test holds the other end of, so it runs until this test lets
        // it go, and the copy is beyond doubt at the moment the lock is taken again below.
        let mut started = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::from(copy))
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("starts a program while the lock is held");
        drop(held);
        let taken = Lock::take_within(&environment, LOCK_FILE, SERVICE_LOCK_HOLDS, Duration::ZERO);
        let still_running = started.try_wait().map(|status| status.is_none());
        // Let it go and see it end before any verdict, so a refusal or a failed question leaves
        // nothing running. Each wait has a bound, and the case ends within them on every path.
        drop(started.stdin.take());
        if !matches!(
            ended_within(&mut started, Duration::from_secs(10)),
            Ok(true)
        ) {
            let killed = started.kill();
            let after_kill = ended_within(&mut started, Duration::from_secs(10));
            panic!(
                "the started program did not end once its input closed: kill gave {killed:?}, \
                 and the program had ended after it: {after_kill:?}"
            );
        }
        assert!(
            still_running.expect("the started program can be asked whether it runs"),
            "the started program was still running when the lock was taken again"
        );
        assert!(
            taken.is_ok(),
            "the lock is free once its holder has let go: {:?}",
            taken.as_ref().err().map(Shown::as_str)
        );
    }

    /// Asks `child` whether it has ended until it has or `within` is over, and says which.
    #[cfg(unix)]
    fn ended_within(child: &mut std::process::Child, within: Duration) -> std::io::Result<bool> {
        let deadline = Instant::now() + within;
        loop {
            if child.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Opens `file` with a handle that shares reading and writing but not its deletion, as a
    /// program that reads each file as it is written holds it.
    #[cfg(windows)]
    fn hold(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;

        /// Reading and writing are shared; deleting is not.
        const FILE_SHARE_READ_WRITE: u32 = 0x0001 | 0x0002;

        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(file)
            .expect("the file is held")
    }

    /// Counts the renames refused as held on this thread while the guard stands. At the first of
    /// them, `meanwhile` is given the hold, and lets go of it when it drops it.
    #[cfg(windows)]
    fn at_the_first_refusal(
        holding: std::fs::File,
        meanwhile: impl FnOnce(std::fs::File) + 'static,
    ) -> (
        std::rc::Rc<std::cell::Cell<u32>>,
        kr_flush::testing::AfterHeldRefusal,
    ) {
        let refusals = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&refusals);
        let mut first = Some((holding, meanwhile));
        let hook = kr_flush::testing::after_held_refusal(move || {
            counted.set(counted.get() + 1);
            if let Some((holding, meanwhile)) = first.take() {
                meanwhile(holding);
            }
        });
        (refusals, hook)
    }

    /// On Windows a definition that another program holds without sharing its deletion while it
    /// goes back to its place, as a scanner holds a file it has just seen, goes back once that
    /// program lets go, and ends with that one name: nothing is left beside it under the name it
    /// was moved to, which would keep it after its own name is replaced or removed.
    #[cfg(windows)]
    #[test]
    fn a_definition_held_while_it_goes_back_ends_with_its_one_name() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let place = Place::Derived(&path);
        let aside = path.with_file_name(format!(".{LABEL}.plist.aside.kr-moving"));
        kr_ipc::paths::write_owner_only_file(&aside, b"what kr wrote\n").expect("writes");
        let (refusals, guard) = at_the_first_refusal(hold(&aside), drop);
        let put = put_back(&aside, &place);
        drop(guard);
        put.expect("goes back once it is let go");
        assert_eq!(refusals.get(), 1, "refused once while it was held");
        assert_eq!(std::fs::read(&path).expect("back"), b"what kr wrote\n");
        assert!(!aside.exists(), "the name it was moved to is gone");
        std::fs::remove_file(&path).expect("its own name is removed");
        assert!(!path.exists() && !aside.exists(), "and nothing keeps it");
    }

    /// On Windows a directory put where a definition was moved to, while its held publication
    /// waits, is never put back: it is looked at again before the next attempt, and the refusal
    /// says where it is.
    #[cfg(windows)]
    #[test]
    fn a_directory_put_where_a_definition_was_moved_is_not_put_back() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let place = Place::Derived(&path);
        let aside = path.with_file_name(format!(".{LABEL}.plist.aside.kr-moving"));
        kr_ipc::paths::write_owner_only_file(&aside, b"what kr wrote\n").expect("writes");
        let replaced = aside.clone();
        let (refusals, guard) = at_the_first_refusal(hold(&aside), move |holding| {
            drop(holding);
            std::fs::remove_file(&replaced).expect("the file goes");
            std::fs::create_dir(&replaced).expect("and a directory takes its name");
        });
        let put = put_back(&aside, &place);
        drop(guard);
        let left = put.expect_err("a directory is not put back");
        assert_eq!(refusals.get(), 1);
        assert!(left.as_str().contains("not a regular file"), "{left}");
        assert!(aside.is_dir(), "the directory is left where it is");
        assert!(!path.exists(), "and nothing is at the definition's place");
    }

    /// On Windows a definition that another program holds without sharing its deletion, as a
    /// scanner holds a file it has just seen, is moved aside once that program lets go, and is then
    /// exactly what was there.
    #[cfg(windows)]
    #[test]
    fn a_held_definition_is_moved_aside_once_it_is_let_go() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let place = Place::Derived(&path);
        kr_ipc::paths::write_owner_only_file(&path, b"what kr wrote\n").expect("writes");
        let (refusals, guard) = at_the_first_refusal(hold(&path), drop);
        let moved = move_aside(&place);
        drop(guard);
        let Ok(Moved::Aside(aside)) = moved else {
            panic!("moved aside once it is let go: {moved:?}");
        };
        assert_eq!(refusals.get(), 1, "refused once while it was held");
        assert!(!path.exists() && moved_is(&aside, "what kr wrote\n"));
        std::fs::remove_file(&aside).expect("removes it");
    }

    /// On Windows a directory that takes a definition's name while its held move waits is never
    /// moved aside: the name is looked at again before the next attempt.
    #[cfg(windows)]
    #[test]
    fn a_directory_that_takes_a_definitions_name_while_its_move_waits_is_not_moved() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let place = Place::Derived(&path);
        kr_ipc::paths::write_owner_only_file(&path, b"what kr wrote\n").expect("writes");
        let replaced = path.clone();
        let (refusals, guard) = at_the_first_refusal(hold(&path), move |holding| {
            drop(holding);
            std::fs::remove_file(&replaced).expect("the definition goes");
            std::fs::create_dir(&replaced).expect("and a directory takes its name");
        });
        let moved = move_aside(&place);
        drop(guard);
        assert_eq!(moved, Ok(Moved::NotRegular), "a directory is not moved");
        assert_eq!(refusals.get(), 1);
        assert!(path.is_dir(), "the directory is left where it is");
    }

    /// Only a regular file is moved aside for a check; it goes back where it was, and never over a
    /// file that took its place meanwhile.
    #[cfg(unix)]
    #[test]
    fn a_file_moved_aside_goes_back_only_where_nothing_took_its_place() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.root().join(format!("{LABEL}.plist"));
        let place = Place::Derived(&path);
        assert_eq!(
            move_aside(&place),
            Ok(Moved::Nothing),
            "nothing there to move"
        );

        std::os::unix::fs::symlink(host.root().join("elsewhere"), &path).expect("links");
        assert_eq!(
            move_aside(&place),
            Ok(Moved::NotRegular),
            "a link is not moved, and so is left exactly where it is"
        );
        std::fs::remove_file(&path).expect("removes the link");

        kr_ipc::paths::write_owner_only_file(&path, b"what kr wrote\n").expect("writes");
        let Ok(Moved::Aside(aside)) = move_aside(&place) else {
            panic!("the file is moved");
        };
        assert!(!path.exists() && moved_is(&aside, "what kr wrote\n"));
        assert!(!moved_is(&aside, "something else\n"));
        put_back(&aside, &place).expect("goes back");
        assert!(!aside.exists());
        assert_eq!(std::fs::read(&path).expect("back"), b"what kr wrote\n");

        let Ok(Moved::Aside(aside)) = move_aside(&place) else {
            panic!("the file is moved");
        };
        std::fs::write(&path, b"written meanwhile\n").expect("somebody writes there");
        let left = put_back(&aside, &place).expect_err("not over the new file");
        assert!(
            left.as_str().contains(&aside.display().to_string()),
            "{left}"
        );
        assert_eq!(std::fs::read(&path).expect("kept"), b"written meanwhile\n");
        assert!(
            aside.exists(),
            "and the moved file is where the sentence says"
        );
    }

    /// A definition names only paths either manager can be told exactly.
    #[cfg(unix)]
    #[test]
    fn a_path_is_written_into_a_definition_only_when_a_manager_can_take_it_exactly() {
        assert_eq!(text(Path::new("/a/b c/d")).expect("a path"), "/a/b c/d");
        for refused in [
            "relative/path",
            "/a/line\nbreak",
            "/a/tab\there",
            "/a/trailing ",
        ] {
            assert!(
                text(Path::new(refused)).is_err(),
                "{refused:?} cannot be written into a definition"
            );
        }
    }

    /// A label and a domain are said in the only forms kr writes them, and anything else is
    /// replaced.
    #[test]
    fn a_label_and_a_domain_are_said_only_in_the_forms_kr_writes() {
        assert_eq!(label_said(LABEL).as_str(), LABEL);
        assert_eq!(domain_said("gui/501").as_str(), "gui/501");
        assert_eq!(domain_said("user/501").as_str(), "user/501");
        for label in [
            MARKER.to_owned(),
            format!("{LABEL_PREFIX}{MARKER}"),
            format!("{LABEL}{MARKER}"),
        ] {
            assert_eq!(
                label_said(&label).as_str(),
                "[a label kr does not write]",
                "{label}"
            );
        }
        for domain in [
            MARKER.to_owned(),
            format!("gui/{MARKER}"),
            format!("user/501{MARKER}"),
            "system/501".to_owned(),
        ] {
            assert_eq!(
                domain_said(&domain).as_str(),
                "[a domain kr does not load into]",
                "{domain}"
            );
        }
    }

    /// A record this build cannot read is refused by its own place and the kind of fault, never
    /// with what it holds.
    #[test]
    fn a_record_this_build_does_not_read_is_refused_without_what_it_holds() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        for contents in [
            format!("{{\"version\": 1, \"{MARKER}\": true}}"),
            format!("{{\"version\": \"{MARKER}\"}}"),
            MARKER.to_owned(),
        ] {
            kr_ipc::paths::write_owner_only_file(&Record::path(&environment), contents.as_bytes())
                .expect("writes a record");
            let why = Record::read(&environment).expect_err("refused");
            assert!(
                why.as_str().contains("is not one this build writes")
                    && why.as_str().contains(RECORD_FILE),
                "{why}"
            );
            assert_unmarked(
                "a record this build does not read",
                &failure_renderings(CliError::Usage(why)),
            );
        }
    }

    /// A path read back from the record is said whole only where it is the file this installation
    /// writes the definition to. Anywhere else a sentence names the record, and a file moved aside
    /// from it by where it is.
    #[cfg(unix)]
    #[test]
    fn a_path_read_back_from_the_record_is_said_only_where_kr_derives_it() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let derived = host.root().join(format!("{LABEL}.plist"));
        let recorded = host.root().join(MARKER).join(format!("{LABEL}.plist"));
        // The negative control: the path the record names holds the marker.
        assert!(recorded.display().to_string().contains(MARKER));
        // The neutral control: the file this installation writes to is said whole.
        assert_eq!(
            Place::recorded(&derived, Some(&derived), &environment).said(),
            Shown::root(&derived)
        );
        let place = Place::recorded(&recorded, Some(&derived), &environment);
        let said = place.said();
        assert!(said.as_str().contains(RECORD_FILE), "{said}");

        let mut renderings = Vec::new();
        for state in [State::Missing, State::Changed, State::Outdated] {
            let trouble = state.trouble(&said).expect("a trouble");
            renderings.extend(failure_renderings(CliError::Usage(trouble)));
        }
        std::fs::create_dir_all(recorded.parent().expect("a directory")).expect("a directory");
        kr_ipc::paths::write_owner_only_file(&recorded, b"what kr wrote\n").expect("writes");
        let Ok(Moved::Aside(aside)) = move_aside(&place) else {
            panic!("the file is moved");
        };
        std::fs::write(&recorded, b"written meanwhile\n").expect("somebody writes there");
        let left = put_back(&aside, &place).expect_err("not over the new file");
        assert!(left.as_str().contains(".kr-moving"), "{left}");
        renderings.extend(failure_renderings(CliError::HostUnavailable(left)));
        // A file under a name that is not a directory cannot be read, and is named by the record.
        let blocked = host.root().join(format!("{MARKER}-file"));
        std::fs::write(&blocked, b"").expect("a file");
        let under = blocked.join(format!("{LABEL}.plist"));
        let unread = move_aside(&Place::recorded(&under, Some(&derived), &environment))
            .expect_err("cannot be read");
        renderings.extend(failure_renderings(CliError::HostUnavailable(unread)));
        assert_unmarked("a path read back from the record", &renderings);
    }

    /// A command put to a manager that fails is said by how it ended; what it printed is the
    /// manager's own, and is not repeated.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_failed_command_is_said_by_how_it_ended() {
        use std::os::unix::process::ExitStatusExt as _;

        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(5 << 8),
            stdout: MARKER.as_bytes().to_vec(),
            stderr: format!("Failed to start {MARKER}.service").into_bytes(),
        };
        let said = refused(&Shown::said("systemctl --user start a.service"), &output);
        assert_eq!(
            said.as_str(),
            "systemctl --user start a.service ended with exit status: 5"
        );
        assert_unmarked(
            "a failed command",
            &failure_renderings(CliError::HostUnavailable(said)),
        );
    }

    /// KR-REQ-07.12: a launchd job runs the daemon with this installation's roots, in the
    /// environment's own directory, only when asked, in the session type its domain loads, and
    /// with every value escaped as a property list's string.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_launchd_job_is_started_only_when_asked_in_its_domains_session_type() {
        let arguments = vec![
            "/opt/k&r/kr-controller".to_owned(),
            "--runtime-dir".to_owned(),
            "/tmp/<runtime>".to_owned(),
        ];
        let graphical = platform::render(
            LABEL,
            Some("gui/501".to_owned()),
            arguments.clone(),
            "/state/dir",
            "/state/dir/controller.log",
        )
        .expect("renders");
        let contents = &graphical.contents;
        for expected in [
            "<string>/opt/k&amp;r/kr-controller</string>",
            "<string>/tmp/&lt;runtime&gt;</string>",
            "<key>RunAtLoad</key>\n\t<false/>",
            "<key>KeepAlive</key>\n\t<false/>",
            "<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>",
            "<key>WorkingDirectory</key>\n\t<string>/state/dir</string>",
            "<key>StandardOutPath</key>\n\t<string>/state/dir/controller.log</string>",
            "<key>Umask</key>\n\t<integer>63</integer>",
        ] {
            assert!(contents.contains(expected), "{expected}: {contents}");
        }
        assert!(
            graphical
                .path
                .ends_with(format!("Library/LaunchAgents/{LABEL}.plist"))
        );
        assert_eq!(graphical.target(), format!("gui/501/{LABEL}"));
        assert_eq!(graphical.program, "/opt/k&r/kr-controller");
        assert_eq!(graphical.arguments, arguments);
        let background = platform::render(
            LABEL,
            Some("user/501".to_owned()),
            arguments,
            "/state/dir",
            "/state/dir/controller.log",
        )
        .expect("renders");
        assert!(
            background
                .contents
                .contains("<key>LimitLoadToSessionType</key>\n\t<string>Background</string>")
        );
    }

    /// What launchd holds is read from its own description: the definition's file, the program,
    /// every argument and the working directory, and a process when there is one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_loaded_job_is_read_from_launchds_description() {
        let printed = "user/501/kr-controller-test = {\n\
                       \tactive count = 1\n\
                       \tpath = /Users/someone/Library/LaunchAgents/kr-controller-test.plist\n\
                       \tstate = running\n\
                       \n\
                       \tprogram = /opt/kr/kr-controller\n\
                       \targuments = {\n\
                       \t\t/opt/kr/kr-controller\n\
                       \t\t--state-dir\n\
                       \t\t/a b/c\n\
                       \t}\n\
                       \n\
                       \tworking directory = /state/dir\n\
                       \tdefault environment = {\n\
                       \t\tPATH => /usr/bin:/bin\n\
                       \t}\n\
                       \tpid = 4242\n\
                       \tendpoints = {\n\
                       \t\tstate = not running\n\
                       \t}\n\
                       }\n";
        let loaded = platform::Loaded::read(printed);
        assert_eq!(
            loaded,
            platform::Loaded::read(printed),
            "reading is deterministic"
        );
        assert_eq!(format!("{loaded:?}"), "Loaded { pid: Some(4242), .. }");
        let debug = loaded.parts();
        for expected in [
            "/Users/someone/Library/LaunchAgents/kr-controller-test.plist",
            "/opt/kr/kr-controller",
            "\"--state-dir\", \"/a b/c\"",
            "/state/dir",
            "4242",
        ] {
            assert!(debug.contains(expected), "{expected}: {debug}");
        }
        assert!(
            !debug.contains("PATH =>"),
            "nested sections are not arguments: {debug}"
        );
    }

    /// Launchd's description says whether it keeps a job alive, in its properties line or in a
    /// field of its own, and the start takes the daemon's end for the last of it only where the
    /// description lists its properties and `keepalive` is none of them. A description that lists
    /// none says nothing, so launchd may start the job again.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_loaded_job_is_without_restart_only_where_launchd_lists_properties_and_no_keepalive() {
        let described = |extra: &str| {
            platform::Loaded::read(&format!(
                "gui/501/{LABEL} = {{\n\tpath = /Users/someone/{LABEL}.plist\n\tstate = running\n\
                 {extra}\tpid = 4242\n}}\n"
            ))
        };
        assert!(
            described("\tproperties = runatload | inferred program\n").without_restart(),
            "properties are listed and keepalive is none of them"
        );
        assert!(
            described("\tproperties = runatload\n").without_restart(),
            "one property, not keepalive"
        );
        assert!(
            !described("\tproperties = keepalive | runatload\n").without_restart(),
            "keepalive is listed"
        );
        assert!(
            !described("\tproperties = runatload | KeepAlive\n").without_restart(),
            "keepalive is listed in another case"
        );
        assert!(
            !described("\tproperties = keepalive, runatload\n").without_restart(),
            "keepalive is listed with another separator"
        );
        assert!(
            !described("\tproperties = keepalive (conditional)\n").without_restart(),
            "keepalive is listed with more words than its own"
        );
        assert!(
            !described("\tkeepalive = {\n\t\tSuccessfulExit => false\n\t}\n").without_restart(),
            "a field of its own is a job that is kept alive, and no properties are listed"
        );
        assert!(
            !described("\tkeepalive = {\n\t}\n\tproperties = runatload\n").without_restart(),
            "a field of its own wins over a properties line that follows it"
        );
        assert!(
            !described("\tproperties = runatload\n\tkeepalive = {\n\t}\n").without_restart(),
            "a field of its own wins over a properties line that came first"
        );
        assert!(
            !described("").without_restart(),
            "no properties are listed, so nothing is known"
        );
        assert!(
            !described("\tendpoints = {\n\t\tkeepalive = 1\n\t}\n").without_restart(),
            "a nested line is not a field of the job, and nothing is known"
        );
        assert!(
            !described("\tendpoints = {\n\t\tproperties = runatload\n\t}\n").without_restart(),
            "a nested properties line is not the job's own, so it does not clear the job"
        );
    }

    /// `launchctl kickstart -p` names the process in a sentence, for example "service spawned with
    /// pid 4242", and the start takes the last number in it, as the controller does.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_process_a_kickstart_names_is_the_last_number_it_printed() {
        assert_eq!(
            platform::kickstart_pid(b"service spawned with pid 4242\n"),
            Some(4242)
        );
        assert_eq!(platform::kickstart_pid(b"4242\n"), Some(4242));
        assert_eq!(platform::kickstart_pid(b"no process is named\n"), None);
    }

    /// What launchd holds for a label, as `launchctl print` describes it: a job loaded from
    /// `path`, whose arguments after kr's own are `extra`.
    #[cfg(target_os = "macos")]
    fn held(path: &str, extra: &str) -> platform::Job {
        platform::Job::Loaded(platform::Loaded::read(&format!(
            "gui/501/{LABEL} = {{\n\
             \tpath = {path}\n\
             \tprogram = /opt/kr/kr-controller\n\
             \targuments = {{\n\
             \t\t/opt/kr/kr-controller\n\
             \t\t--state-dir\n\
             \t\t/state\n\
             {extra}\
             \t}}\n\
             \n\
             \tworking directory = /state/dir\n\
             \tpid = 4242\n\
             }}\n"
        )))
    }

    /// Once launchd has loaded the definition, it has to hold exactly that definition. Anything
    /// else is a failure that says what launchd holds instead in words of kr's own, never what it
    /// printed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_definition_just_loaded_is_held_as_written_or_said_without_what_launchd_printed() {
        let written = definition(
            &PathBuf::from(format!("/Users/someone/Library/LaunchAgents/{LABEL}.plist")),
            "the job\n",
        );
        let path = written.path.display().to_string();
        // The success control: launchd holds exactly the definition.
        assert_eq!(
            platform::loaded_as_written(&held(&path, ""), &written),
            Ok(())
        );
        let prefix =
            format!("launchd does not hold the definition just loaded as gui/501/{LABEL}: ");
        let nothing = platform::loaded_as_written(&platform::Job::NotLoaded, &written)
            .expect_err("nothing is held");
        assert_eq!(
            nothing.as_str(),
            format!("{prefix}it holds nothing under that label")
        );
        let foreign = platform::Job::Loaded(platform::Loaded::read(&format!(
            "gui/501/{LABEL} = {{\n\tpath = /Users/someone/{MARKER}/other.plist\n}}\n"
        )));
        let earlier = held(&path, &format!("\t\t{MARKER}\n"));
        let mut renderings = Vec::new();
        for (job, words) in [
            (foreign, "from a definition other than the one kr wrote"),
            (
                earlier,
                "an earlier form of gui/501/kr-controller-0d15ea5e-0000-4000-8000-000000000001, \
                 which runs as process 4242, with other arguments than the definition kr wrote; \
                 launchctl print gui/501/kr-controller-0d15ea5e-0000-4000-8000-000000000001 shows \
                 what it runs",
            ),
        ] {
            // The negative control: what launchd printed holds the marker, and the job read from
            // it holds it too, though its rendering does not.
            let platform::Job::Loaded(loaded) = &job else {
                panic!("a job is held");
            };
            assert!(loaded.parts().contains(MARKER), "{words}");
            renderings.push(format!("{job:?}"));
            let why = platform::loaded_as_written(&job, &written).expect_err("not as written");
            assert!(
                why.as_str().starts_with(&prefix) && why.as_str().contains(words),
                "{words}: {why}"
            );
            renderings.extend(failure_renderings(CliError::HostUnavailable(why)));
        }
        assert_unmarked("a definition just loaded", &renderings);
    }

    /// KR-REQ-07.12: a start request loads the definition where launchd holds nothing under its
    /// label, starts the job where launchd holds exactly the definition, and refuses anything else
    /// with its remedy. The check and the request both decide this way, each from what launchd
    /// holds when it asks.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_start_request_loads_starts_or_refuses_what_launchd_holds_when_it_asks() {
        let written = definition(
            &PathBuf::from(format!("/Users/someone/Library/LaunchAgents/{LABEL}.plist")),
            "the job\n",
        );
        let path = written.path.display().to_string();
        assert_eq!(
            platform::next(&platform::Job::NotLoaded, &written).ok(),
            Some(platform::Next::Load)
        );
        assert_eq!(
            platform::next(&held(&path, ""), &written).ok(),
            Some(platform::Next::Start)
        );
        for (job, what) in [
            (
                held("/Users/someone/Library/LaunchAgents/other.plist", ""),
                "from a definition other than the one kr wrote",
            ),
            (
                held(&path, "\t\t--worker\n"),
                "an earlier form of gui/501/kr-controller-0d15ea5e-0000-4000-8000-000000000001, \
                 which runs as process 4242, with other arguments than the definition kr wrote",
            ),
        ] {
            match platform::next(&job, &written) {
                Err(Refusal::NotSetUp(why)) => assert!(
                    why.as_str().contains(what)
                        && why
                            .as_str()
                            .contains(&format!("launchctl bootout gui/501/{LABEL}"))
                        && why.as_str().contains(SETUP_ACTION),
                    "{what}: {why}"
                ),
                other => panic!("{what}: {other:?}"),
            }
        }
    }

    /// What launchd printed about a job is never repeated: a refusal names kr's own file, the label
    /// and the domain as kr writes them, and says what differs in words of kr's own.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refusal_does_not_repeat_what_launchd_printed() {
        let written = definition(
            &PathBuf::from(format!("/Users/someone/Library/LaunchAgents/{LABEL}.plist")),
            "the job\n",
        );
        let path = written.path.display().to_string();
        let marked = platform::Job::Loaded(platform::Loaded::read(&format!(
            "gui/501/{LABEL} = {{\n\
             \tpath = /Users/someone/{MARKER}/other.plist\n\
             \tprogram = /opt/{MARKER}/kr-controller\n\
             }}\n"
        )));
        let earlier = platform::Job::Loaded(platform::Loaded::read(&format!(
            "gui/501/{LABEL} = {{\n\
             \tpath = {path}\n\
             \tprogram = /opt/{MARKER}/kr-controller\n\
             \targuments = {{\n\
             \t\t/opt/{MARKER}/kr-controller\n\
             \t\t--state-dir\n\
             \t\t{MARKER}\n\
             \t}}\n\
             \tworking directory = /{MARKER}\n\
             }}\n"
        )));
        for (job, words) in [
            (marked, "from a definition other than the one kr wrote"),
            (
                earlier,
                "with another program and other arguments and another working directory",
            ),
        ] {
            let Err(Refusal::NotSetUp(why)) = platform::next(&job, &written) else {
                panic!("{words}: refused");
            };
            assert!(
                why.as_str().contains(words)
                    && why
                        .as_str()
                        .contains(&format!("launchctl bootout gui/501/{LABEL}")),
                "{words}: {why}"
            );
            assert_unmarked(words, &failure_renderings(CliError::Usage(why)));
        }
        // The neutral control: the same job without the marker is kr's own.
        assert_eq!(
            platform::next(&held(&path, ""), &written).ok(),
            Some(platform::Next::Start)
        );
    }

    /// KR-REQ-07.12: a systemd user unit runs the daemon with this installation's roots, in the
    /// environment's own directory, only when started, with every word taken exactly as it is,
    /// a dollar sign in the program's own path included.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_user_unit_is_started_only_when_asked_and_takes_every_word_as_it_is() {
        let arguments = vec![
            "/opt/k r$HOME/kr-controller".to_owned(),
            "--state-dir".to_owned(),
            "/tmp/100%/$HOME/\"q\"\\".to_owned(),
        ];
        let unit = platform::render(
            LABEL,
            None,
            arguments.clone(),
            "/state/50%",
            "/state/50%/controller.log",
        )
        .expect("renders");
        let contents = &unit.contents;
        for expected in [
            "Type=exec\n",
            "ExecStart=\":/opt/k r$HOME/kr-controller\" \"--state-dir\" \"/tmp/100%%/$HOME/\\\"q\\\"\\\\\"\n",
            "WorkingDirectory=/state/50%%\n",
            "StandardOutput=append:/state/50%%/controller.log\n",
            "UMask=0077\n",
            "Restart=no\n",
        ] {
            assert!(contents.contains(expected), "{expected}: {contents}");
        }
        assert!(
            !contents.contains("[Install]"),
            "nothing enables it, so nothing starts it but a command: {contents}"
        );
        assert!(unit.path.ends_with(format!("systemd/user/{LABEL}.service")));
        assert_eq!(unit.target(), format!("{LABEL}.service"));
        assert_eq!(unit.program, "/opt/k r$HOME/kr-controller");
        assert_eq!(unit.arguments, arguments);
    }

    /// The user manager's word that it does not start the unit again is `Restart=no` with an empty
    /// `RestartForceExitStatus=`, both printed. Any other `Restart`, a status that forces a
    /// restart, and a line that is not printed say nothing of the kind.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_unit_restarts_no_more_only_where_the_manager_prints_no_restart_and_no_forced_status() {
        let printed = |restart: &str, forced: &str| {
            platform::Unit::read(&format!(
                "Type=exec\nMainPID=4242\nLoadState=loaded\n{restart}{forced}"
            ))
        };
        assert!(printed("Restart=no\n", "RestartForceExitStatus=\n").restarts_no_more());
        for other in [
            "on-failure",
            "always",
            "on-success",
            "on-abnormal",
            "on-abort",
        ] {
            assert!(
                !printed(&format!("Restart={other}\n"), "RestartForceExitStatus=\n")
                    .restarts_no_more(),
                "Restart={other}"
            );
        }
        assert!(
            !printed("Restart=no\n", "RestartForceExitStatus=1\n").restarts_no_more(),
            "a status that forces a restart"
        );
        assert!(
            !printed("Restart=no\n", "").restarts_no_more(),
            "no forced status line is printed"
        );
        assert!(
            !printed("", "RestartForceExitStatus=\n").restarts_no_more(),
            "no Restart line is printed"
        );
        assert!(
            !platform::Unit::read("").restarts_no_more(),
            "nothing is printed"
        );
        // The other keys that begin with the same word are not the policy.
        assert!(
            !printed("RestartUSec=100ms\n", "RestartForceExitStatus=\n").restarts_no_more(),
            "RestartUSec is not Restart"
        );
    }

    /// The unit kr writes, at `path`, as the user manager's comparisons below take it.
    #[cfg(target_os = "linux")]
    fn unit_written(path: &str) -> Definition {
        Definition {
            manager: Manager::Systemd,
            domain: None,
            ..definition(Path::new(path), "the unit\n")
        }
    }

    /// The command the user manager prints for the unit kr wrote, exactly.
    #[cfg(target_os = "linux")]
    fn printed_exactly(written: &Definition) -> String {
        format!(
            "{}start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }}",
            platform::printed(written)
        )
    }

    /// What `systemctl show` prints for a unit loaded from `fragment` with the drop-in list
    /// `drop_ins`, the command properties `commands` and the lines `extra`, as kr reads it.
    #[cfg(target_os = "linux")]
    fn shown(
        fragment: &str,
        drop_ins: &str,
        commands: &[(&str, &str)],
        extra: &str,
    ) -> platform::Unit {
        let mut printed = format!(
            "Type=exec\nMainPID=0\nLoadState=loaded\nFragmentPath={fragment}\n\
             NeedDaemonReload=no\n{extra}"
        );
        if !drop_ins.is_empty() {
            printed.push_str(&format!("DropInPaths={drop_ins}\n"));
        }
        for (property, command) in commands {
            printed.push_str(&format!("{property}={command}\n"));
        }
        platform::Unit::read(&printed)
    }

    /// The user manager runs the definition as kr wrote it when it loads the unit cleanly from
    /// kr's file, has read it since it changed, starts it as the file says and prints one command
    /// for it, the file's, program, words and flags as kr wrote them. Anything else is a
    /// difference, said by what differs, and every difference says how many drop-ins the manager
    /// reads and the commands that show the files and what the manager holds.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_user_unit_differs_when_the_manager_would_run_anything_but_the_definition() {
        let written = unit_written(&format!(
            "/home/some one/.config/systemd/user/{LABEL}.service"
        ));
        let unit_name = format!("{LABEL}.service");
        let path = written.path.display().to_string();
        let exact = printed_exactly(&written);
        assert_eq!(
            platform::printed(&written),
            "{ path=/opt/kr/kr-controller ; argv[]=/opt/kr/kr-controller --state-dir /state ; \
             flags=no-env-expand ; "
        );
        let only = [
            ("ExecStart", exact.as_str()),
            ("ExecStartEx", exact.as_str()),
        ];
        let unflagged = exact.replace("flags=no-env-expand", "flags=");

        assert_eq!(shown(&path, "", &only, "").difference(&written), None);

        // Drop-ins on disk, one of them under a directory with a space in its name, as
        // `systemctl show` quotes such a name.
        let host = kr_ipc::testing::TempHost::create();
        let drop_in = |directory: &str, name: &str, contents: &str| {
            let at = host.root().join(directory).join(name);
            std::fs::create_dir_all(at.parent().expect("a directory")).expect("a directory");
            std::fs::write(&at, contents).expect("a drop-in");
            let text = at.display().to_string();
            if text.contains(' ') {
                format!("\"{text}\"")
            } else {
                text
            }
        };
        let kept = [
            drop_in(
                &format!("some one/{LABEL}.service.d"),
                "limits.conf",
                "[Service]\nEnvironment=KR_TEST=1\nLimitNOFILE=4096\n",
            ),
            drop_in(
                "service.d",
                "10-timeout-abort.conf",
                "[Service]\nTimeoutStopFailureMode=abort\n",
            ),
            drop_in(
                "service.d",
                "20-commented.conf",
                "[Service]\n# ExecStart=/bin/true\n  ; Type=notify\n",
            ),
        ];
        assert_eq!(
            shown(&path, &kept.join(" "), &only, "").difference(&written),
            None,
            "drop-ins that leave the command alone are the host's and the person's"
        );
        for (name, contents, key) in [
            (
                "resplit.conf",
                "[Service]\nExecStart=\nExecStart=\":/opt/kr/kr-controller\" \"--state-dir /state\"\n",
                "ExecStart",
            ),
            ("type.conf", "[Service]\n  type = notify\n", "Type"),
            (
                "continued.conf",
                "[Service]\nEnvironment=A=1 \\\nExecStartPre=/bin/true\n",
                "ExecStartPre",
            ),
            (
                "unit.conf",
                "[Unit]\nExecCondition=/bin/true\n",
                "ExecCondition",
            ),
            (
                "split.conf",
                "[Service]\nExec\\\nStart=/bin/true\n",
                "a setting whose name starts with Exec",
            ),
        ] {
            let listed = drop_in(&format!("{LABEL}.service.d"), name, contents);
            let why = shown(&path, &listed, &only, "")
                .difference(&written)
                .expect("refused, though the command prints as kr wrote it");
            assert!(
                why.as_str().contains(&format!("one of them sets {key}"))
                    && why.as_str().contains(&format!(
                        "it reads one drop-in for it; systemctl --user cat {unit_name} shows the \
                         files it reads for it, and systemctl --user show {unit_name} what it holds"
                    )),
                "{name}: {why}"
            );
            assert!(
                !why.as_str().contains(name),
                "{name}: the drop-in's name is not repeated: {why}"
            );
        }
        let why = shown(&path, "/nowhere/gone.conf", &only, "")
            .difference(&written)
            .expect("a drop-in kr cannot read is refused");
        assert!(
            why.as_str().contains("kr cannot read one of them")
                && !why.as_str().contains("/nowhere"),
            "{why}"
        );
        let other = "{ path=/bin/true ; argv[]=/bin/true ; flags= ; start_time=[n/a] ; \
                     stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }";
        for (unit, what) in [
            (
                shown(&format!("/etc/systemd/user/{unit_name}"), "", &only, ""),
                format!("loads {unit_name} from a file other than the definition kr wrote, {path}"),
            ),
            (
                shown(&path, "", &[("ExecStartEx", other)], ""),
                "it holds ExecStartEx with a command kr did not write, where kr wrote one \
                 ExecStartEx command and Type=exec"
                    .to_owned(),
            ),
            (
                shown(&path, "", &[("ExecStartEx", unflagged.as_str())], ""),
                "ExecStartEx with a command kr did not write".to_owned(),
            ),
            (
                shown(
                    &path,
                    "",
                    &[("ExecStartEx", exact.as_str()), ("ExecStartPreEx", other)],
                    "",
                ),
                "it holds ExecStartPreEx with a command,".to_owned(),
            ),
            (
                shown(
                    &path,
                    "",
                    &[
                        ("ExecStartEx", exact.as_str()),
                        ("ExecStartEx", exact.as_str()),
                    ],
                    "",
                ),
                "it holds ExecStartEx with the command kr wrote, ExecStartEx with the command kr \
                 wrote,"
                    .to_owned(),
            ),
            (
                shown(
                    &path,
                    "",
                    &[("ExecReloadPostEx", other), ("ExecStartEx", exact.as_str())],
                    "",
                ),
                "it holds ExecReloadPostEx with a command,".to_owned(),
            ),
            (
                shown(&path, "", &[], ""),
                "ExecStartEx with no command".to_owned(),
            ),
            (
                shown(&path, "", &only, "Type=notify\n"),
                "it holds Type=notify,".to_owned(),
            ),
            (
                shown(&path, "", &only, "LoadState=bad-setting\n"),
                format!("holds {unit_name} as bad-setting"),
            ),
            (
                shown(&path, "", &only, "NeedDaemonReload=yes\n"),
                "since it last changed".to_owned(),
            ),
            (
                shown(&path, "\"/a b\\q.conf\"", &only, ""),
                "cannot read back which drop-ins".to_owned(),
            ),
            (
                shown(&path, "\"/a b\\q.conf\"", &only, "NeedDaemonReload=yes\n"),
                "escapes a character kr does not read back".to_owned(),
            ),
        ] {
            let why = unit.difference(&written).expect("a difference");
            assert!(why.as_str().contains(&what), "{what}: {why}");
            assert!(
                why.as_str().contains("drop-in")
                    && why.as_str().ends_with(&format!(
                        "systemctl --user cat {unit_name} shows the files it reads for it, and \
                         systemctl --user show {unit_name} what it holds"
                    )),
                "every difference says how many drop-ins the manager reads and which commands \
                 show what it does not repeat: {why}"
            );
        }
        let why = shown(
            &format!("/etc/systemd/user/{unit_name}"),
            "/x/y.service.d/a.conf",
            &only,
            "",
        )
        .difference(&written)
        .expect("a difference");
        assert!(
            why.as_str().contains(&format!(
                "it reads one drop-in for it; systemctl --user cat {unit_name} shows the files it \
                 reads for it, and systemctl --user show {unit_name} what it holds"
            )) && !why.as_str().contains("/x/y.service.d"),
            "{why}"
        );
        assert!(
            platform::Unit::read("LoadState=not-found\nFragmentPath=\n")
                .difference(&written)
                .expect("not read")
                .as_str()
                .contains("has not read the definition")
        );
    }

    /// What the user manager printed and what its drop-ins hold are never repeated: a difference
    /// says what differs in kr's words and the manager's fixed vocabularies, whatever the file it
    /// loads the unit from, the load state, the start type, a command, a command property, a
    /// drop-in's name and what it holds, and a list of drop-ins kr cannot read back.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_difference_does_not_repeat_what_the_user_manager_printed() {
        let written = unit_written(&format!(
            "/home/someone/.config/systemd/user/{LABEL}.service"
        ));
        let path = written.path.display().to_string();
        let exact = printed_exactly(&written);
        let host = kr_ipc::testing::TempHost::create();
        let directory = host.root().join(MARKER).join(format!("{LABEL}.service.d"));
        std::fs::create_dir_all(&directory).expect("a drop-in directory");
        let drop_in = directory.join(format!("{MARKER}.conf"));
        std::fs::write(&drop_in, format!("[Service]\nExecStart=/{MARKER}\n")).expect("a drop-in");
        let command = format!(
            "{{ path=/{MARKER} ; argv[]=/{MARKER} {MARKER} ; flags= ; start_time=[n/a] ; \
             stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }}"
        );
        for (place, printed) in [
            (
                "a load state",
                format!("LoadState={MARKER}\nFragmentPath=\n"),
            ),
            (
                "the file the unit is loaded from",
                format!("LoadState=loaded\nFragmentPath=/{MARKER}/{LABEL}.service\n"),
            ),
            (
                "a load state of kr's file",
                format!("LoadState={MARKER}\nFragmentPath={path}\n"),
            ),
            (
                "a drop-in, a command, a start type and a command property",
                format!(
                    "Type={MARKER}\nLoadState=loaded\nFragmentPath={path}\nNeedDaemonReload=no\n\
                     DropInPaths={}\nExecStartEx={command}\nExec{MARKER}Ex={command}\n",
                    drop_in.display()
                ),
            ),
            (
                "a drop-in list kr cannot read back",
                format!(
                    "Type=exec\nLoadState=loaded\nFragmentPath={path}\nNeedDaemonReload=no\n\
                     DropInPaths=\"/{MARKER}\\q.conf\"\nExecStartEx={exact}\n"
                ),
            ),
        ] {
            let unit = platform::Unit::read(&printed);
            // The negative control: what the user manager printed holds the marker. A list kr
            // cannot read back is dropped as it is read, so the unit kr read may not hold it.
            assert!(printed.contains(MARKER), "{place}");
            let why = unit.difference(&written).expect("a difference");
            assert_unmarked(place, &failure_renderings(CliError::HostUnavailable(why)));
        }
        // The neutral control: kr's own unit, as the manager prints it, is no difference.
        assert_eq!(
            shown(&path, "", &[("ExecStartEx", exact.as_str())], "").difference(&written),
            None
        );
    }

    /// A drop-in is scanned line by line for a key that could set the daemon's command or its
    /// start type, and anything that could be such a key is taken for one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_drop_in_that_could_set_the_command_is_found_line_by_line() {
        for (contents, key) in [
            ("[Service]\nExecStart=/bin/true\n", Some("ExecStart")),
            (
                "[Service]\n  ExecStopPost = /bin/true\n",
                Some("ExecStopPost"),
            ),
            ("[Service]\nexecstart=/bin/true\n", Some("execstart")),
            (
                "[Service]\nExecReloadPost=/bin/true\n",
                Some("ExecReloadPost"),
            ),
            ("[Service]\nType=notify\n", Some("Type")),
            ("[Unit]\nExecCondition=/bin/true\n", Some("ExecCondition")),
            (
                "[Service]\nEnvironment=A=1 \\\nExecStart=x\n",
                Some("ExecStart"),
            ),
            (
                "[Service]\nExecStart\\\n=\nExecStart\\\n=/opt/kr/kr-controller\n",
                Some("ExecStart"),
            ),
            (
                "[Service]\r\nExecStart\\\r\n=/bin/true\r\n",
                Some("ExecStart"),
            ),
            ("[Service]\rExecStart=/bin/true\r", Some("ExecStart")),
            ("[Service]\0ExecStart=/bin/true\0", Some("ExecStart")),
            ("\u{feff}ExecStart=/bin/true\n", Some("ExecStart")),
            (
                "[Service]\nEnvironment=A=1 \\\n# a note\nExecStart=/bin/true\n",
                Some("ExecStart"),
            ),
            ("[Service]\nExec\\\nStart=/bin/true\n", Some("Exec Start")),
            ("[Service]\nEnvironment=ExecStart=x\nTimeoutSec=5\n", None),
            ("[Service]\n# ExecStart=x\n; Type=notify\n", None),
            ("[Service]\nTimeoutStopFailureMode=abort\n", None),
            ("", None),
        ] {
            assert_eq!(
                platform::command_key(contents).as_deref(),
                key,
                "{contents:?}"
            );
        }
    }

    /// A `DropInPaths` value is read back name for name: as printed where a name needs no quotes,
    /// with its escapes undone where it is quoted, and refused where it is printed another way.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_list_of_drop_ins_is_read_back_exactly_or_refused() {
        assert_eq!(platform::drop_ins(""), Ok(Vec::new()));
        assert_eq!(
            platform::drop_ins(
                "/usr/lib/systemd/user/service.d/10-timeout-abort.conf \
                 \"/home/some one/x.service.d/a \\\"b\\\" \\\\ \\$c \\`d.conf\" /e/f.conf"
            ),
            Ok(vec![
                PathBuf::from("/usr/lib/systemd/user/service.d/10-timeout-abort.conf"),
                PathBuf::from("/home/some one/x.service.d/a \"b\" \\ $c `d.conf"),
                PathBuf::from("/e/f.conf"),
            ])
        );
        for refused in [
            "\"/a\\nb.conf\"",
            "\"/a b.conf",
            "\"/a b.conf\"/c.conf",
            "/a.conf ",
            "/a;b.conf",
            "/a  /b.conf",
        ] {
            assert!(
                platform::drop_ins(refused).is_err(),
                "{refused:?} is refused rather than guessed at"
            );
        }
        // A refusal says why, and not what the list held.
        for refused in [
            format!("\"/{MARKER}\\q.conf\""),
            format!("/{MARKER};.conf"),
            format!("\"/{MARKER} b.conf"),
        ] {
            let why = platform::drop_ins(&refused).expect_err("refused");
            assert!(
                why.as_str().starts_with("the list systemctl printed "),
                "{why}"
            );
            assert_unmarked(
                "a drop-in list kr cannot read back",
                &failure_renderings(CliError::HostUnavailable(why)),
            );
        }
    }

    /// A file moved out of the way is said as moved, never by where it went.
    #[test]
    fn a_moved_file_renders_without_its_path() {
        let moved = Moved::Aside(std::path::PathBuf::from("kr-marker-7c1e"));
        assert_eq!(format!("{moved:?}"), "Aside(..)");
        assert_eq!(format!("{:?}", Moved::NotRegular), "NotRegular");
    }

    /// KR-REQ-07.12: the setup names each drop-in the user manager applies besides the definition
    /// by its path, whatever its names hold, in its lines and in its document; the paths are the
    /// content the person asked for, and nothing else in the note is.
    #[test]
    fn the_setup_names_each_drop_in_the_manager_applies_by_its_path() {
        use crate::output::planted::{only_asked, only_asked_lines};

        let drop_ins = [
            PathBuf::from(format!("/etc/systemd/user/service.d/10-{MARKER}.conf")),
            PathBuf::from(format!(
                "/home/someone/.config/systemd/user/{LABEL}.service.d/{MARKER} policy.conf"
            )),
        ];
        let said = || Shown::said("kr-controller-0d15ea5e-0000-4000-8000-000000000001.service");
        let note = applied_drop_ins(said(), &drop_ins);
        assert_eq!(
            note.text(),
            format!(
                "the user manager runs {} as kr wrote it, and applies what else these drop-ins \
                 set for it: {}, {}",
                said().as_str(),
                kr_client::shown::spelled(&drop_ins[0]),
                kr_client::shown::spelled(&drop_ins[1])
            )
        );
        only_asked_lines(
            "the drop-ins the manager applies",
            std::slice::from_ref(&note),
        );

        let document = crate::output::Document::new().with("notes", vec![note]);
        assert_eq!(
            only_asked("the drop-ins the manager applies", &document),
            std::iter::once("notes[]".to_owned()).collect()
        );
        let notes = document.json()["notes"].clone();
        assert!(
            drop_ins.iter().all(|drop_in| notes[0]
                .as_str()
                .is_some_and(|note| note.contains(&kr_client::shown::spelled(drop_in)))),
            "{notes}"
        );
    }

    /// The stand-ins for the manager's command in the cases below are programs of this machine: one
    /// that cannot be run, one that ends with a failure at once, and one that takes the request and
    /// does not answer inside the bound.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn asked_of_a_stand_in() -> Shown {
        Shown::said("the manager's stand-in")
    }

    /// A command that cannot be run asked the manager nothing: its failure is the manager not being
    /// asked, and it leaves no daemon that may still start.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_manager_whose_command_cannot_be_run_was_not_asked() {
        let unanswered = run_within(
            Duration::from_secs(5),
            "/nonexistent/kr-manager-stand-in",
            &[],
            &[],
            &asked_of_a_stand_in(),
        )
        .expect_err("the command cannot be run");
        assert!(!unanswered.timed_out);
        assert!(
            unanswered.why.to_string().contains("could not be run"),
            "{}",
            unanswered.why
        );
        let refusal = unanswered.refusal();
        assert!(matches!(refusal, Refusal::Failed(_)), "{refusal:?}");
        assert!(!refusal.may_still_start());
    }

    /// A command that refuses at once answered: what it ended with is the manager's refusal, which
    /// the start says as a failure, and it leaves no daemon that may still start.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_manager_that_refuses_at_once_has_answered_and_nothing_may_still_start() {
        let asked = asked_of_a_stand_in();
        let output = run_within(
            Duration::from_secs(30),
            "/bin/sh",
            &["-c", "exit 3"],
            &[],
            &asked,
        )
        .expect("the command answers");
        assert_eq!(output.status.code(), Some(3));
        let refusal = Refusal::Failed(refused(&asked, &output));
        assert!(!refusal.may_still_start());
    }

    /// A command that takes the request and does not answer inside the bound was asked and gave no
    /// answer: the manager may still carry the request out, so the requested daemon may still start.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_manager_that_takes_the_request_and_does_not_answer_in_time_may_still_start_the_daemon() {
        let unanswered = run_within(
            Duration::from_secs(1),
            "/bin/sh",
            &["-c", "sleep 30"],
            &[],
            &asked_of_a_stand_in(),
        )
        .expect_err("the command does not answer");
        assert!(unanswered.timed_out);
        assert!(
            unanswered
                .why
                .to_string()
                .contains("did not answer within 1 seconds"),
            "{}",
            unanswered.why
        );
        let refusal = unanswered.refusal();
        assert!(matches!(refusal, Refusal::NoAnswer(_)), "{refusal:?}");
        assert!(refusal.may_still_start());
    }

    /// What a child of the case checks, with the variable removed: the runner refuses a
    /// `launchctl` command that changes the manager and starts nothing, and a read reaches the
    /// program.
    #[test]
    #[ignore = "run by a child of the case with the variable removed"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_runner_fixture_for_a_run_that_did_not_ask() {
        use kr_ipc::testing::account_launchd::{REFUSAL, VARIABLE, place_fake_in};

        assert!(
            std::env::var_os(VARIABLE).is_none(),
            "the child has the variable removed"
        );
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let (program, ran) = place_fake_in(folder.path());
        let program = program.to_str().expect("a path that is text");
        let asked = Shown::said("the probe");

        let refused = run(
            program,
            &["bootstrap", "gui/501", "/x/y.plist"],
            &[],
            &asked,
        )
        .expect_err("a change that a run that did not ask is given to run is refused");
        assert!(refused.why.to_string().contains(REFUSAL), "{}", refused.why);
        assert!(!ran.exists(), "the refused change started the program");

        run(program, &["print", "gui/501"], &[], &asked).expect("a read is run");
        assert!(ran.exists(), "a read did not reach the program");
    }

    /// The command line's runner of service-manager commands refuses a `launchctl` command that
    /// changes the manager when the run did not ask, without starting the program.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_command_lines_service_manager_runner_refuses_a_launchctl_change_when_the_run_did_not_ask()
     {
        let child = kr_ipc::testing::account_launchd::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_run_that_did_not_ask"
            ),
            None,
        );
        assert!(
            child.passed,
            "the runner of a run that did not ask:\n{}",
            child.log
        );
    }

    /// What a child of the case checks, with a stand-in named: the runner starts the stand-in for
    /// a `launchctl` command, and never the program it was given.
    #[test]
    #[ignore = "run by a child of the case with a stand-in named"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_runner_fixture_for_a_run_that_names_a_stand_in() {
        kr_ipc::testing::manager_stand_in::assert_runner_starts_the_stand_in(|program| {
            run(
                program.to_str().expect("a path that is text"),
                &["print", "gui/501"],
                &[],
                &Shown::said("the probe"),
            )
            .is_ok()
        });
    }

    /// What a child of the case checks, in a marked installation with the variable removed: the
    /// runner starts nothing.
    #[test]
    #[ignore = "run by a child of the case, copied into a marked folder, with the variable removed"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_runner_fixture_for_a_marked_installation_with_no_variable() {
        kr_ipc::testing::manager_stand_in::assert_runner_refuses_a_marked_installation_with_no_variable(
            |program| {
                run(
                    program.to_str().expect("a path that is text"),
                    &["print", "gui/501"],
                    &[],
                    &Shown::said("the probe"),
                )
                .is_ok()
            },
        );
    }

    /// The command line's runner of service-manager commands starts a run's stand-in in the place of
    /// `launchctl` and never the program it was given, and starts nothing in a marked installation
    /// whose run lost the variable.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_command_lines_service_manager_runner_starts_the_stand_in_and_never_the_real_program() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = kr_ipc::testing::manager_stand_in::place_installation(folder.path());
        let named = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_run_that_names_a_stand_in"
            ),
            Some(stand_in.as_os_str()),
            None,
        );
        assert!(
            named.passed,
            "the runner of a run that names a stand-in:\n{}",
            named.log
        );
        let marked = kr_ipc::testing::PrivateTempDir::create();
        let _ = kr_ipc::testing::manager_stand_in::place_installation(marked.path());
        let lost = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_marked_installation_with_no_variable"
            ),
            None,
            Some(marked.path()),
        );
        assert!(
            lost.passed,
            "the runner of a marked installation with no variable:\n{}",
            lost.log
        );
    }

    /// What a child of the case checks, with the variable removed: a launchd definition carries no
    /// environment, and a host's startup is refused before a definition is written.
    #[test]
    #[ignore = "run by a child of the case with the variable removed"]
    #[cfg(target_os = "macos")]
    fn the_definition_fixture_for_a_run_that_did_not_ask() {
        use kr_ipc::testing::account_launchd::{REFUSAL, VARIABLE};

        assert!(
            std::env::var_os(VARIABLE).is_none(),
            "the child has the variable removed"
        );
        let written = platform::render(
            LABEL,
            Some("gui/501".to_owned()),
            vec!["/opt/kr/kr-controller".to_owned()],
            "/state/dir",
            "/state/log",
        )
        .expect("a definition");
        assert!(
            !written.contents.contains("EnvironmentVariables")
                && !written.contents.contains(VARIABLE),
            "a run that did not ask writes no variable: {}",
            written.contents
        );
        let refusal = platform::available().expect_err("a host's startup is refused");
        assert!(refusal.to_string().contains(REFUSAL), "{refusal}");
    }

    /// What a child of the case checks, with the variable set to `1`: the definition carries the
    /// variable with the value `1`, and the host's startup is not refused.
    #[test]
    #[ignore = "run by a child of the case with the variable set"]
    #[cfg(target_os = "macos")]
    fn the_definition_fixture_for_a_run_that_asked() {
        use kr_ipc::testing::account_launchd::VARIABLE;

        let written = platform::render(
            LABEL,
            Some("gui/501".to_owned()),
            vec!["/opt/kr/kr-controller".to_owned()],
            "/state/dir",
            "/state/log",
        )
        .expect("a definition");
        let entry = format!(
            "<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>{VARIABLE}</key>\n\t\t<string>1</string>\n\t</dict>"
        );
        assert!(
            written.contents.contains(&entry),
            "a run that asked writes the variable: {}",
            written.contents
        );
        platform::available().expect("a host's startup is not refused");
    }

    /// The job a run writes carries the run's asking, with the value `1`, so that the daemon
    /// launchd starts asks too, and a run that did not ask writes none and writes no definition of
    /// a host's startup at all.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_job_the_command_line_writes_carries_the_run_ask_only_when_the_run_asked() {
        use kr_ipc::testing::account_launchd::run_fixture;

        let without = run_fixture(
            concat!(
                module_path!(),
                "::the_definition_fixture_for_a_run_that_did_not_ask"
            ),
            None,
        );
        assert!(without.passed, "a run that did not ask:\n{}", without.log);
        let with = run_fixture(
            concat!(
                module_path!(),
                "::the_definition_fixture_for_a_run_that_asked"
            ),
            Some("1"),
        );
        assert!(with.passed, "a run that asked:\n{}", with.log);
        // Only exactly `1` asks, so only that is written.
        assert_eq!(platform::asked_entries(false), "");
        assert!(platform::asked_entries(true).contains("<string>1</string>"));
    }
}
