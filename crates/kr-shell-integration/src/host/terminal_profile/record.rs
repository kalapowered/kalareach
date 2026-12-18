//! The record of the terminal profiles `kr host terminal-profile install` wrote.
//!
//! Removal works from this record and from nothing else: not from where a profile would go now,
//! and not from a search of the person's files. The record is written before the profile, so a
//! crash between the two leaves an entry whose destination is missing or different, which removal
//! reads as gone or changed, and never a profile that no record names.
//!
//! It is one owner-only file in the installation's state directory, replaced whole by every change
//! (and taken away by the change that leaves no profile in it), and changed only while it is held
//! for a whole install or removal ([`ProfileRecord::hold`]). A record of format 1 is read as it is
//! and written as format 2 the next time it changes.

use std::path::{Path, PathBuf};

use kr_ipc::install::{Permit, WriteRefused, Written};
use serde::{Deserialize, Serialize};

use super::ProfileTerminal;
use crate::host::startup::{FileLock, decoded, encoded};

/// The name of the record in the installation's state directory.
pub const PROFILE_RECORD_NAME: &str = "terminal-profiles.json";

/// The longest record this build reads: far more than a record of every emulator there is.
const PROFILE_RECORD_LIMIT: u64 = 1024 * 1024;

/// The format of the record this build writes, recorded in it as `version`. A record that states
/// none, or a later one, is not a record this build writes, and is refused and left as it is.
///
/// Format 2 gives each entry the defaults it wrote and the change that waits for its program.
pub const PROFILE_RECORD_VERSION: u32 = 2;

/// The oldest format of the record this build reads. Raise it, and delete [`former`] with the
/// step in [`ProfileRecord::read`] that brings a record of format 1 forward, once no supported
/// upgrade starts from a host that holds one: a host holds format 1 until it runs `install`,
/// `remove`, `apply` or a setup step of a release that writes format 2, so a host that runs none of
/// those keeps it through that release.
pub const OLDEST_PROFILE_RECORD_VERSION: u32 = 1;

/// The record, as a release's manifest lists it and at the version this build writes it.
pub const PROFILE_WRITTEN: Written =
    Written::new("terminal-profiles", PROFILE_RECORD_VERSION as u64);

/// Why the record could not be used.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// The record, or the directory it is kept in, could not be read or written as this user's
    /// own.
    #[error("{0}")]
    Store(#[from] kr_ipc::IpcError),
    /// The file there is not a record this build writes.
    #[error("the file is not a record of terminal profiles")]
    NotARecord,
    /// The file there is a record of a later format than this build writes.
    #[error(
        "the record is of format {found}, and this build writes format {PROFILE_RECORD_VERSION}"
    )]
    Later {
        /// The format the record states.
        found: u32,
    },
    /// The release this host is on does not read the record at the version this build writes it,
    /// or an update is switching releases.
    #[error("{0}")]
    Barred(#[source] WriteRefused),
}

/// What the record holds.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    /// The format of the record.
    version: u32,
    /// Each profile an install wrote, one for each emulator.
    profiles: Vec<RecordedProfile>,
}

/// One profile an install wrote, and what it wrote for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedProfile {
    /// The emulator the profile is for.
    pub terminal: ProfileTerminal,
    /// The argument vector the profile runs.
    pub command: Vec<String>,
    /// What was written.
    pub wrote: Wrote,
    /// The keys an install wrote to make the profile the emulator's default, each with the value
    /// it held before. Terminal has two; the other emulators have one; an entry that made no
    /// default has none.
    pub defaults: Vec<DefaultWrite>,
    /// The change that waits for the emulator to quit, or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
}

impl RecordedProfile {
    /// Whether an install made the profile the emulator's default and recorded what it replaced.
    ///
    /// An entry with no recorded default is one that made none, or an entry of format 1, where the
    /// person may have made the profile the default by hand: a removal puts no default back for it
    /// and leaves the emulator's default as it is.
    #[must_use]
    pub fn made_the_default(&self) -> bool {
        !self.defaults.is_empty()
    }
}

/// A change to an emulator's settings that waits for the emulator to quit, because the emulator
/// rewrites its settings when it ends.
///
/// The state of the profile is what the emulator's own files hold, never this: it only says that
/// an act waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pending {
    /// The install is to be made.
    Install,
    /// The removal is to be made.
    Remove,
}

/// What a key held before an install replaced it with the profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EarlierDefault {
    /// The key held this identifier or name.
    Value(String),
    /// The key was not set: a removal deletes it.
    Absent,
    /// The key could not be read, or the profile was already the default when this build first saw
    /// it. A removal puts nothing back, and an install writes nothing over a key it did not read.
    Unknown,
}

/// Where the key that names an emulator's default profile is, in the words that find it again, so
/// that a removal never works out the place from the emulator's present settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultPlace {
    /// The preferences domain, the schema of the settings list, or the path of the file (as its own
    /// bytes in hexadecimal) that holds the key.
    pub holder: String,
    /// The section of the file the key is in. It is none for a preferences domain and a settings
    /// schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// The key.
    pub key: String,
}

/// One key an install wrote to make a profile the emulator's default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultWrite {
    /// Where the key is.
    pub place: DefaultPlace,
    /// What the key held before the install.
    pub was: EarlierDefault,
    /// What the install put there: the identifier or name of the profile.
    pub wrote: String,
    /// The name of the earlier default profile as a person knows it, where it can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What an install wrote: a file, settings keys or a preferences entry.
///
/// An install records what it *intends* to write, before it writes it, so the contents are known
/// ahead: a file with the digest of the text it will hold, the keys with the values they will
/// take, an entry in the canonical text its preference is read back as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Wrote {
    /// A file, in the emulator's own watched place.
    File(FileWrote),
    /// A set of keys of a settings schema, and a member of the list that names the profile.
    Settings(SettingsWrote),
    /// An entry of a preferences dictionary.
    Preferences(PreferencesWrote),
}

impl Wrote {
    /// This write, recorded as it must be while it is made over `before`: a profile an install again
    /// leaves in an unknown state, because the take-back failed, holds what `before` wrote or what
    /// this does. A file is replaced or put back whole, so it has no such state.
    ///
    /// What `before` already kept as the earlier values stays: a second install that fails after a
    /// first one that could not take itself back must not lose the values the profile still holds.
    /// Only a write that holds, or a removal, ends that state. Of the writes this holds for settings
    /// keys alone: a preferences entry is written whole, so it holds either one value or the other,
    /// and the install records the one it holds now, read (`apple::current_entry`), not guessed.
    #[must_use]
    pub fn over(self, before: &Self) -> Self {
        match (self, before) {
            (Self::Settings(mut now), Self::Settings(was)) => {
                let mut alternatives = was.earlier.clone().unwrap_or_default();
                for key in &was.keys {
                    if !alternatives.contains(key) {
                        alternatives.push(key.clone());
                    }
                }
                now.earlier = Some(alternatives);
                Self::Settings(now)
            }
            (now, _) => now,
        }
    }
}

/// A file an install wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileWrote {
    /// The file's path as its own bytes in hexadecimal.
    pub path: String,
    /// The SHA-256 of the text the file holds, in hexadecimal.
    pub sha256: String,
    /// The directories this install made on the way to the file, outermost first, each as its own
    /// bytes in hexadecimal. Removal takes one out only when it is empty.
    pub made: Vec<String>,
}

/// Settings keys an install wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsWrote {
    /// The schema the profile's keys belong to.
    pub schema: String,
    /// The path the profile's keys live at.
    pub path: String,
    /// Each key written and the value it was given, in the settings tool's own text form.
    pub keys: Vec<RecordedKey>,
    /// The shared list that names the profile.
    pub list: RecordedList,
    /// The keys the profile held before an install again that could not take itself back: until a
    /// write that holds replaces this record, a key may have either value. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier: Option<Vec<RecordedKey>>,
}

/// One key written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedKey {
    /// The key.
    pub key: String,
    /// The value it was given.
    pub value: String,
}

/// The shared list a profile is a member of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedList {
    /// The schema of the list.
    pub schema: String,
    /// The key of the list.
    pub key: String,
    /// The member this install added.
    pub member: String,
}

/// A preferences entry an install wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferencesWrote {
    /// The preferences domain, or the path of a preferences file.
    pub domain: String,
    /// The key of the dictionary the entry is in.
    pub key: String,
    /// The entry's name in that dictionary.
    pub entry: String,
    /// The entry as `plutil` writes it (a property list with its keys in order), which is what the
    /// preferences are read back as.
    pub canonical: String,
    /// The entry as it was before an install again that could not take itself back: until a write
    /// that holds replaces this record, the entry may be either. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier: Option<String>,
}

impl FileWrote {
    /// The file's path.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::NotARecord`] for text that is not a path the record writes.
    pub fn file(&self) -> Result<PathBuf, RecordError> {
        decoded(&self.path).ok_or(RecordError::NotARecord)
    }

    /// The directories the install made, outermost first.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::NotARecord`] for text that is not a path the record writes.
    pub fn made_directories(&self) -> Result<Vec<PathBuf>, RecordError> {
        self.made
            .iter()
            .map(|directory| decoded(directory).ok_or(RecordError::NotARecord))
            .collect()
    }

    /// What an install of `path` intends to write: the file, the digest of its text and the
    /// directories it will make.
    #[must_use]
    pub fn intending(path: &Path, text: &str, made: &[PathBuf]) -> Self {
        Self {
            path: encoded(path),
            sha256: sha256_hex(text.as_bytes()),
            made: made.iter().map(|directory| encoded(directory)).collect(),
        }
    }
}

/// The SHA-256 of `bytes`, in lower-case hexadecimal.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};

    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The record kept in an installation's state directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRecord {
    /// The owner-only directory the record is kept in.
    directory: PathBuf,
    /// The record itself.
    path: PathBuf,
}

impl ProfileRecord {
    /// The record kept in an installation's state directory.
    #[must_use]
    pub fn in_state_directory(state: &Path) -> Self {
        Self {
            directory: state.to_path_buf(),
            path: state.join(PROFILE_RECORD_NAME),
        }
    }

    /// Where the record is kept.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The profiles the record names, in the order they were recorded, as the record is now:
    /// what a dry run and `status` report from, since they write nothing and hold nothing.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::Store`] when the record cannot be read as this user's own,
    /// [`RecordError::NotARecord`] when what is there is not a record, and [`RecordError::Later`]
    /// when it is of a later format.
    pub fn profiles(&self) -> Result<Vec<RecordedProfile>, RecordError> {
        Ok(self.read()?.profiles)
    }

    /// Holds the record for one whole install or removal, waiting while another holds it.
    ///
    /// An install records its profile and writes it, and a removal reads the record, removes the
    /// profile and forgets the entry, all while the record is held; a second `kr` waits for the
    /// first to let go. A removal can therefore never read the record between an install's
    /// recording a profile and its writing it, find nothing there and forget the entry, which
    /// would leave a profile the record does not name.
    ///
    /// `permit` is the release's leave to write the record at the version this build writes it
    /// ([`PROFILE_WRITTEN`]), and the hold lasts no longer than it. A record that exists is read
    /// first, so an unreadable one or one of a later format stops the install or removal before it
    /// does anything.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::Store`] when the directory cannot be made this user's own or another
    /// `kr` held the record for the whole of the wait, [`RecordError::Barred`] when the permit is
    /// for another record, and what [`Self::profiles`] returns for a record that exists and cannot
    /// be used.
    pub fn hold<'a>(&'a self, permit: &'a Permit<'a>) -> Result<HeldProfiles<'a>, RecordError> {
        permit
            .require(&PROFILE_WRITTEN)
            .map_err(RecordError::Barred)?;
        kr_ipc::paths::create_private_tree(&self.directory, &self.directory)?;
        let lock = FileLock::take(&self.path)
            .map_err(|error| kr_ipc::IpcError::io("lock", &self.path, error))?;
        let held = HeldProfiles {
            record: self,
            _permit: permit,
            _lock: lock,
        };
        if std::fs::symlink_metadata(&self.path).is_ok() {
            self.read()?;
        }
        Ok(held)
    }

    /// Reads the record; there being none is a record that names nothing.
    fn read(&self) -> Result<Recorded, RecordError> {
        match kr_ipc::paths::read_owner_only_file(&self.path, PROFILE_RECORD_LIMIT)? {
            None => Ok(Recorded {
                version: PROFILE_RECORD_VERSION,
                profiles: Vec::new(),
            }),
            Some(bytes) => {
                let Stated { version } = serde_json::from_slice::<Stated>(&bytes)
                    .map_err(|_| RecordError::NotARecord)?;
                if version > PROFILE_RECORD_VERSION {
                    return Err(RecordError::Later { found: version });
                }
                match version {
                    PROFILE_RECORD_VERSION => serde_json::from_slice::<Recorded>(&bytes)
                        .map_err(|_| RecordError::NotARecord),
                    OLDEST_PROFILE_RECORD_VERSION => {
                        serde_json::from_slice::<former::Format1>(&bytes)
                            .map(Recorded::from)
                            .map_err(|_| RecordError::NotARecord)
                    }
                    _ => Err(RecordError::NotARecord),
                }
            }
        }
    }

    /// Takes the record's file away: a record that names nothing is no file. A file that is not
    /// there is as it should be.
    fn delete(&self) -> Result<(), RecordError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(kr_ipc::IpcError::io("remove", &self.path, error).into()),
        }
    }
}

/// The one member every format of the record states, read before any other.
#[derive(Deserialize)]
struct Stated {
    /// The format of the record.
    version: u32,
}

/// Format 1 of the record, which has no `defaults` and no `pending` on an entry. It is read once and
/// written as format 2 at the next change; [`OLDEST_PROFILE_RECORD_VERSION`] says when it goes.
mod former {
    use serde::Deserialize;

    use super::{ProfileTerminal, Recorded as Current, RecordedProfile as CurrentProfile, Wrote};

    /// A record of format 1.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct Format1 {
        /// The format of the record, which is 1.
        #[serde(rename = "version")]
        _version: u32,
        /// Each profile an install wrote, one for each emulator.
        profiles: Vec<Format1Profile>,
    }

    /// One profile of a record of format 1.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Format1Profile {
        terminal: ProfileTerminal,
        command: Vec<String>,
        wrote: Wrote,
    }

    impl From<Format1> for Current {
        fn from(former: Format1) -> Self {
            Self {
                version: super::PROFILE_RECORD_VERSION,
                profiles: former
                    .profiles
                    .into_iter()
                    .map(|profile| CurrentProfile {
                        terminal: profile.terminal,
                        command: profile.command,
                        wrote: profile.wrote,
                        defaults: Vec::new(),
                        pending: None,
                    })
                    .collect(),
            }
        }
    }
}

/// The record, held for one whole install or removal ([`ProfileRecord::hold`]); it is let go when
/// this is dropped.
#[derive(Debug)]
pub struct HeldProfiles<'a> {
    /// The record held.
    record: &'a ProfileRecord,
    /// The leave to write it, which the hold cannot outlast.
    _permit: &'a Permit<'a>,
    /// The lock that holds it, beside the record in the same directory. Dropping it lets go.
    _lock: FileLock,
}

impl HeldProfiles<'_> {
    /// The profiles the record names, in the order they were recorded.
    ///
    /// # Errors
    ///
    /// Returns what [`ProfileRecord::profiles`] returns.
    pub fn profiles(&self) -> Result<Vec<RecordedProfile>, RecordError> {
        self.record.profiles()
    }

    /// The profile the record names for `terminal`, if it names one.
    ///
    /// # Errors
    ///
    /// Returns what [`ProfileRecord::profiles`] returns.
    pub fn profile(
        &self,
        terminal: ProfileTerminal,
    ) -> Result<Option<RecordedProfile>, RecordError> {
        Ok(self
            .record
            .profiles()?
            .into_iter()
            .find(|profile| profile.terminal == terminal))
    }

    /// Records `profile`, in place of what the record named for its emulator.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::profiles`] returns, and [`RecordError::Store`] when the record cannot
    /// be written.
    pub fn put(&self, profile: RecordedProfile) -> Result<(), RecordError> {
        self.change(|profiles| {
            match profiles
                .iter_mut()
                .find(|recorded| recorded.terminal == profile.terminal)
            {
                Some(recorded) => *recorded = profile,
                None => profiles.push(profile),
            }
        })
    }

    /// Takes `terminal` out of what the record names.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::put`] returns.
    pub fn forget(&self, terminal: ProfileTerminal) -> Result<(), RecordError> {
        self.change(|profiles| profiles.retain(|profile| profile.terminal != terminal))
    }

    /// Reads the record, changes it and writes it back whole, as format 2. A record that names no
    /// profile after the change is no file, so that a release which does not read the record has
    /// nothing to refuse for once the last profile is removed.
    fn change(&self, edit: impl FnOnce(&mut Vec<RecordedProfile>)) -> Result<(), RecordError> {
        let mut recorded = self.record.read()?;
        edit(&mut recorded.profiles);
        if recorded.profiles.is_empty() {
            return self.record.delete();
        }
        recorded.version = PROFILE_RECORD_VERSION;
        let bytes = serde_json::to_vec(&recorded).map_err(|_| RecordError::NotARecord)?;
        kr_ipc::paths::write_owner_only_file(&self.record.path, &bytes)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Holds `record` as a program outside a store does, which holds nothing else.
    fn hold_the_record(record: &ProfileRecord) -> Result<HeldProfiles<'_>, RecordError> {
        static WRITERS: std::sync::OnceLock<kr_ipc::install::Writers> = std::sync::OnceLock::new();
        static PERMIT: std::sync::OnceLock<Permit<'static>> = std::sync::OnceLock::new();
        let writers = WRITERS.get_or_init(|| {
            kr_ipc::install::hold_writers(
                &kr_ipc::install::Writing::in_roots(std::env::temp_dir(), std::env::temp_dir()),
                &mut || {},
            )
            .expect("a test outside a store holds nothing")
        });
        let permit = PERMIT.get_or_init(|| writers.permit(&PROFILE_WRITTEN).expect("permitted"));
        record.hold(permit)
    }

    fn a_file_profile() -> RecordedProfile {
        RecordedProfile {
            terminal: ProfileTerminal::Konsole,
            command: [
                "/opt/kr/current/bin/kr",
                "new",
                "--attach",
                "--hold-on-failure",
            ]
            .map(str::to_owned)
            .to_vec(),
            wrote: Wrote::File(FileWrote::intending(
                Path::new("/home/someone/.local/share/konsole/KalaReach.profile"),
                "[General]\n",
                &[PathBuf::from("/home/someone/.local/share/konsole")],
            )),
            defaults: Vec::new(),
            pending: None,
        }
    }

    fn a_settings_profile() -> RecordedProfile {
        RecordedProfile {
            terminal: ProfileTerminal::GnomeTerminal,
            command: vec!["/opt/kr/current/bin/kr".to_owned(), "new".to_owned()],
            wrote: Wrote::Settings(SettingsWrote {
                schema: "org.gnome.Terminal.Legacy.Profile".to_owned(),
                path: "/org/gnome/terminal/legacy/profiles:/:11111111-2222-4333-8444-555555555555/"
                    .to_owned(),
                keys: vec![RecordedKey {
                    key: "visible-name".to_owned(),
                    value: "'KalaReach'".to_owned(),
                }],
                list: RecordedList {
                    schema: "org.gnome.Terminal.ProfilesList".to_owned(),
                    key: "list".to_owned(),
                    member: "11111111-2222-4333-8444-555555555555".to_owned(),
                },
                earlier: None,
            }),
            defaults: Vec::new(),
            pending: None,
        }
    }

    /// A profile that made the default of its emulator, with one key of each state.
    fn a_profile_that_is_the_default() -> RecordedProfile {
        let place = |key: &str| DefaultPlace {
            holder: "com.apple.Terminal".to_owned(),
            section: None,
            key: key.to_owned(),
        };
        RecordedProfile {
            defaults: vec![
                DefaultWrite {
                    place: place("Default Window Settings"),
                    was: EarlierDefault::Value("Pro".to_owned()),
                    wrote: "KalaReach".to_owned(),
                    name: Some("Pro".to_owned()),
                },
                DefaultWrite {
                    place: place("Startup Window Settings"),
                    was: EarlierDefault::Absent,
                    wrote: "KalaReach".to_owned(),
                    name: None,
                },
                DefaultWrite {
                    place: DefaultPlace {
                        holder: "2f686f6d65".to_owned(),
                        section: Some("Desktop Entry".to_owned()),
                        key: "DefaultProfile".to_owned(),
                    },
                    was: EarlierDefault::Unknown,
                    wrote: "KalaReach.profile".to_owned(),
                    name: None,
                },
            ],
            pending: Some(Pending::Remove),
            ..a_file_profile()
        }
    }

    /// The record is the shape the plan and the stored-formats lock describe: each profile names
    /// its emulator, its command and what was written, and a profile written again takes the
    /// place of the one before.
    #[test]
    fn the_record_round_trips_each_kind_of_write_and_keeps_one_profile_for_each_emulator() {
        let root = tempfile::tempdir().expect("a directory");
        let record = ProfileRecord::in_state_directory(&root.path().join("state"));
        assert!(
            record.profiles().expect("reads").is_empty(),
            "no record names nothing"
        );

        let held = hold_the_record(&record).expect("holds");
        held.put(a_file_profile()).expect("records");
        held.put(a_settings_profile()).expect("records");
        let mut again = a_file_profile();
        again.command.push("--extra".to_owned());
        held.put(again.clone()).expect("records");
        assert_eq!(
            record.profiles().expect("reads"),
            vec![again, a_settings_profile()],
            "an emulator has one profile, in the order first recorded"
        );
        drop(held);

        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(record.path()).expect("the record"))
                .expect("JSON");
        assert_eq!(written["version"], PROFILE_RECORD_VERSION);
        assert_eq!(written["profiles"][0]["terminal"], "konsole");
        assert!(written["profiles"][0]["wrote"]["file"]["sha256"].is_string());
        assert_eq!(written["profiles"][1]["terminal"], "gnome-terminal");
        assert_eq!(
            written["profiles"][1]["wrote"]["settings"]["list"]["member"],
            "11111111-2222-4333-8444-555555555555"
        );

        let held = hold_the_record(&record).expect("holds again");
        held.forget(ProfileTerminal::Konsole).expect("forgets");
        assert_eq!(held.profiles().expect("reads"), vec![a_settings_profile()]);
        assert_eq!(
            held.profile(ProfileTerminal::Konsole).expect("reads"),
            None,
            "a forgotten emulator has none"
        );
    }

    /// A record that cannot be used stops everything and is left as it was: a later format, a file
    /// that is not a record, and one that states no format are each refused, and none is written
    /// over.
    #[test]
    fn a_record_that_cannot_be_used_is_refused_and_left_as_it_was() {
        let root = tempfile::tempdir().expect("a directory");
        let record = ProfileRecord::in_state_directory(&root.path().join("state"));
        drop(hold_the_record(&record).expect("holds"));

        for (text, later) in [
            (
                format!(
                    "{{\"version\":{},\"profiles\":[]}}",
                    PROFILE_RECORD_VERSION + 1
                ),
                true,
            ),
            ("not json".to_owned(), false),
            ("{\"profiles\":[]}".to_owned(), false),
            ("{\"version\":0,\"profiles\":[]}".to_owned(), false),
            (
                "{\"version\":1,\"profiles\":[],\"extra\":true}".to_owned(),
                false,
            ),
            (
                "{\"version\":2,\"profiles\":[],\"extra\":true}".to_owned(),
                false,
            ),
            // An entry of format 2 states its defaults, and an entry of format 1 has none to state.
            (
                "{\"version\":2,\"profiles\":[{\"terminal\":\"konsole\",\"command\":[],\
                 \"wrote\":{\"file\":{\"path\":\"\",\"sha256\":\"\",\"made\":[]}}}]}"
                    .to_owned(),
                false,
            ),
            (
                "{\"version\":1,\"profiles\":[{\"terminal\":\"konsole\",\"command\":[],\
                 \"wrote\":{\"file\":{\"path\":\"\",\"sha256\":\"\",\"made\":[]}},\
                 \"defaults\":[]}]}"
                    .to_owned(),
                false,
            ),
        ] {
            kr_ipc::paths::write_owner_only_file(record.path(), text.as_bytes())
                .expect("rewritten");
            let refused = hold_the_record(&record).expect_err("an unusable record stops the hold");
            assert_eq!(
                matches!(refused, RecordError::Later { .. }),
                later,
                "{text}: {refused}"
            );
            assert!(record.profiles().is_err(), "{text}");
            assert_eq!(
                std::fs::read_to_string(record.path()).expect("the file"),
                text
            );
        }
    }

    /// An entry keeps what it wrote to make its emulator's default, each key in one of three states
    /// and with the place that holds it, and the change that waits for the emulator; an entry that
    /// made no default says nothing of either, and a removal reads it as one that put none back.
    #[test]
    fn an_entry_keeps_each_default_it_wrote_in_one_of_three_states_and_the_change_that_waits() {
        let root = tempfile::tempdir().expect("a directory");
        let record = ProfileRecord::in_state_directory(&root.path().join("state"));
        let held = hold_the_record(&record).expect("holds");
        held.put(a_profile_that_is_the_default()).expect("records");
        held.put(a_settings_profile()).expect("records");
        drop(held);

        let read = record.profiles().expect("reads");
        assert_eq!(read[0], a_profile_that_is_the_default());
        assert!(read[0].made_the_default());
        assert!(
            !read[1].made_the_default(),
            "an entry with no recorded default made none"
        );

        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(record.path()).expect("the record"))
                .expect("JSON");
        let defaults = &written["profiles"][0]["defaults"];
        assert_eq!(defaults[0]["was"]["value"], "Pro");
        assert_eq!(defaults[0]["place"]["holder"], "com.apple.Terminal");
        assert_eq!(defaults[0]["name"], "Pro");
        assert_eq!(defaults[1]["was"], "absent");
        assert!(defaults[1].get("name").is_none(), "no name is no member");
        assert_eq!(defaults[2]["was"], "unknown");
        assert_eq!(defaults[2]["place"]["section"], "Desktop Entry");
        assert_eq!(written["profiles"][0]["pending"], "remove");
        assert!(
            written["profiles"][1].get("pending").is_none(),
            "no waiting change is no member"
        );
        assert_eq!(written["profiles"][1]["defaults"], serde_json::json!([]));
    }

    /// A record of format 1 is read as it is, its entries with no recorded default, and the next
    /// change writes the whole of it as format 2.
    #[test]
    fn a_record_of_format_one_is_read_once_and_written_as_format_two() {
        let root = tempfile::tempdir().expect("a directory");
        let state = root.path().join("state");
        let record = ProfileRecord::in_state_directory(&state);
        drop(hold_the_record(&record).expect("holds"));
        let former = serde_json::json!({
            "version": 1,
            "profiles": [{
                "terminal": "konsole",
                "command": ["/opt/kr/current/bin/kr", "new", "--attach", "--hold-on-failure"],
                "wrote": serde_json::to_value(a_file_profile().wrote).expect("a write"),
            }],
        });
        kr_ipc::paths::write_owner_only_file(record.path(), former.to_string().as_bytes())
            .expect("a record of format 1");

        assert_eq!(
            record.profiles().expect("format 1 reads"),
            vec![a_file_profile()],
            "an entry of format 1 has no default and no waiting change"
        );
        assert_eq!(
            std::fs::read_to_string(record.path()).expect("the file"),
            former.to_string(),
            "reading writes nothing"
        );

        let held = hold_the_record(&record).expect("holds");
        held.put(a_settings_profile()).expect("records");
        drop(held);
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(record.path()).expect("the record"))
                .expect("JSON");
        assert_eq!(written["version"], PROFILE_RECORD_VERSION);
        assert_eq!(written["profiles"][0]["terminal"], "konsole");
        assert_eq!(written["profiles"][0]["defaults"], serde_json::json!([]));
        assert_eq!(written["profiles"][1]["terminal"], "gnome-terminal");
    }

    /// A record that names no profile is no file, so a release that does not read the record has
    /// nothing to refuse for after the last removal; the lock beside it stays.
    #[test]
    fn the_record_is_taken_away_when_its_last_profile_is_forgotten() {
        let root = tempfile::tempdir().expect("a directory");
        let state = root.path().join("state");
        let record = ProfileRecord::in_state_directory(&state);
        let held = hold_the_record(&record).expect("holds");
        held.put(a_file_profile()).expect("records");
        held.put(a_settings_profile()).expect("records");
        held.forget(ProfileTerminal::Konsole).expect("forgets");
        assert!(record.path().is_file(), "one profile is still named");
        held.forget(ProfileTerminal::GnomeTerminal)
            .expect("forgets");
        assert!(
            !record.path().exists(),
            "a record that names nothing is no file"
        );
        assert!(
            state
                .join(format!(".{PROFILE_RECORD_NAME}.kalareach-lock"))
                .is_file(),
            "the lock stays"
        );
        held.forget(ProfileTerminal::Konsole)
            .expect("forgetting what is not there is not an error");
        assert!(record.profiles().expect("reads").is_empty());
    }

    fn key(name: &str, value: &str) -> RecordedKey {
        RecordedKey {
            key: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn settings(command: &str, earlier: Option<Vec<RecordedKey>>) -> SettingsWrote {
        SettingsWrote {
            schema: "schema".to_owned(),
            path: "/path/".to_owned(),
            keys: vec![key("custom-command", command)],
            list: RecordedList {
                schema: "list".to_owned(),
                key: "list".to_owned(),
                member: "member".to_owned(),
            },
            earlier,
        }
    }

    /// KR-REQ-01.21: an install made over a settings profile whose earlier install could not take
    /// itself back keeps the values the profile held before that install, whichever way the record
    /// is written again, until a write holds or a removal has restored them.
    #[test]
    fn a_record_made_over_an_unknown_state_keeps_the_first_values() {
        let first = Wrote::Settings(settings("'a'", None));
        let second = Wrote::Settings(settings("'b'", None)).over(&first);
        let third = Wrote::Settings(settings("'b'", None)).over(&second);
        let Wrote::Settings(third) = third else {
            panic!("settings stay settings");
        };
        let earlier = third.earlier.expect("the earlier values are kept");
        assert!(
            earlier.contains(&key("custom-command", "'a'")),
            "the first install's values are still there: {earlier:?}"
        );
    }
}
