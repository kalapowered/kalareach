//! The emulator's default profile: making the profile the default where the gates hold, and putting
//! the earlier default back.
//!
//! A default is a key that names a profile (see [`DefaultPlace`]): Terminal has two, the other
//! emulators one. Every write follows the rules of the profile's own: the key is read at the moment
//! of the write and what it held is recorded before the write is made; the write is read back; and a
//! removal restores first, working from the record alone. Where a key cannot be read, nothing is
//! written over it. The callers decide when the default is made: an install, and the change that
//! waited for the program.

use std::path::{Path, PathBuf};

use super::record::{
    DefaultPlace, DefaultWrite, EarlierDefault, FileWrote, HeldProfiles, Pending, RecordError,
    RecordedProfile, Wrote, sha256_hex,
};
use super::{
    ProfileError, ProfileHome, ProfileTerminal, Standing, apple, files, gsettings, iterm2, konsole,
    preferences, settings_spec, standing,
};
use crate::host::startup::{decoded, encoded};

/// What a window of a profile starts instead of the account's own shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// A command of its own.
    Command,
    /// A container.
    Container,
    /// A login shell.
    LoginShell,
}

/// Why no default is made. The profile stays what it is: available, and nobody's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoDefault {
    /// The host does not start at sign-in, so a window would find none.
    SignInStart,
    /// The person's shell has no startup entry.
    ShellEntry,
    /// The person's shell is not one that is qualified.
    ShellNotQualified,
    /// `KR_STATE_DIR` or `KR_RUNTIME_DIR` is set here, and a window does not have it.
    StateRoots,
    /// A trial session of the person's shell did not start.
    TrialFailed,
    /// No trial session of the person's shell was made.
    TrialNotRun,
    /// The earlier default profile starts something other than the account's shell.
    EarlierDefaultStarts(Start),
    /// The earlier default profile could not be read.
    EarlierDefaultUnread,
    /// The program is a Snap package, which does not read the profile.
    Snap,
    /// The key that names the default could not be read, so nothing is written over it.
    KeyUnreadable,
    /// The record names no profile for the program.
    NotRecorded,
    /// The profile is not as kr wrote it.
    NotAsWritten,
    /// The program's default is not one kr writes.
    NotWritten,
}

impl NoDefault {
    /// Every reason, for the readers of [`Self::id`].
    pub const ALL: [Self; 15] = [
        Self::SignInStart,
        Self::ShellEntry,
        Self::ShellNotQualified,
        Self::StateRoots,
        Self::TrialFailed,
        Self::TrialNotRun,
        Self::EarlierDefaultStarts(Start::Command),
        Self::EarlierDefaultStarts(Start::Container),
        Self::EarlierDefaultStarts(Start::LoginShell),
        Self::EarlierDefaultUnread,
        Self::Snap,
        Self::KeyUnreadable,
        Self::NotRecorded,
        Self::NotAsWritten,
        Self::NotWritten,
    ];

    /// The word a script is given for the reason.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::SignInStart => "sign_in_start",
            Self::ShellEntry => "shell_entry",
            Self::ShellNotQualified => "shell_not_qualified",
            Self::StateRoots => "state_roots",
            Self::TrialFailed => "trial_failed",
            Self::TrialNotRun => "trial_not_run",
            Self::EarlierDefaultStarts(Start::Command) => "earlier_default_command",
            Self::EarlierDefaultStarts(Start::Container) => "earlier_default_container",
            Self::EarlierDefaultStarts(Start::LoginShell) => "earlier_default_login_shell",
            Self::EarlierDefaultUnread => "earlier_default_unread",
            Self::Snap => "snap",
            Self::KeyUnreadable => "key_unreadable",
            Self::NotRecorded => "not_recorded",
            Self::NotAsWritten => "not_as_written",
            Self::NotWritten => "not_written",
        }
    }

    /// The reason a script's word names, or `None` for a word this build does not know.
    #[must_use]
    pub fn from_id(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.id() == word)
    }

    /// Whether the next exit of the program may find this reason gone with no act of the person's:
    /// a trial session that failed or was not made, a key or a profile that could not be read. A
    /// change that waited for the program keeps waiting on such a reason. Every other reason lasts
    /// until the person changes something (the host's start, the shell's entry, the profile, the
    /// program), so the change is over once it is said.
    #[must_use]
    pub const fn may_pass(self) -> bool {
        matches!(
            self,
            Self::TrialFailed
                | Self::TrialNotRun
                | Self::KeyUnreadable
                | Self::EarlierDefaultUnread
        )
    }

    /// What a person is told.
    #[must_use]
    pub const fn said(self) -> &'static str {
        match self {
            Self::SignInStart => {
                "the host does not start at sign-in, so a new window would find no host"
            }
            Self::ShellEntry => "your shell has no KalaReach startup entry; run kr shell install",
            Self::ShellNotQualified => "your shell is not one KalaReach qualifies",
            Self::StateRoots => {
                "KR_STATE_DIR or KR_RUNTIME_DIR is set here, and a new window does not have it"
            }
            Self::TrialFailed => "a trial session of your shell did not start",
            Self::TrialNotRun => "no trial session of your shell was made",
            Self::EarlierDefaultStarts(Start::Command) => {
                "the earlier default profile starts a command of its own"
            }
            Self::EarlierDefaultStarts(Start::Container) => {
                "the earlier default profile starts a container"
            }
            Self::EarlierDefaultStarts(Start::LoginShell) => {
                "the earlier default profile starts a login shell"
            }
            Self::EarlierDefaultUnread => "the earlier default profile could not be read",
            Self::Snap => "the program is a Snap package, which does not read the profile",
            Self::KeyUnreadable => {
                "the setting that names the default profile could not be read, so none was written"
            }
            Self::NotRecorded => "no profile is recorded for the program",
            Self::NotAsWritten => "the profile is not as kr wrote it",
            Self::NotWritten => "kr writes no default for this program",
        }
    }
}

/// Whether the person's shell has the startup entry a session needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEntry {
    /// The entry is in place.
    InPlace,
    /// The shell is one that is qualified and the entry is not in place or could not be read.
    NotInPlace,
    /// The shell is not one that is qualified.
    NoShell,
}

/// The trial session: one create of the person's shell, made before the default, that must
/// qualify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trial {
    /// The shell qualified.
    Qualified,
    /// The shell did not.
    Failed,
    /// None was made.
    NotRun,
    /// None is made now, because the program runs and the change waits for it: the change that
    /// makes the default makes one first. A default is never written on this word.
    Later,
}

/// The gates that need nothing of a program: what the caller reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outside {
    /// The host starts without a typed `kr`: the login item stands, or the boot start does. The
    /// choice of a `service` start alone is not this: it runs only when a command asks.
    pub starts_at_sign_in: bool,
    /// The person's shell and its startup entry.
    pub shell_entry: ShellEntry,
    /// Either root is set in the environment of this run.
    pub roots_from_environment: bool,
    /// The trial session.
    pub trial: Trial,
}

/// The first gate that fails, in the order a person can cure them.
///
/// # Errors
///
/// Returns the reason no default is made.
pub const fn outside_gate(outside: &Outside) -> Result<(), NoDefault> {
    if !outside.starts_at_sign_in {
        return Err(NoDefault::SignInStart);
    }
    match outside.shell_entry {
        ShellEntry::InPlace => {}
        ShellEntry::NotInPlace => return Err(NoDefault::ShellEntry),
        ShellEntry::NoShell => return Err(NoDefault::ShellNotQualified),
    }
    if outside.roots_from_environment {
        return Err(NoDefault::StateRoots);
    }
    match outside.trial {
        Trial::Qualified | Trial::Later => Ok(()),
        Trial::Failed => Err(NoDefault::TrialFailed),
        Trial::NotRun => Err(NoDefault::TrialNotRun),
    }
}

/// What making the default came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Defaulting {
    /// The profile is the program's default and the record holds what each key held.
    Made,
    /// The profile already was the default, and the record holds what it replaced.
    Already,
    /// The program runs: the change is recorded as pending and made when the program quits.
    Waits,
    /// No default is made, for this reason.
    Not(NoDefault),
}

/// What restoring one key came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyEnd {
    /// The key holds the earlier default again.
    Restored,
    /// The key was not set before, and is deleted.
    Cleared,
    /// The key no longer names the profile: the person moved it, and it is theirs.
    TheirsKept,
    /// The earlier default is gone. The key holds this valid default, or none where deleting it is
    /// the valid state.
    EarlierGone(Option<String>),
    /// The earlier default was not known, so nothing was put back.
    NotRestorable,
}

/// The reasons that stop a make: a gate, or a failure.
enum Refused {
    Gate(NoDefault),
    Failed(ProfileError),
}

impl From<NoDefault> for Refused {
    fn from(gate: NoDefault) -> Self {
        Self::Gate(gate)
    }
}

impl From<ProfileError> for Refused {
    fn from(error: ProfileError) -> Self {
        Self::Failed(error)
    }
}

impl From<RecordError> for Refused {
    fn from(error: RecordError) -> Self {
        Self::Failed(error.into())
    }
}

/// The name a program runs under, for the programs that rewrite their settings when they quit.
#[must_use]
pub const fn process_name(terminal: ProfileTerminal) -> Option<&'static str> {
    match terminal {
        ProfileTerminal::AppleTerminal => Some("Terminal"),
        ProfileTerminal::Iterm2 => Some("iTerm2"),
        ProfileTerminal::Konsole => Some("konsole"),
        _ => None,
    }
}

/// One key of the default, and the value that makes it name the profile.
struct Key {
    place: DefaultPlace,
    wrote: String,
}

/// The keys that name `terminal`'s default and the value each takes for this recorded profile.
fn keys_of(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    wrote: &Wrote,
) -> Result<Vec<Key>, ProfileError> {
    match (terminal, wrote) {
        (ProfileTerminal::AppleTerminal, Wrote::Preferences(wrote)) => Ok(apple::DEFAULT_KEYS
            .iter()
            .map(|key| Key {
                place: DefaultPlace {
                    holder: wrote.domain.clone(),
                    section: None,
                    key: (*key).to_owned(),
                },
                wrote: wrote.entry.clone(),
            })
            .collect()),
        (ProfileTerminal::Iterm2, Wrote::File(wrote)) => {
            let file = wrote.file()?;
            let guid = std::fs::read_to_string(&file)
                .map_err(|error| ProfileError::io(&file, error))
                .and_then(|text| {
                    iterm2::guid_in(&text).ok_or(ProfileError::NotInstalled(terminal))
                })?;
            Ok(vec![Key {
                place: DefaultPlace {
                    holder: home.iterm_preferences.clone(),
                    section: None,
                    key: "Default Bookmark Guid".to_owned(),
                },
                wrote: guid,
            }])
        }
        (ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis, Wrote::Settings(wrote)) => {
            let spec = settings_spec(terminal)?;
            Ok(vec![Key {
                place: DefaultPlace {
                    holder: spec.list_schema.to_owned(),
                    section: None,
                    key: spec.default_key.to_owned(),
                },
                wrote: wrote.list.member.clone(),
            }])
        }
        (ProfileTerminal::Konsole, Wrote::File(_)) => Ok(vec![Key {
            place: DefaultPlace {
                holder: encoded(&konsole::settings_path(home)),
                section: Some(konsole::DEFAULT_SECTION.to_owned()),
                key: konsole::DEFAULT_KEY.to_owned(),
            },
            wrote: konsole::OWN_FILE.to_owned(),
        }]),
        (ProfileTerminal::WindowsTerminal, _) => Err(ProfileError::NotOnThisPlatform(terminal)),
        _ => Err(ProfileError::RecordedOtherwise(terminal)),
    }
}

/// The key cannot be read.
fn unread(terminal: ProfileTerminal, place: &DefaultPlace) -> ProfileError {
    ProfileError::DefaultUnknown {
        terminal,
        place: PathBuf::from(&place.holder),
    }
}

/// What the key holds now: `None` where it is not set.
fn read_key(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    place: &DefaultPlace,
) -> Result<Option<String>, ProfileError> {
    match terminal {
        ProfileTerminal::AppleTerminal | ProfileTerminal::Iterm2 => {
            preferences::read_string(&place.holder, &place.key).map_err(|_| unread(terminal, place))
        }
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => {
            gsettings::read_default(&home.settings, settings_spec(terminal)?).map(Some)
        }
        ProfileTerminal::Konsole => {
            let path = decoded(&place.holder).ok_or_else(|| unread(terminal, place))?;
            match std::fs::read_to_string(&path) {
                Ok(text) => Ok(konsole::default_value(&text)),
                // A link to nothing is not an unset key: nothing can be written there, and what the
                // key held is not known.
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && !is_a_link_to_nothing(&path) =>
                {
                    Ok(None)
                }
                Err(_) => Err(unread(terminal, place)),
            }
        }
        ProfileTerminal::WindowsTerminal => Err(ProfileError::NotOnThisPlatform(terminal)),
    }
}

/// Whether `path` is a link to nothing: a name that stands, which a read does not reach and a new
/// file cannot be written at. It is not followed, as a link to a file is, because there is no file
/// behind it to write; so the key it would hold is one that cannot be read.
fn is_a_link_to_nothing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|data| data.file_type().is_symlink())
}

/// Edits `konsolerc` through `edit`, replacing the file only while it is as it was read.
fn edit_konsolerc(
    place: &DefaultPlace,
    edit: impl FnOnce(&str) -> String,
) -> Result<(), ProfileError> {
    let terminal = ProfileTerminal::Konsole;
    let path = decoded(&place.holder).ok_or_else(|| unread(terminal, place))?;
    match std::fs::read_to_string(&path) {
        // A file that stands is the person's own, and is replaced as a startup file is: through a
        // link, with its own mode, and in one step, so that no moment leaves the program with no
        // `konsolerc` and a change made since it was read is not written over.
        Ok(text) => crate::host::startup::replace(&path, &text, &edit(&text)).map_err(|error| {
            // A file saved since it was read is the one failure that a second try cures, and it is
            // said as that, not as an error of the system.
            if std::fs::read_to_string(&path).is_ok_and(|now| now != text) {
                ProfileError::Changing(terminal)
            } else {
                ProfileError::io(&path, error)
            }
        }),
        // A link to nothing is neither a file to write through nor a place for a new file.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && is_a_link_to_nothing(&path) =>
        {
            Err(unread(terminal, place))
        }
        // Not there: written new, with the directories it needs.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let directory = path
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| ProfileError::io(&path, std::io::ErrorKind::NotFound.into()))?;
            let made = files::missing_directories(&directory);
            match files::publish(&path, &directory, &edit(""), &made, None)
                .map_err(|error| ProfileError::io(&path, error))?
            {
                files::Published::Written => Ok(()),
                files::Published::Changed => Err(ProfileError::Changing(terminal)),
            }
        }
        Err(_) => Err(unread(terminal, place)),
    }
}

/// Makes the key hold `value`.
fn write_key(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    place: &DefaultPlace,
    value: &str,
) -> Result<(), ProfileError> {
    let failed = |_| ProfileError::ToolFailed {
        terminal,
        status: None,
    };
    match terminal {
        ProfileTerminal::AppleTerminal | ProfileTerminal::Iterm2 => {
            preferences::write_string(&place.holder, &place.key, value).map_err(failed)
        }
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => {
            gsettings::write_default(&home.settings, settings_spec(terminal)?, value)
        }
        ProfileTerminal::Konsole => {
            edit_konsolerc(place, |text| konsole::with_default_profile(text, value))
        }
        ProfileTerminal::WindowsTerminal => Err(ProfileError::NotOnThisPlatform(terminal)),
    }
}

/// Deletes the key.
fn delete_key(terminal: ProfileTerminal, place: &DefaultPlace) -> Result<(), ProfileError> {
    match terminal {
        ProfileTerminal::AppleTerminal | ProfileTerminal::Iterm2 => {
            preferences::delete_key(&place.holder, &place.key).map_err(|_| {
                ProfileError::ToolFailed {
                    terminal,
                    status: None,
                }
            })
        }
        ProfileTerminal::Konsole => edit_konsolerc(place, konsole::without_default),
        // The settings database always holds a default: it is never recorded as absent.
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => {
            Err(ProfileError::NoDefaultProfile(terminal))
        }
        ProfileTerminal::WindowsTerminal => Err(ProfileError::NotOnThisPlatform(terminal)),
    }
}

/// Writes `value` and reads it back.
fn write_and_check(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    place: &DefaultPlace,
    value: &str,
) -> Result<(), ProfileError> {
    write_key(terminal, home, place, value)?;
    if read_key(terminal, home, place)?.as_deref() == Some(value) {
        Ok(())
    } else {
        Err(ProfileError::NotPersisted(terminal))
    }
}

/// Puts a key back as it was: its earlier value, or deleted where it was not set.
fn put_back(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    place: &DefaultPlace,
    was: &EarlierDefault,
) -> Result<(), ProfileError> {
    match was {
        EarlierDefault::Value(value) => write_and_check(terminal, home, place, value),
        EarlierDefault::Absent => {
            delete_key(terminal, place)?;
            if read_key(terminal, home, place)?.is_none() {
                Ok(())
            } else {
                Err(ProfileError::NotPersisted(terminal))
            }
        }
        EarlierDefault::Unknown => Ok(()),
    }
}

/// Whether the program is a Snap package: its program is found under `/snap`, or is the `snap`
/// launcher itself.
fn is_snap(home: &ProfileHome, name: &str) -> bool {
    home.programs
        .iter()
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .is_some_and(|path| {
            path.starts_with("/snap")
                || std::fs::canonicalize(&path)
                    .ok()
                    .and_then(|real| real.file_name().map(std::ffi::OsStr::to_os_string))
                    .is_some_and(|real| real == "snap")
        })
}

/// What is known of the earlier default profile when the default is made.
#[derive(Default)]
struct Earlier {
    /// The name a person knows it by.
    name: Option<String>,
    /// The name the profile is to take as its parent, where the program has such a thing.
    parent: Option<String>,
}

/// Reads the earlier default profile and refuses where it starts something other than the account's
/// own shell. `now` is what each key holds.
fn earlier_of(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: &RecordedProfile,
    now: &[Option<String>],
) -> Result<Earlier, Refused> {
    let first = now.first().cloned().flatten();
    match (terminal, &profile.wrote) {
        (ProfileTerminal::AppleTerminal, Wrote::Preferences(wrote)) => {
            let (name, command) = apple::earlier_default(&wrote.domain)
                .map_err(|_| NoDefault::EarlierDefaultUnread)?;
            if command {
                return Err(NoDefault::EarlierDefaultStarts(Start::Command).into());
            }
            Ok(Earlier {
                name: Some(name),
                parent: None,
            })
        }
        (ProfileTerminal::Iterm2, _) => {
            let found = iterm2::earlier_default(home, first.as_deref())?
                .ok_or(NoDefault::EarlierDefaultUnread)?;
            if found.starts_command {
                return Err(NoDefault::EarlierDefaultStarts(Start::Command).into());
            }
            Ok(Earlier {
                parent: Some(found.name.clone()),
                name: Some(found.name),
            })
        }
        (ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis, _) => {
            let spec = settings_spec(terminal)?;
            let uuid = first.ok_or(NoDefault::EarlierDefaultUnread)?;
            if let Some(start) = gsettings::starts_in(&home.settings, spec, &uuid)
                .map_err(|_| NoDefault::EarlierDefaultUnread)?
            {
                return Err(NoDefault::EarlierDefaultStarts(start).into());
            }
            Ok(Earlier {
                name: gsettings::name_of_profile(&home.settings, spec, &uuid),
                parent: None,
            })
        }
        (ProfileTerminal::Konsole, _) => {
            let Some(file) = first else {
                return Ok(Earlier::default());
            };
            let text = std::fs::read_to_string(konsole::watched(home).join(&file));
            if text.as_deref().is_ok_and(konsole::starts_command) {
                return Err(NoDefault::EarlierDefaultStarts(Start::Command).into());
            }
            Ok(Earlier {
                name: file.strip_suffix(".profile").map(str::to_owned),
                parent: Some(file),
            })
        }
        _ => Err(NoDefault::NotWritten.into()),
    }
}

/// The program quits before a write is made: a write while it runs is lost when it ends.
fn waits_for_the_program(terminal: ProfileTerminal) -> bool {
    process_name(terminal).is_some_and(super::tool::is_running)
}

/// Makes the recorded profile the program's default, where every gate holds.
///
/// The caller reads the gates that need nothing of the program ([`Outside`]); the rest are read
/// here, with the keys, at this moment: a key the person changed since the install is a new
/// earlier default. A key that cannot be read is written over by nothing. The record holds what
/// each key held before the first write is made, and each write is read back.
///
/// # Errors
///
/// Returns the failure of the record or of a write; what a write left that could not be put back is
/// still recorded, so a removal can finish.
pub fn make_default(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    outside: &Outside,
) -> Result<Defaulting, ProfileError> {
    match make(held, terminal, home, outside) {
        Ok(made) => Ok(made),
        Err(Refused::Gate(gate)) => Ok(Defaulting::Not(gate)),
        Err(Refused::Failed(error)) => Err(error),
    }
}

/// Whether kr writes a default for `terminal`: every program but Windows Terminal, whose profile
/// keeps the hold on failure and is chosen by hand.
#[must_use]
pub const fn writes_a_default(terminal: ProfileTerminal) -> bool {
    !matches!(terminal, ProfileTerminal::WindowsTerminal)
}

/// `text` as one word of a POSIX shell, in single quotes where it holds more than plain characters.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// `value` as the word that `gsettings set` is given for a string key, written for a POSIX shell: the
/// GVariant text of the string, with its single quotes, inside double quotes so that the shell
/// passes those quotes on. It is the text the write of the default gives `gsettings`.
fn variant_word(value: &str) -> String {
    let mut word = String::from("\"");
    for character in gsettings::variant_string(value).chars() {
        if matches!(character, '\\' | '"' | '$' | '`') {
            word.push('\\');
        }
        word.push(character);
    }
    word.push('"');
    word
}

/// One line that puts one key of the default back as the record holds it, for a person who runs it
/// with no `kr`: the program's own command, or for Konsole the line to set in its settings file.
/// `None` where the record does not know what the key held, where there is nothing to put back, and
/// where kr writes no default.
fn undo_line(terminal: ProfileTerminal, write: &DefaultWrite) -> Option<String> {
    let place = &write.place;
    match (terminal, &write.was) {
        (_, EarlierDefault::Unknown) | (ProfileTerminal::WindowsTerminal, _) => None,
        (
            ProfileTerminal::AppleTerminal | ProfileTerminal::Iterm2,
            EarlierDefault::Value(value),
        ) => Some(format!(
            "defaults write {} {} -string {}",
            shell_word(&place.holder),
            shell_word(&place.key),
            shell_word(value)
        )),
        (ProfileTerminal::AppleTerminal | ProfileTerminal::Iterm2, EarlierDefault::Absent) => {
            Some(format!(
                "defaults delete {} {}",
                shell_word(&place.holder),
                shell_word(&place.key)
            ))
        }
        (
            ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis,
            EarlierDefault::Value(value),
        ) => Some(format!(
            "gsettings set {} {} {}",
            shell_word(&place.holder),
            shell_word(&place.key),
            variant_word(value)
        )),
        // The settings database always holds a default: it is never recorded as absent.
        (ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis, EarlierDefault::Absent) => None,
        (ProfileTerminal::Konsole, was) => {
            let file = decoded(&place.holder)?;
            let section = place.section.as_deref().unwrap_or("Desktop Entry");
            Some(match was {
                EarlierDefault::Value(value) => format!(
                    "in the [{section}] section of {} set the line {}={value}",
                    file.display(),
                    place.key
                ),
                _ => format!(
                    "in the [{section}] section of {} remove the line {}=...",
                    file.display(),
                    place.key
                ),
            })
        }
    }
}

/// The lines, one for each key of the default that the record holds, that put the earlier default
/// back without `kr`: the commands a person runs from an SSH login or a text console where the
/// profile is broken and `kr` is gone. Nothing for a profile that was never made the default.
#[must_use]
pub fn undo_commands(profile: &RecordedProfile) -> Vec<String> {
    profile
        .defaults
        .iter()
        .filter_map(|write| undo_line(profile.terminal, write))
        .collect()
}

/// The gates that are read before the program or its keys are: the program writes a default, the
/// gates that need nothing of it, the record, the profile as kr wrote it and the program not being a
/// Snap package. Returns the recorded profile where every one holds.
fn first_gates(
    recorded: Option<RecordedProfile>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    outside: &Outside,
) -> Result<RecordedProfile, Refused> {
    if !writes_a_default(terminal) {
        return Err(NoDefault::NotWritten.into());
    }
    outside_gate(outside)?;
    let profile = recorded.ok_or(NoDefault::NotRecorded)?;
    if !home.confines(&profile) {
        return Err(ProfileError::Outside(terminal).into());
    }
    if standing(&profile, home) != Standing::Matches {
        return Err(NoDefault::NotAsWritten.into());
    }
    let program = match terminal {
        ProfileTerminal::GnomeTerminal => Some("gnome-terminal"),
        ProfileTerminal::Ptyxis => Some("ptyxis"),
        ProfileTerminal::Konsole => Some("konsole"),
        _ => None,
    };
    if program.is_some_and(|name| is_snap(home, name)) {
        return Err(NoDefault::Snap.into());
    }
    Ok(profile)
}

/// Why no default would be made for `terminal` now, read from the gates a make reads, with nothing
/// written and no trial: the first that does not hold, or `None` where every one does or where a
/// failure of the reading stops it. A trial that was not made is not read here.
#[must_use]
pub fn why_no_default(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    recorded: Option<RecordedProfile>,
    outside: &Outside,
) -> Option<NoDefault> {
    let profile = match first_gates(recorded, terminal, home, outside) {
        Ok(profile) => profile,
        Err(Refused::Gate(gate)) => return Some(gate),
        Err(Refused::Failed(_)) => return None,
    };
    match read_keys(terminal, home, &profile) {
        Err(Refused::Gate(gate)) => Some(gate),
        Ok(_) | Err(Refused::Failed(_)) => None,
    }
}

fn make(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    outside: &Outside,
) -> Result<Defaulting, Refused> {
    let profile = first_gates(held.profile(terminal)?, terminal, home, outside)?;
    if waits_for_the_program(terminal) {
        held.put(RecordedProfile {
            pending: Some(Pending::Install),
            ..profile
        })?;
        return Ok(Defaulting::Waits);
    }
    // No default is written without a trial session that qualified, however the gates were read.
    if outside.trial != Trial::Qualified {
        return Err(NoDefault::TrialNotRun.into());
    }
    write_defaults(held, terminal, home, profile)
}

/// What the keys of the default hold now and the earlier default profile they name.
struct Reading {
    keys: Vec<Key>,
    now: Vec<Option<String>>,
    earlier: Earlier,
}

/// Reads the keys of the default and the earlier default profile, where a key does not name the
/// profile already: a key that cannot be read, and an earlier default that starts something other
/// than the account's shell, are gates.
fn read_keys(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: &RecordedProfile,
) -> Result<Reading, Refused> {
    let keys = keys_of(terminal, home, &profile.wrote)?;
    let mut now = Vec::new();
    for key in &keys {
        now.push(read_key(terminal, home, &key.place).map_err(|_| NoDefault::KeyUnreadable)?);
    }
    // A key that already names the profile is not read for an earlier default: its gate was met
    // when it was made.
    let every_key_names_it = keys
        .iter()
        .zip(&now)
        .all(|(key, value)| value.as_deref() == Some(key.wrote.as_str()));
    let earlier = if every_key_names_it {
        Earlier::default()
    } else {
        earlier_of(terminal, home, profile, &now)?
    };
    Ok(Reading { keys, now, earlier })
}

fn write_defaults(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: RecordedProfile,
) -> Result<Defaulting, Refused> {
    let Reading { keys, now, earlier } = read_keys(terminal, home, &profile)?;
    let first_time = profile.defaults.is_empty();
    let mut writes = Vec::new();
    let mut to_write = Vec::new();
    for (key, value) in keys.iter().zip(&now) {
        let kept = profile
            .defaults
            .iter()
            .find(|write| write.place == key.place);
        let (was, write) = match value {
            // The key names the profile: the earlier default is the one already recorded, and a
            // key that was never read stays unknown. Nothing is written.
            Some(value) if *value == key.wrote => (
                kept.map_or(EarlierDefault::Unknown, |write| write.was.clone()),
                false,
            ),
            Some(value) => (EarlierDefault::Value(value.clone()), true),
            None => (EarlierDefault::Absent, true),
        };
        let name = if write {
            earlier.name.clone()
        } else {
            kept.and_then(|write| write.name.clone())
        };
        writes.push(DefaultWrite {
            place: key.place.clone(),
            was,
            wrote: key.wrote.clone(),
            name,
        });
        to_write.push(write);
    }
    if !to_write.contains(&true) {
        if writes != profile.defaults {
            held.put(RecordedProfile {
                defaults: writes,
                pending: None,
                ..profile
            })?;
        }
        return Ok(Defaulting::Already);
    }
    // The look is given once, before the profile is a default: a person's fonts and colours come
    // with it, so that the change is not felt at once as another look.
    let before = if first_time {
        look(held, terminal, home, profile, &earlier, &now)?
    } else {
        profile
    };
    let updated = RecordedProfile {
        defaults: writes.clone(),
        pending: None,
        ..before.clone()
    };
    held.put(updated)?;
    let mut done: Vec<usize> = Vec::new();
    for (index, key) in keys
        .iter()
        .enumerate()
        .filter(|(index, _)| to_write[*index])
    {
        if let Err(error) = write_and_check(terminal, home, &key.place, &key.wrote) {
            // What this call wrote is put back; where it cannot be, the record keeps the entry.
            let mut back = true;
            for written in done.iter().chain([&index]).rev() {
                back &=
                    put_back(terminal, home, &keys[*written].place, &writes[*written].was).is_ok();
            }
            if back {
                held.put(before)?;
            }
            return Err(error.into());
        }
        done.push(index);
    }
    Ok(Defaulting::Made)
}

/// Gives the profile the earlier default's look, where the program has a way: the profile's keys
/// (GNOME Terminal, Ptyxis), a parent profile (Konsole, iTerm2). Terminal's profile is a copy of
/// the earlier default already. Returns the record's entry as it is after.
fn look(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: RecordedProfile,
    earlier: &Earlier,
    now: &[Option<String>],
) -> Result<RecordedProfile, Refused> {
    match (terminal, &profile.wrote) {
        (ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis, Wrote::Settings(wrote)) => {
            let spec = settings_spec(terminal)?;
            let Some(uuid) = now.first().cloned().flatten() else {
                return Ok(profile);
            };
            let copied: Vec<_> = gsettings::look_of(&home.settings, spec, &uuid)?
                .into_iter()
                .filter(|key| !wrote.keys.iter().any(|own| own.key == key.key))
                .collect();
            if copied.is_empty() {
                return Ok(profile);
            }
            let mut with = wrote.clone();
            with.keys.extend(copied.iter().cloned());
            let updated = RecordedProfile {
                wrote: Wrote::Settings(with.clone()),
                ..profile.clone()
            };
            held.put(updated.clone())?;
            if let Err(error) = gsettings::write_look(&home.settings, spec, &with, &copied) {
                held.put(profile)?;
                return Err(error.into());
            }
            Ok(updated)
        }
        (ProfileTerminal::Konsole | ProfileTerminal::Iterm2, Wrote::File(wrote)) => {
            let Some(parent) = earlier.parent.as_deref() else {
                return Ok(profile);
            };
            let file = wrote.file()?;
            let text =
                std::fs::read_to_string(&file).map_err(|error| ProfileError::io(&file, error))?;
            let Some(new_text) = (if terminal == ProfileTerminal::Konsole {
                konsole::with_parent(&text, parent)
            } else {
                iterm2::with_parent(&text, parent)
            }) else {
                return Ok(profile);
            };
            let staging = if terminal == ProfileTerminal::Konsole {
                konsole::staging(&file)
            } else {
                iterm2::staging(&file)
            }
            .ok_or_else(|| ProfileError::io(&file, std::io::ErrorKind::NotFound.into()))?;
            let updated = RecordedProfile {
                wrote: Wrote::File(FileWrote {
                    sha256: sha256_hex(new_text.as_bytes()),
                    ..wrote.clone()
                }),
                ..profile.clone()
            };
            held.put(updated.clone())?;
            match files::publish(&file, &staging, &new_text, &[], Some(&wrote.sha256)) {
                Ok(files::Published::Written) => Ok(updated),
                Ok(files::Published::Changed) => {
                    held.put(profile)?;
                    Err(ProfileError::Changed { place: file }.into())
                }
                Err(error) => {
                    held.put(profile)?;
                    Err(ProfileError::io(&file, error).into())
                }
            }
        }
        _ => Ok(profile),
    }
}

/// Whether the earlier default still exists, where the program would then keep a default that
/// names nothing.
fn earlier_exists(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    write: &DefaultWrite,
    earlier: &str,
) -> Result<bool, ProfileError> {
    match terminal {
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => {
            gsettings::is_listed(&home.settings, settings_spec(terminal)?, earlier)
        }
        ProfileTerminal::AppleTerminal => apple::has_profile(&write.place.holder, earlier),
        // iTerm2 and Konsole take a default that names nothing as no default.
        _ => Ok(true),
    }
}

/// Puts each key of the default back, working from the record alone, and says what became of each.
///
/// A key that no longer names the profile is the person's and is left. Where the earlier default
/// is gone, a program that keeps a list of profiles gets a valid default (the first other profile),
/// and the others get no key. Running it again finds the keys restored and leaves them: it is the
/// first step of a removal, and the removal repeats it.
///
/// # Errors
///
/// Returns the failure that stopped it: the keys not yet restored keep naming the profile, and the
/// record keeps the entry.
pub fn restore_defaults(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
) -> Result<Vec<KeyEnd>, ProfileError> {
    match held.profile(terminal)? {
        Some(profile) => restore(terminal, home, &profile),
        None => Ok(Vec::new()),
    }
}

/// The restore of one recorded profile.
pub(super) fn restore(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: &RecordedProfile,
) -> Result<Vec<KeyEnd>, ProfileError> {
    let mut ends = Vec::new();
    for write in &profile.defaults {
        let now = read_key(terminal, home, &write.place)?;
        if now.as_deref() != Some(write.wrote.as_str()) {
            ends.push(KeyEnd::TheirsKept);
            continue;
        }
        let end = match &write.was {
            EarlierDefault::Unknown => KeyEnd::NotRestorable,
            EarlierDefault::Absent => {
                put_back(terminal, home, &write.place, &EarlierDefault::Absent)?;
                KeyEnd::Cleared
            }
            EarlierDefault::Value(earlier) => {
                if earlier_exists(terminal, home, write, earlier)? {
                    put_back(terminal, home, &write.place, &write.was)?;
                    KeyEnd::Restored
                } else if matches!(
                    terminal,
                    ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis
                ) {
                    let spec = settings_spec(terminal)?;
                    let valid = gsettings::another_profile(&home.settings, spec, &write.wrote)?;
                    if let Some(valid) = &valid {
                        write_and_check(terminal, home, &write.place, valid)?;
                    }
                    KeyEnd::EarlierGone(valid)
                } else {
                    put_back(terminal, home, &write.place, &EarlierDefault::Absent)?;
                    KeyEnd::EarlierGone(None)
                }
            }
        };
        ends.push(end);
    }
    Ok(ends)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_gate_holds() -> Outside {
        Outside {
            starts_at_sign_in: true,
            shell_entry: ShellEntry::InPlace,
            roots_from_environment: false,
            trial: Trial::Qualified,
        }
    }

    fn default_write(
        holder: &str,
        section: Option<&str>,
        key: &str,
        was: EarlierDefault,
    ) -> DefaultWrite {
        DefaultWrite {
            place: DefaultPlace {
                holder: holder.to_owned(),
                section: section.map(str::to_owned),
                key: key.to_owned(),
            },
            was,
            wrote: "KalaReach".to_owned(),
            name: None,
        }
    }

    /// A `konsolerc` that was saved between the read and the write is not written over, and the
    /// failure says that the file changed, not that the system failed.
    #[test]
    fn a_konsolerc_saved_since_it_was_read_is_left_and_says_it_changed() {
        let directory = kr_ipc::testing::PrivateTempDir::create();
        let path = directory.path().join("konsolerc");
        std::fs::write(&path, "[Desktop Entry]\nDefaultProfile=Mine.profile\n").expect("konsolerc");
        let place = DefaultPlace {
            holder: encoded(&path),
            section: Some("Desktop Entry".to_owned()),
            key: "DefaultProfile".to_owned(),
        };
        let saved = "[Desktop Entry]\nDefaultProfile=Other.profile\n";
        let error = edit_konsolerc(&place, |text| {
            // The person saves the file after kr has read it and before kr writes.
            std::fs::write(&path, saved).expect("a save");
            konsole::with_default_profile(text, "KalaReach.profile")
        })
        .expect_err("a file that changed is not written over");
        assert!(
            matches!(error, ProfileError::Changing(ProfileTerminal::Konsole)),
            "{error:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).expect("konsolerc"), saved);
    }

    /// The line that puts a key back without `kr` is the program's own command for each program, a
    /// word with a space or a quote in it is quoted, and a key that is not known gives none.
    #[test]
    fn each_program_has_a_line_that_puts_its_earlier_default_back_without_kr() {
        let line = |terminal, write: &DefaultWrite| undo_line(terminal, write);
        assert_eq!(
            line(
                ProfileTerminal::AppleTerminal,
                &default_write(
                    "com.apple.Terminal",
                    None,
                    "Default Window Settings",
                    EarlierDefault::Value("Pro".to_owned())
                )
            )
            .as_deref(),
            Some("defaults write com.apple.Terminal 'Default Window Settings' -string Pro")
        );
        assert_eq!(
            line(
                ProfileTerminal::Iterm2,
                &default_write(
                    "com.googlecode.iterm2",
                    None,
                    "Default Bookmark Guid",
                    EarlierDefault::Absent
                )
            )
            .as_deref(),
            Some("defaults delete com.googlecode.iterm2 'Default Bookmark Guid'")
        );
        assert_eq!(
            line(
                ProfileTerminal::GnomeTerminal,
                &default_write(
                    "org.gnome.Terminal.ProfilesList",
                    None,
                    "default",
                    EarlierDefault::Value("b1dcc9dd-5262".to_owned())
                )
            )
            .as_deref(),
            Some("gsettings set org.gnome.Terminal.ProfilesList default \"'b1dcc9dd-5262'\"")
        );
        let konsole = line(
            ProfileTerminal::Konsole,
            &default_write(
                &encoded(Path::new("/home/a/.config/konsolerc")),
                Some("Desktop Entry"),
                "DefaultProfile",
                EarlierDefault::Value("Mine.profile".to_owned()),
            ),
        )
        .expect("a line");
        assert!(
            konsole.contains("[Desktop Entry] section of /home/a/.config/konsolerc")
                && konsole.ends_with("set the line DefaultProfile=Mine.profile"),
            "{konsole}"
        );
        assert_eq!(
            line(
                ProfileTerminal::AppleTerminal,
                &default_write(
                    "com.apple.Terminal",
                    None,
                    "Default Window Settings",
                    EarlierDefault::Unknown
                )
            ),
            None,
            "a key the record did not read is not put back"
        );
        assert_eq!(
            shell_word("it's"),
            "'it'\\''s'",
            "a quote inside a word is closed, escaped and opened again"
        );
    }

    /// KR-REQ-01.21: the line a person runs to put a GNOME Terminal or Ptyxis default back, run by a
    /// POSIX shell, gives `gsettings` the words the write of the default gives it: the schema, the key
    /// and the value as the GVariant text of a string, with its quotes. The value is a uuid, and
    /// also text with every character that a shell or GVariant reads specially. `gsettings` is a
    /// stand-in that records its words, one call a line, each word ended by a tab. Its folder is the
    /// shell's whole search path, so that a stand-in that cannot be run fails the case and no
    /// `gsettings` of the machine is found.
    #[cfg(unix)]
    #[test]
    fn the_line_that_puts_a_settings_default_back_gives_gsettings_the_words_the_write_does() {
        use std::process::Command;

        let directory = kr_ipc::testing::PrivateTempDir::create();
        let calls = directory.path().join("calls");
        let stand_in = super::super::tool::standing_in::program(
            directory.path(),
            "gsettings",
            "#!/bin/sh\nprintf '%s\\t' \"$@\" >> \"${0%/*}/calls\"\nprintf '\\n' >> \"${0%/*}/calls\"\n",
        );
        for terminal in [ProfileTerminal::GnomeTerminal, ProfileTerminal::Ptyxis] {
            let spec = settings_spec(terminal).expect("a program that keeps profiles in settings");
            for value in [
                "0123456789abcdef0123456789abcdef",
                "b1dcc9dd-5262-4d8d-a863-c897e6d979b9",
                "it's a \"mixed\" $HOME `word` with \\ and a tab\t",
            ] {
                let _ = std::fs::remove_file(&calls);
                gsettings::write_default(
                    &gsettings::Gsettings {
                        program: stand_in.clone(),
                        environment: Vec::new(),
                    },
                    spec,
                    value,
                )
                .expect("the write is made");
                let written = std::fs::read_to_string(&calls).expect("the write was recorded");

                let line = undo_line(
                    terminal,
                    &default_write(
                        spec.list_schema,
                        None,
                        spec.default_key,
                        EarlierDefault::Value(value.to_owned()),
                    ),
                )
                .expect("a line");
                let _ = std::fs::remove_file(&calls);
                let status = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(&line)
                    .env("PATH", directory.path())
                    .status()
                    .expect("a shell");
                assert!(status.success(), "{line}: {status:?}");
                let put_back = std::fs::read_to_string(&calls).expect("the line was recorded");
                assert_eq!(put_back, written, "{terminal:?}: {line}");
                assert!(
                    put_back.ends_with(&format!("{}\t\n", gsettings::variant_string(value))),
                    "the value is GVariant text: {put_back:?}"
                );
            }
        }
    }

    /// Each gate has its own word, and the first that fails in the order a person cures them is
    /// the one said.
    #[test]
    fn each_gate_that_fails_says_its_own_word_in_the_order_a_person_cures_them() {
        assert_eq!(outside_gate(&every_gate_holds()), Ok(()));
        let cases = [
            (
                Outside {
                    starts_at_sign_in: false,
                    ..every_gate_holds()
                },
                NoDefault::SignInStart,
            ),
            (
                Outside {
                    shell_entry: ShellEntry::NotInPlace,
                    ..every_gate_holds()
                },
                NoDefault::ShellEntry,
            ),
            (
                Outside {
                    shell_entry: ShellEntry::NoShell,
                    ..every_gate_holds()
                },
                NoDefault::ShellNotQualified,
            ),
            (
                Outside {
                    roots_from_environment: true,
                    ..every_gate_holds()
                },
                NoDefault::StateRoots,
            ),
            (
                Outside {
                    trial: Trial::Failed,
                    ..every_gate_holds()
                },
                NoDefault::TrialFailed,
            ),
            (
                Outside {
                    trial: Trial::NotRun,
                    ..every_gate_holds()
                },
                NoDefault::TrialNotRun,
            ),
        ];
        let mut said = std::collections::BTreeSet::new();
        for (outside, gate) in cases {
            assert_eq!(outside_gate(&outside), Err(gate));
            assert!(said.insert(gate.said()), "one word each: {}", gate.said());
        }
        // Everything failing says the first.
        let nothing = Outside {
            starts_at_sign_in: false,
            shell_entry: ShellEntry::NoShell,
            roots_from_environment: true,
            trial: Trial::NotRun,
        };
        assert_eq!(outside_gate(&nothing), Err(NoDefault::SignInStart));
        // A trial that qualified, and every other gate holding, lets the default be made.
        assert_eq!(outside_gate(&every_gate_holds()), Ok(()));
        // A trial left for the change that makes the default passes the gate; `make_default` is
        // what refuses to write on it.
        let later = Outside {
            trial: Trial::Later,
            ..every_gate_holds()
        };
        assert_eq!(outside_gate(&later), Ok(()));
    }

    /// The three things an earlier default can start each have a word of their own.
    #[test]
    fn what_the_earlier_default_starts_is_named() {
        let words: Vec<&str> = [Start::Command, Start::Container, Start::LoginShell]
            .into_iter()
            .map(|start| NoDefault::EarlierDefaultStarts(start).said())
            .collect();
        assert!(words[0].contains("command"));
        assert!(words[1].contains("container"));
        assert!(words[2].contains("login shell"));
    }

    /// Only the programs that rewrite their settings when they quit have a process to wait for.
    #[test]
    fn only_programs_that_rewrite_their_settings_wait_for_a_quit() {
        assert_eq!(
            process_name(ProfileTerminal::AppleTerminal),
            Some("Terminal")
        );
        assert_eq!(process_name(ProfileTerminal::Iterm2), Some("iTerm2"));
        assert_eq!(process_name(ProfileTerminal::Konsole), Some("konsole"));
        for terminal in [
            ProfileTerminal::GnomeTerminal,
            ProfileTerminal::Ptyxis,
            ProfileTerminal::WindowsTerminal,
        ] {
            assert_eq!(process_name(terminal), None, "{terminal:?}");
        }
    }

    /// A program found under `/snap`, or through the `snap` launcher, is a Snap program.
    #[test]
    fn a_program_found_under_snap_is_a_snap_program() {
        let home = ProfileHome::under(Path::new("/opt/person"), vec![PathBuf::from("/snap/bin")]);
        // `/snap/bin/<name>` is not a file on a machine with no Snap: no program is found.
        assert!(!is_snap(&home, "no-such-program-here"));
    }
}
