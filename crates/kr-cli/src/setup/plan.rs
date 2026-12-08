//! The steps of `kr setup`, which of them run, what each one came to, and the record that later
//! commands read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use serde::{Deserialize, Serialize};

/// One step of the guided run. The steps run in the order they are listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// Read the system, the program store and whether Git is there.
    Check,
    /// Put `kr` on the search path.
    Path,
    /// Add the shell entry.
    Shell,
    /// Choose how the host starts.
    Startup,
    /// Join the network.
    Network,
    /// Start the host's daemon.
    Start,
    /// Start the host when the person signs in.
    Login,
    /// Start the host when the system starts, where it can.
    Boot,
    /// Keep the person's service manager running after the last sign-out, so that the boot start
    /// works.
    Linger,
    /// Keep a laptop awake while an agent works.
    Power,
    /// Connect the agents found on the search path.
    Agents,
    /// Add the terminal profile.
    Terminal,
    /// Sign this computer in to a KalaReach account, which the relay needs to serve it.
    Account,
    /// Pair the first phone.
    Pair,
}

impl Step {
    /// Every step, in the order they run.
    pub const ALL: [Self; 14] = [
        Self::Check,
        Self::Path,
        Self::Shell,
        Self::Startup,
        Self::Network,
        Self::Start,
        Self::Login,
        Self::Boot,
        Self::Linger,
        Self::Power,
        Self::Agents,
        Self::Terminal,
        Self::Account,
        Self::Pair,
    ];

    /// The name `--skip` takes and `setup.json` records.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Path => "path",
            Self::Shell => "shell",
            Self::Startup => "startup",
            Self::Network => "network",
            Self::Login => "login",
            Self::Start => "start",
            Self::Boot => "boot",
            Self::Linger => "linger",
            Self::Power => "power",
            Self::Agents => "agents",
            Self::Terminal => "terminal",
            Self::Account => "account",
            Self::Pair => "pair",
        }
    }

    /// The step a `--skip` name stands for.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.id() == id)
    }

    /// What the step is called in the run.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Check => "Check this system",
            Self::Path => "Put kr on your search path",
            Self::Shell => "Set up the shell entry",
            Self::Startup => "Choose how the host starts",
            Self::Network => "Join the network",
            Self::Login => "Start the host when you sign in",
            Self::Start => "Start the host",
            Self::Boot => "Start the host when the system starts",
            Self::Linger => "Keep your service manager running after you sign out",
            Self::Power => "Keep this computer awake while an agent works",
            Self::Agents => "Connect your agents",
            Self::Terminal => "Add the terminal profile",
            Self::Account => "Sign this computer in",
            Self::Pair => "Pair your phone",
        }
    }

    /// What the step does, in one line, said before it does it.
    #[must_use]
    pub const fn does(self) -> &'static str {
        match self {
            Self::Check => {
                "Reads the system, the program store and whether Git is installed. Changes nothing."
            }
            Self::Path => {
                "Adds one marked block to your shell's profile, so that a new terminal finds `kr`."
            }
            Self::Shell => {
                "Runs `kr shell install`: one marked entry in your shell's startup files."
            }
            Self::Startup => {
                "Runs `kr host startup --set standalone`: `kr new` starts the host's daemon itself."
            }
            Self::Network => {
                "Runs `kr host network --join`: reads the service's description and writes the relay and discovery settings."
            }
            Self::Login => {
                "Runs `kr host login-item install`: the host starts when you sign in. Asked on macOS and on a Linux desktop."
            }
            Self::Start => {
                "Runs `kr host restart`: starts the host's daemon with no session, and replaces one that runs. No session is stopped and its workers keep running; a phone's connection closes until the new daemon is up."
            }
            Self::Boot => {
                "On Linux, for a host whose keys are in the owner-only directory, runs `kr host startup --set service --boot`: your service manager starts the daemon when it starts, instead of `kr new` starting it."
            }
            Self::Linger => {
                "After a boot start, runs `kr host linger --enable`: your service manager, and so the daemon, then starts at boot, not at your next sign-in. Never uses `sudo`."
            }
            Self::Power => {
                "On a computer with a battery, runs `kr host power --set <choice>` so that the computer stays awake while an agent works."
            }
            Self::Agents => {
                "Runs `kr skill install` at user scope for `claude` and `codex`, where your search path has them."
            }
            Self::Terminal => {
                "Runs `kr host terminal-profile install` for each supported terminal program you have: each new window becomes a session."
            }
            Self::Account => {
                "Runs `kr account sign-in`, so that your phone reaches this computer away from your home network. You can skip it."
            }
            Self::Pair => {
                "Shows how to get the phone app, waits for Enter, then runs `kr pair`: the pairing code and the value to compare."
            }
        }
    }

    /// Whether the step asks before it changes anything.
    #[must_use]
    pub const fn asks(self) -> bool {
        matches!(
            self,
            Self::Path
                | Self::Shell
                | Self::Startup
                | Self::Network
                | Self::Start
                | Self::Login
                | Self::Boot
                | Self::Linger
                | Self::Power
                | Self::Agents
                | Self::Terminal
                | Self::Account
        )
    }

    /// The answer a question of this step has when the person only presses return, and the answer
    /// `--yes` gives it. A step that makes the host start by itself, or changes the computer's
    /// power policy, has the answer no.
    #[must_use]
    pub const fn default_yes(self) -> bool {
        !matches!(
            self,
            Self::Terminal | Self::Login | Self::Boot | Self::Linger | Self::Power
        )
    }
}

/// What one step came to.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The step changed something, and said what.
    Done,
    /// The step found its work already done and changed nothing.
    AlreadyDone,
    /// The person named the step in `--skip`.
    Skipped,
    /// The person answered no, or the answer `--yes` gives to this question is no.
    Declined,
    /// The step had nothing to work on.
    NotNeeded,
    /// The step could not finish yet, and says what to run later. The run still succeeds.
    Pending(Shown),
    /// The step could not finish, and something else must be put right first: the words name that
    /// first step. The run still succeeds, and what the step's own command would do next fails
    /// until the first step is done.
    Blocked(Shown),
    /// The step failed. The run fails.
    Failed(Shown),
    /// The run refused to start, and nothing was changed.
    Refused(Shown),
}

impl Outcome {
    /// The word that names the outcome in the run and in `--json`.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::AlreadyDone => "already done",
            Self::Skipped => "skipped",
            Self::Declined => "declined",
            Self::NotNeeded => "nothing to do",
            Self::Pending(_) | Self::Blocked(_) => "not done yet",
            Self::Failed(_) => "failed",
            Self::Refused(_) => "refused",
        }
    }

    /// What the outcome adds to its word, where it adds anything.
    #[must_use]
    pub const fn detail(&self) -> Option<&Shown> {
        match self {
            Self::Pending(detail)
            | Self::Blocked(detail)
            | Self::Failed(detail)
            | Self::Refused(detail) => Some(detail),
            _ => None,
        }
    }

    /// Whether the outcome fails the run.
    #[must_use]
    pub const fn fails(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Refused(_))
    }

    /// Whether the step's work stands after this outcome.
    #[must_use]
    pub const fn holds(&self) -> bool {
        matches!(self, Self::Done | Self::AlreadyDone)
    }
}

/// The sentence that ends a run in which the account step did not sign this computer in. Where the
/// sign-in can work as the next act (the step was skipped or declined, or a sign-in did not
/// finish) it names the sign-in. Where something else comes first (no host answers, the
/// configuration lets the host sign in nowhere, the relay's right is missing) it is the step's own
/// words, which name that first step.
#[must_use]
pub fn account_later(results: &[(Step, Outcome)]) -> Option<Shown> {
    results.iter().find_map(|(step, outcome)| {
        if *step != Step::Account {
            return None;
        }
        match outcome {
            Outcome::Skipped | Outcome::Declined | Outcome::Pending(_) => Some(Shown::said(
                "To use your phone away from your home network, run `kr account sign-in`.",
            )),
            Outcome::Blocked(words) => Some(words.clone()),
            _ => None,
        }
    })
}

/// Whether a step of this run ran by a yes, which is a question that got yes or `--yes`: only
/// then does the run keep a record. The check changes nothing, so it never counts, and a step
/// that found its work done, or that was declined, skipped or left pending, ran nothing.
#[must_use]
pub fn acted(results: &[(Step, Outcome)]) -> bool {
    results
        .iter()
        .any(|(step, outcome)| *step != Step::Check && matches!(outcome, Outcome::Done))
}

/// Which steps run, and whether the questions are asked.
#[derive(Clone, Debug)]
pub struct Plan {
    skipped: Vec<Step>,
    yes: bool,
}

impl Plan {
    /// Reads the `--skip` names and `--yes`.
    ///
    /// # Errors
    ///
    /// Refuses a name that is not a step, and says which names are.
    pub fn new(skip: &[String], yes: bool) -> Result<Self, Shown> {
        let mut skipped = Vec::new();
        for name in skip {
            match Step::from_id(name) {
                Some(step) => skipped.push(step),
                None => {
                    return Err(Shown::said(
                        "--skip names something that is not a step; the steps are check, path, \
                         shell, startup, network, start, login, boot, linger, power, agents, \
                         terminal, account and pair",
                    ));
                }
            }
        }
        Ok(Self { skipped, yes })
    }

    /// Whether the person skipped `step`.
    #[must_use]
    pub fn skips(&self, step: Step) -> bool {
        self.skipped.contains(&step)
    }

    /// Whether every question takes its default answer without asking.
    #[must_use]
    pub const fn yes(&self) -> bool {
        self.yes
    }
}

/// What setup recorded in the state directory: the steps whose work stands, and the files that
/// hold the search path block (the startup files). It is a summary for the person and for "already
/// done", and `kr host uninstall` takes the search path block out of each startup file that it
/// names; every other integration keeps a record of its own, which its own removal reads.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The record's format.
    #[serde(default)]
    pub version: u32,
    /// The steps whose work stands, each with the word of its outcome.
    #[serde(default)]
    pub steps: BTreeMap<String, String>,
    /// The files that hold the search path block.
    #[serde(default)]
    pub path_files: Vec<PathBuf>,
}

/// What reading the record found.
pub enum Loaded {
    /// No record is there.
    Absent,
    /// A record of this format.
    Found(Record),
    /// A record that a newer `kr` wrote, with its version: setup does not rewrite it.
    Newer(u32),
    /// A record larger than setup reads, and why it is left: its version cannot be read, so it can
    /// be a newer one, and setup does not use or rewrite it.
    Large(Shown),
    /// A record that cannot be used, and why: setup treats it as absent.
    Damaged(Shown),
}

/// What keeping the record came to.
pub enum Wrote {
    /// There was nothing new to keep, and nothing was written.
    Unchanged,
    /// The record was written; the words say what was done to the state directory, where
    /// anything was.
    Written(Option<Shown>),
}

/// The format of a record, read before the rest of it: a record of a newer format may hold any
/// other fields.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    version: Option<u64>,
}

/// The most of the record that setup reads.
const RECORD_LIMIT: u64 = 64 * 1024;

/// The words a step's work stands in: what [`Record::note`] writes.
const STANDING: [&str; 2] = ["done", "already done"];

/// The count that keeps every temporary name of this process apart.
static TEMPORARIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Record {
    /// The file the record is kept in, in the state directory.
    pub const FILE: &'static str = "setup.json";

    /// The format that this build writes and reads.
    pub const VERSION: u32 = 1;

    /// Reads the record: bounded, and without following a link at its name. Steps that this build
    /// does not know, and values that are not one of the words of a step whose work stands, are
    /// not carried on.
    #[must_use]
    pub fn read(state_root: &Path) -> Loaded {
        let path = state_root.join(Self::FILE);
        let damaged = |why: Shown| {
            Loaded::Damaged(shown!(
                "the setup record {} could not be used ({}); setup goes on as if there were none",
                Shown::root(&path),
                why
            ))
        };
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::Absent,
            Err(error) => return damaged(Shown::io(&error)),
            Ok(metadata) if !metadata.is_file() => {
                return damaged(Shown::said("it is not a regular file"));
            }
            Ok(_) => {}
        }
        let bytes = match read_record_file(&path) {
            Ok(bytes) => bytes,
            Err(error) => return damaged(Shown::io(&error)),
        };
        if bytes.len() as u64 > RECORD_LIMIT {
            return Loaded::Large(shown!(
                "the setup record {} is larger than {} bytes, so setup cannot tell which kr wrote it; it does not use or change it",
                Shown::root(&path),
                RECORD_LIMIT
            ));
        }
        let Ok(header) = serde_json::from_slice::<Header>(&bytes) else {
            return damaged(Shown::said("it is not a setup record"));
        };
        match header.version {
            Some(version) if version > u64::from(Self::VERSION) => {
                return Loaded::Newer(u32::try_from(version).unwrap_or(u32::MAX));
            }
            Some(version) if version == u64::from(Self::VERSION) => {}
            _ => return damaged(Shown::said("it has no version that this build knows")),
        }
        let Ok(mut record) = serde_json::from_slice::<Self>(&bytes) else {
            return damaged(Shown::said("it does not have the form of a setup record"));
        };
        record.steps.retain(|step, word| {
            Step::from_id(step).is_some() && STANDING.contains(&word.as_str())
        });
        record.path_files.retain(|file| file.is_absolute());
        Loaded::Found(record)
    }

    /// Writes the record, whole, and replaces the old one in one step: a temporary file with a
    /// name of its own, made exclusively and owner only, is written and synced, then renamed over
    /// the record, and the directory is synced. A state directory that is a link, that belongs to
    /// another user or that is not a directory is refused. A directory that others can use is
    /// tightened, and the words that say so come back.
    ///
    /// # Errors
    ///
    /// Says that the record could not be written, with its path and the cause.
    pub fn write(&self, state_root: &Path) -> Result<Option<Shown>, Shown> {
        let target = state_root.join(Self::FILE);
        let failed = |why: Shown| {
            shown!(
                "the setup record {} could not be written: {}",
                Shown::root(&target),
                why
            )
        };
        let bytes = serde_json::to_vec(self)
            .map_err(|_| failed(Shown::said("the record could not be made")))?;
        let note = prepare_directory(state_root)?;
        let temporary =
            write_temporary(state_root, &bytes).map_err(|error| failed(Shown::io(&error)))?;
        let moved = std::fs::rename(&temporary, &target).and_then(|()| sync_directory(state_root));
        if let Err(error) = moved {
            // This process made the temporary file just now, under its own name.
            let _ = std::fs::remove_file(&temporary);
            return Err(failed(Shown::io(&error)));
        }
        Ok(note)
    }

    /// Keeps the record where this run changed something that it records and the record holds
    /// something that the one this run read, `read`, did not. A run in which no step ran by a yes,
    /// or one that has nothing new to keep, writes nothing, not even the directory: `acted` says
    /// whether a step ran (see [`acted`]). A record that a newer `kr` wrote, or that is too large
    /// to read, is never replaced.
    ///
    /// # Errors
    ///
    /// Says that the record could not be written, as [`Self::write`] does.
    pub fn keep(&self, read: &Loaded, state_root: &Path, acted: bool) -> Result<Wrote, Shown> {
        let none = Self::default();
        let baseline = match read {
            Loaded::Newer(_) | Loaded::Large(_) => return Ok(Wrote::Unchanged),
            Loaded::Found(record) => record,
            Loaded::Absent | Loaded::Damaged(_) => &none,
        };
        if !acted || self == baseline {
            Ok(Wrote::Unchanged)
        } else {
            self.write(state_root).map(Wrote::Written)
        }
    }

    /// The record that a run starts from, given what reading found: the one read, or none.
    #[must_use]
    pub fn start_from(read: &Loaded) -> Self {
        match read {
            Loaded::Found(record) => record.clone(),
            _ => Self::default(),
        }
    }

    /// Whether the record says the step's work stands.
    #[must_use]
    pub fn holds(&self, step: Step) -> bool {
        self.steps
            .get(step.id())
            .is_some_and(|word| STANDING.contains(&word.as_str()))
    }

    /// Notes what a step came to: a step whose work stands is recorded, and one that came to
    /// anything else keeps the record it had. The check changes nothing, so it leaves nothing to
    /// keep.
    pub fn note(&mut self, step: Step, outcome: &Outcome) {
        if outcome.holds() && step != Step::Check {
            self.version = Self::VERSION;
            self.steps
                .insert(step.id().to_owned(), outcome.word().to_owned());
        }
    }
}

kr_client::debug_as_name!(Record);

/// Reads the record file, without following a link at its name and without blocking on a file
/// that is not a regular one.
fn read_record_file(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Makes the state directory ready for the record: a directory that is not there is made owner
/// only; a link, another user's directory and a file that is not a directory are refused; a
/// directory that group or others can use is tightened to owner only, and the words say so.
fn prepare_directory(state_root: &Path) -> Result<Option<Shown>, Shown> {
    let refuse = |why: Shown| {
        shown!(
            "the setup record could not be written: the state directory {} {}",
            Shown::root(state_root),
            why
        )
    };
    // The path's own last name is judged: a name that ends in a separator would lead through a link
    // to its target, and hide the link.
    let own_name: PathBuf = state_root.components().collect();
    let metadata = match std::fs::symlink_metadata(&own_name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            kr_ipc::paths::create_dir_all_owner_only(state_root).map_err(|error| {
                shown!(
                    "the setup record could not be written: {} could not be made: {}",
                    Shown::root(state_root),
                    Shown::io(&error)
                )
            })?;
            return Ok(None);
        }
        Err(error) => return Err(refuse(shown!("cannot be read: {}", Shown::io(&error)))),
        Ok(metadata) => metadata,
    };
    if metadata.file_type().is_symlink() {
        return Err(refuse(Shown::said("is a link, so setup does not use it")));
    }
    if !metadata.is_dir() {
        return Err(refuse(Shown::said("is not a directory")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            return Err(refuse(Shown::said("belongs to another user")));
        }
        if metadata.mode() & 0o077 != 0 {
            std::fs::set_permissions(state_root, std::fs::Permissions::from_mode(0o700)).map_err(
                |error| {
                    refuse(shown!(
                        "could not be made owner only: {}",
                        Shown::io(&error)
                    ))
                },
            )?;
            return Ok(Some(shown!(
                "the state directory {} could be used by others; setup made it owner only",
                Shown::root(state_root)
            )));
        }
    }
    Ok(None)
}

/// Writes `bytes` to a file in `directory` whose name is made for this call, exclusively and with
/// owner-only access, and syncs it. The name comes back.
fn write_temporary(directory: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;
    for _ in 0..16 {
        let name = format!(
            ".setup.json.{}.{}.partial",
            std::process::id(),
            TEMPORARIES.fetch_add(1, Ordering::Relaxed)
        );
        let path = directory.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                if let Err(error) = written {
                    // The file this call made just now.
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no free name for the temporary file"))
}

/// Syncs the directory, so that the rename is kept. A system that cannot sync a directory is
/// left as it is.
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{TEMPORARIES, write_temporary};

    #[test]
    fn a_link_at_the_next_temporary_name_is_not_followed() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let state = dir.path().join("state");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&state).expect("a state folder");
        std::fs::create_dir_all(&outside).expect("an outside folder");
        let victim = outside.join("victim");
        std::fs::write(&victim, "keep me").expect("a file outside");
        // Links at the names that the code tries next: this process's number and the counter.
        let next = TEMPORARIES.load(Ordering::Relaxed);
        for offset in 0..4 {
            let name = format!(
                ".setup.json.{}.{}.partial",
                std::process::id(),
                next + offset
            );
            std::os::unix::fs::symlink(&victim, state.join(name)).expect("a link");
        }
        let made = write_temporary(&state, b"new record");
        assert_eq!(
            std::fs::read(&victim).expect("the file outside"),
            b"keep me",
            "nothing is written through a link"
        );
        let made = made.expect("a temporary file under a free name");
        assert_eq!(
            std::fs::read(&made).expect("the temporary file"),
            b"new record"
        );
        assert!(
            std::fs::symlink_metadata(&made)
                .expect("metadata")
                .file_type()
                .is_file()
        );
    }
}
