//! The optional terminal profile: one profile named `KalaReach` in one terminal emulator's own
//! profile mechanism, whose command is `kr new --attach --or-shell` (Windows Terminal's keeps
//! `--hold-on-failure`), so that each window or tab opened through it is a session of its own, and
//! a window where none can be made is the person's own shell.
//!
//! The profile is made the emulator's default only where [`defaults`] finds every gate holds, and
//! nothing here writes a shell startup file. What an install wrote is kept in a record of its own
//! ([`record`]) that is written before the profile, and removal works from that record alone: it
//! puts the earlier default back first, and where the program runs and rewrites its settings when
//! it quits, the removal waits for it.

pub mod defaults;
pub mod record;
pub mod words;

mod apple;
mod files;
mod gsettings;
mod iterm2;
mod konsole;
mod preferences;
mod tool;
mod windows_terminal;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use record::{FileWrote, HeldProfiles, Pending, RecordError, RecordedProfile, Wrote};

/// The name every profile is given.
pub const PROFILE_NAME: &str = "KalaReach";

pub use gsettings::Gsettings;

/// A terminal emulator a profile can be written into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProfileTerminal {
    /// iTerm2 (macOS): a Dynamic Profiles file.
    #[serde(rename = "iterm2")]
    Iterm2,
    /// Terminal.app (macOS): an entry of its `Window Settings` preference.
    #[serde(rename = "apple-terminal")]
    AppleTerminal,
    /// GNOME Terminal (Linux): gsettings.
    #[serde(rename = "gnome-terminal")]
    GnomeTerminal,
    /// Ptyxis (Linux): gsettings.
    #[serde(rename = "ptyxis")]
    Ptyxis,
    /// Konsole (Linux): a profile file.
    #[serde(rename = "konsole")]
    Konsole,
    /// Windows Terminal (Windows): a fragment file.
    #[serde(rename = "windows-terminal")]
    WindowsTerminal,
}

impl ProfileTerminal {
    /// Every emulator, in the order they are listed.
    pub const ALL: [Self; 6] = [
        Self::Iterm2,
        Self::AppleTerminal,
        Self::GnomeTerminal,
        Self::Ptyxis,
        Self::Konsole,
        Self::WindowsTerminal,
    ];

    /// The identifier a person names it by: the one `kr host terminal` prints where it prints one.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Iterm2 => "iterm2",
            Self::AppleTerminal => "apple-terminal",
            Self::GnomeTerminal => "gnome-terminal",
            Self::Ptyxis => "ptyxis",
            Self::Konsole => "konsole",
            Self::WindowsTerminal => "windows-terminal",
        }
    }

    /// The emulator a person's identifier names, or `None` for any other text.
    #[must_use]
    pub fn from_id(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|terminal| terminal.id() == text)
    }
}

impl ProfileTerminal {
    /// The emulators a profile can be written into on this platform, in the order they are listed.
    #[must_use]
    pub const fn on_this_platform() -> &'static [Self] {
        #[cfg(target_os = "linux")]
        {
            &[Self::GnomeTerminal, Self::Ptyxis, Self::Konsole]
        }
        #[cfg(target_os = "macos")]
        {
            &[Self::Iterm2, Self::AppleTerminal]
        }
        #[cfg(windows)]
        {
            &[Self::WindowsTerminal]
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            &[]
        }
    }

    /// The name a person knows the emulator by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Iterm2 => "iTerm2",
            Self::AppleTerminal => "Terminal",
            Self::GnomeTerminal => "GNOME Terminal",
            Self::Ptyxis => "Ptyxis",
            Self::Konsole => "Konsole",
            Self::WindowsTerminal => "Windows Terminal",
        }
    }
}

/// The places a profile is written and read from, for one person: their home and the places the
/// emulators keep their files under it. A test names a directory of its own for each.
#[derive(Clone, Debug)]
pub struct ProfileHome {
    /// The person's home directory.
    pub home: PathBuf,
    /// The data home (`XDG_DATA_HOME`, else `~/.local/share`).
    pub data_home: PathBuf,
    /// The configuration home (`XDG_CONFIG_HOME`, else `~/.config`).
    pub config_home: PathBuf,
    /// Where macOS applications keep their files (`~/Library/Application Support`).
    pub application_support: PathBuf,
    /// The local application data folder (`%LOCALAPPDATA%`), where there is one.
    pub local_app_data: Option<PathBuf>,
    /// The directories programs are found in.
    pub programs: Vec<PathBuf>,
    /// The folders macOS applications are found in.
    pub applications: Vec<PathBuf>,
    /// iTerm2's preferences: the domain, or the path of a file standing in for it.
    pub iterm_preferences: String,
    /// Terminal's preferences: the domain, or the path of a file standing in for it.
    pub terminal_preferences: String,
    /// How the settings database is reached for the applications that keep profiles in it.
    pub settings: gsettings::Gsettings,
    /// The directory this run is confined to: the home, where a testing build was told to use
    /// preference files of its own. A record that names a profile file or a preferences path
    /// outside it was made by a run that was not confined and is left alone, and an install that
    /// would write a profile file outside it is refused. `None` in every other run, which a shipped
    /// build always is.
    pub confined_to: Option<PathBuf>,
}

/// The variable that names a directory of preferences files, by the name of the domain each stands
/// in for, in place of the system's own domains. `defaults` reads the user's real domains whatever
/// `HOME` says, so a run that must not reach them (a test's) names a directory of its own here.
///
/// Only a build with the `testing` feature reads it. No shipped build enables that feature, so a
/// release build of `kr` never reads the variable, whatever its environment holds.
///
/// The directory must be an absolute path inside the home the run uses, and that home must not be
/// the account's own: a run that keeps the account's home would work on the user's real profile
/// files beside the scratch preferences. The run is then confined to that home: the preferences
/// Terminal and iTerm2 keep and the profile files of the applications are its own, a record that
/// names a profile outside the home is refused, and so is an install that would write one outside
/// it. The settings of GNOME Terminal and Ptyxis are the session's own settings database's, which
/// the variable does not move. An empty value, a relative path, a path outside the home or an own
/// home is refused, never read as unset, since a run that sets the variable means to stay away from
/// the user's own preferences.
#[cfg(feature = "testing")]
pub const PREFERENCES_DIRECTORY_VARIABLE: &str = "KR_TERMINAL_PREFERENCES_DIR";

/// Why the places of this user cannot be worked out.
#[derive(Debug, PartialEq, Eq)]
pub enum HomeError {
    /// There is no absolute home directory.
    NoHome,
    /// [`PREFERENCES_DIRECTORY_VARIABLE`] is set to something that is not an absolute directory
    /// inside the home.
    #[cfg(feature = "testing")]
    PreferencesDirectory,
    /// [`PREFERENCES_DIRECTORY_VARIABLE`] is set and the home this run uses is the account's own,
    /// so the files kr would work on beside the scratch preferences are the user's real ones.
    #[cfg(feature = "testing")]
    OwnHome,
}

impl HomeError {
    /// What a person is told.
    #[must_use]
    pub const fn said(&self) -> &'static str {
        match self {
            Self::NoHome => {
                "there is no home directory to find a terminal application's profiles in"
            }
            #[cfg(feature = "testing")]
            Self::PreferencesDirectory => {
                "KR_TERMINAL_PREFERENCES_DIR must be an absolute directory inside the home this \
                 run uses; it is empty, relative or outside it, and nothing was read or written"
            }
            #[cfg(feature = "testing")]
            Self::OwnHome => {
                "KR_TERMINAL_PREFERENCES_DIR is for a run whose home is not the account's own; \
                 nothing was read or written"
            }
        }
    }
}

impl std::fmt::Display for HomeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.said())
    }
}

impl std::error::Error for HomeError {}

/// Whether `home` is the account's own home directory. Where the system's record of the account
/// cannot be read, a Unix home is taken to be the account's own, since a run that means to stay
/// away from it should not go on on a guess; other platforms keep no such record and have no
/// preferences to redirect.
#[cfg(feature = "testing")]
fn is_the_accounts_own(home: &Path) -> bool {
    #[cfg(unix)]
    {
        let Some(own) = kr_ipc::paths::passwd_entry().and_then(|entry| entry.home) else {
            return true;
        };
        let same = |left: &Path, right: &Path| {
            left == right
                || matches!(
                    (std::fs::canonicalize(left), std::fs::canonicalize(right)),
                    (Ok(left), Ok(right)) if left == right
                )
        };
        same(home, Path::new(&own))
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        false
    }
}

/// The preferences domain called `name`, in `directory` where one is named.
fn preferences_domain(directory: Option<&Path>, name: &str) -> String {
    directory.map_or_else(
        || name.to_owned(),
        |directory| directory.join(name).display().to_string(),
    )
}

/// The directory of preferences files [`PREFERENCES_DIRECTORY_VARIABLE`] names, where it is set.
///
/// # Errors
///
/// Returns [`HomeError::PreferencesDirectory`] when the value is not an absolute directory inside
/// `home`, and [`HomeError::OwnHome`] when `home` is the account's own.
#[cfg(feature = "testing")]
fn preferences_directory(home: &Path) -> Result<Option<PathBuf>, HomeError> {
    let Some(directory) = std::env::var_os(PREFERENCES_DIRECTORY_VARIABLE) else {
        return Ok(None);
    };
    let directory = PathBuf::from(directory);
    if !(directory.is_absolute()
        && directory.starts_with(home)
        && !directory
            .components()
            .any(|part| part == std::path::Component::ParentDir))
    {
        return Err(HomeError::PreferencesDirectory);
    }
    if is_the_accounts_own(home) {
        return Err(HomeError::OwnHome);
    }
    Ok(Some(directory))
}

impl ProfileHome {
    /// This user's places, from the environment.
    ///
    /// A build with the `testing` feature also reads `KR_TERMINAL_PREFERENCES_DIR`; any other
    /// build does not look for it.
    ///
    /// # Errors
    ///
    /// Returns [`HomeError::NoHome`] when there is no absolute home. A build with the `testing`
    /// feature also returns an error when the variable is set and is not an absolute directory
    /// inside a home that is not the account's own.
    pub fn of_this_user() -> Result<Self, HomeError> {
        let absolute = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = absolute("HOME")
            .or_else(|| absolute("USERPROFILE"))
            .ok_or(HomeError::NoHome)?;
        #[cfg(feature = "testing")]
        let preferences = preferences_directory(&home)?;
        #[cfg(not(feature = "testing"))]
        let preferences: Option<PathBuf> = None;
        Ok(Self {
            confined_to: preferences.as_ref().map(|_| home.clone()),
            data_home: absolute("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")),
            config_home: absolute("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
            application_support: home.join("Library").join("Application Support"),
            local_app_data: absolute("LOCALAPPDATA"),
            programs: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
            applications: vec![
                PathBuf::from("/Applications"),
                PathBuf::from("/System/Applications/Utilities"),
                home.join("Applications"),
            ],
            iterm_preferences: preferences_domain(preferences.as_deref(), "com.googlecode.iterm2"),
            terminal_preferences: preferences_domain(preferences.as_deref(), "com.apple.Terminal"),
            settings: gsettings::Gsettings::of_this_session(),
            home,
        })
    }

    /// The places under a home directory of its own, with programs found in `programs`. Its
    /// applications are the ones in the home's `Applications` folder, and the preferences it names
    /// are files in the home, so nothing here reaches the person's own.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn under(home: &Path, programs: Vec<PathBuf>) -> Self {
        Self {
            confined_to: None,
            home: home.to_path_buf(),
            data_home: home.join(".local/share"),
            config_home: home.join(".config"),
            application_support: home.join("Library").join("Application Support"),
            local_app_data: Some(home.join("AppData").join("Local")),
            programs,
            applications: vec![home.join("Applications")],
            // Files of the home's own, named by their path. Not under `Library/Preferences`: a path
            // there is not read by `defaults` as a file of its own.
            iterm_preferences: home
                .join("domains")
                .join("com.googlecode.iterm2")
                .display()
                .to_string(),
            terminal_preferences: home
                .join("domains")
                .join("com.apple.Terminal")
                .display()
                .to_string(),
            // A keyfile of the home's own, so nothing here reaches the person's settings.
            settings: gsettings::Gsettings {
                program: PathBuf::from("gsettings"),
                environment: vec![
                    ("GSETTINGS_BACKEND".to_owned(), "keyfile".to_owned()),
                    (
                        "XDG_CONFIG_HOME".to_owned(),
                        home.join(".config").display().to_string(),
                    ),
                    ("HOME".to_owned(), home.display().to_string()),
                ],
            },
        }
    }

    /// Whether this run may write the profile file at `path`: always, unless it is confined to a
    /// directory, and then only inside it.
    #[must_use]
    pub fn may_write(&self, path: &Path) -> bool {
        self.confined_to
            .as_deref()
            .is_none_or(|root| path.starts_with(root))
    }

    /// Whether this run may work on what `profile` names: always, unless it is confined to a
    /// directory, and then only for a profile file or a preferences path inside it. A record made
    /// by a run that was not confined names the user's own files and domains, and a confined run
    /// reads and writes none of them.
    #[must_use]
    pub fn confines(&self, profile: &RecordedProfile) -> bool {
        let Some(root) = self.confined_to.as_deref() else {
            return true;
        };
        match &profile.wrote {
            Wrote::File(wrote) => wrote.file().is_ok_and(|file| file.starts_with(root)),
            Wrote::Preferences(wrote) => Path::new(&wrote.domain).starts_with(root),
            // The settings database is reached through the session's own `gsettings`.
            Wrote::Settings(_) => true,
        }
    }

    /// Whether a program of this name is in one of the directories programs are found in.
    #[must_use]
    pub fn has_program(&self, name: &str) -> bool {
        self.programs
            .iter()
            .any(|directory| directory.join(name).is_file())
    }

    /// Whether an application of this name is in one of the folders applications are found in.
    #[must_use]
    pub fn has_application(&self, name: &str) -> bool {
        self.applications
            .iter()
            .any(|directory| directory.join(name).is_dir())
    }
}

/// Why a profile was not written or taken out.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    /// The emulator is not installed.
    #[error("{} is not installed here", .0.name())]
    NotInstalled(ProfileTerminal),
    /// This platform has no profile to write for the emulator.
    #[error("{} has no profile this platform writes", .0.name())]
    NotOnThisPlatform(ProfileTerminal),
    /// A file is at the profile's place that this kr did not write.
    #[error("{} is there and kr did not write it; it was left alone", .place.display())]
    Foreign {
        /// What is there.
        place: PathBuf,
    },
    /// The profile the record names was changed after kr wrote it.
    #[error("{} was changed after kr wrote it, so it is no longer kr's to replace", .place.display())]
    Changed {
        /// What was changed.
        place: PathBuf,
    },
    /// Konsole expands a `$` and a leading `~` in a profile's command, and the command has one.
    #[error("Konsole expands a $ and a leading ~ in a profile's command, so it cannot run {}", .word.display())]
    KonsoleExpands {
        /// The word.
        word: PathBuf,
    },
    /// The record names a profile for the emulator that is not where this install writes it.
    #[error("the record names {}'s profile at {}, not where this install writes it", .terminal.name(), .recorded.display())]
    RecordedElsewhere {
        /// The emulator.
        terminal: ProfileTerminal,
        /// Where the record says it is.
        recorded: PathBuf,
    },
    /// This run is confined to a home, as a testing build that was told to use preference files of
    /// its own is, and the record names a profile outside it: one a run that was not confined made,
    /// which this run leaves alone.
    #[error("the record names {}'s profile outside the home this run is confined to, so it was left alone", .0.name())]
    Outside(ProfileTerminal),
    /// The record names a profile for the emulator that is not of the kind this install writes.
    #[error("the record names {}'s profile as another kind of write than this platform makes", .0.name())]
    RecordedOtherwise(ProfileTerminal),
    /// There is no profile to copy: the preferences hold no dictionary of profiles, or none that
    /// kr can copy.
    #[error("{} has no profile in its preferences to copy", .0.name())]
    NoProfiles(ProfileTerminal),
    /// The settings program is not there.
    #[error("{} keeps its profiles in the settings database, and gsettings is not there", .0.name())]
    ToolMissing(ProfileTerminal),
    /// The settings program failed.
    #[error("gsettings failed for {}", .terminal.name())]
    ToolFailed {
        /// The emulator.
        terminal: ProfileTerminal,
        /// The exit status, where there was one.
        status: Option<i32>,
    },
    /// The schema the profile is written to is not installed.
    #[error("{}'s settings schema is not installed", .0.name())]
    SchemaAbsent(ProfileTerminal),
    /// The list of profiles names no default, or its default is not in it.
    #[error("{} has no default profile in its list of profiles", .0.name())]
    NoDefaultProfile(ProfileTerminal),
    /// A profile named like this one is in the list and kr did not write it.
    #[error("{} has a profile named KalaReach that kr did not write", .0.name())]
    ForeignProfile(ProfileTerminal),
    /// A write did not outlast the process that made it.
    #[error("{}'s settings did not keep a write; there is no settings service in this session", .0.name())]
    NotPersisted(ProfileTerminal),
    /// The profile changed between kr reading it and writing it, so kr stopped. Where the profile
    /// is not as kr found it, what kr could not put back stays recorded.
    #[error("{}'s profile changed while kr was writing it", .0.name())]
    Changing(ProfileTerminal),
    /// The list of profiles changed under every attempt to write it.
    #[error("{}'s list of profiles kept changing while it was written", .0.name())]
    ListBusy(ProfileTerminal),
    /// The settings that say which profile the emulator opens by default cannot be read, so it is
    /// not known whether this profile is it.
    #[error("{} does not read, so which profile {} opens by default is not known", .place.display(), .terminal.name())]
    DefaultUnknown {
        /// The emulator.
        terminal: ProfileTerminal,
        /// The settings file.
        place: PathBuf,
    },
    /// A file could not be read or written.
    #[error("{}: {source}", .place.display())]
    Io {
        /// The file.
        place: PathBuf,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// The record could not be used.
    #[error(transparent)]
    Record(#[from] RecordError),
}

impl ProfileError {
    fn io(place: &Path, source: std::io::Error) -> Self {
        Self::Io {
            place: place.to_path_buf(),
            source,
        }
    }
}

/// Whether `terminal` is installed.
#[must_use]
pub fn is_present(terminal: ProfileTerminal, home: &ProfileHome) -> bool {
    match terminal {
        ProfileTerminal::Konsole => konsole::present(home),
        ProfileTerminal::Iterm2 => iterm2::present(home),
        ProfileTerminal::WindowsTerminal => windows_terminal::present(home),
        ProfileTerminal::GnomeTerminal => home.has_program("gnome-terminal"),
        ProfileTerminal::Ptyxis => home.has_program("ptyxis"),
        ProfileTerminal::AppleTerminal => apple::present(home),
    }
}

/// Whether a write to `terminal`'s settings must wait: the program rewrites its settings when it
/// quits, and it is running. The default and its removal wait for it; so does Terminal's whole
/// install. A program that keeps its settings in a service never waits.
#[must_use]
pub fn must_wait(terminal: ProfileTerminal) -> bool {
    defaults::process_name(terminal).is_some_and(tool::is_running)
}

/// What an install of one profile would write, worked out before anything is written.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The emulator.
    pub terminal: ProfileTerminal,
    /// The argument vector the profile runs.
    pub command: Vec<String>,
    /// What the record is told the install intends to write.
    pub wrote: Wrote,
    /// How it is written.
    how: How,
}

/// What a plan writes, as a person is told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place<'a> {
    /// A file.
    File(&'a Path),
    /// Keys of a settings schema, at a path.
    Settings {
        /// The schema.
        schema: &'a str,
        /// The path of the profile's keys.
        path: &'a str,
    },
    /// An entry of a dictionary in an application's preferences.
    Preferences {
        /// The preferences' domain.
        domain: &'a str,
        /// The key of the dictionary.
        key: &'a str,
        /// The entry's name in it.
        entry: &'a str,
    },
}

impl Plan {
    /// What the install writes.
    #[must_use]
    pub fn place(&self) -> Place<'_> {
        match &self.how {
            How::File { destination, .. } => Place::File(destination),
            How::Settings(plan) => Place::Settings {
                schema: &plan.wrote.schema,
                path: &plan.wrote.path,
            },
            How::Preferences(plan) => Place::Preferences {
                domain: &plan.domain,
                key: &plan.wrote.key,
                entry: &plan.wrote.entry,
            },
        }
    }
}

/// How a plan is carried out.
#[derive(Clone, Debug)]
enum How {
    /// A file, published whole.
    File {
        destination: PathBuf,
        staging: PathBuf,
        text: String,
        made: Vec<PathBuf>,
        /// The digest the file at the destination must still have for it to be replaced; `None`
        /// where nothing is there to replace.
        replace: Option<String>,
    },
    /// Keys of a settings schema, and a place in a shared list.
    Settings(Box<gsettings::SettingsPlan>),
    /// An entry of a preferences dictionary.
    Preferences(Box<apple::PreferencesPlan>),
}

/// Works out what installing `terminal`'s profile with `command` would write, and refuses what it
/// must not write over. `recorded` is what the record names for the emulator now.
///
/// Nothing is written: this is the whole of a dry run. Every call it makes to the tools that read an
/// application's settings has the 15 seconds that a call has, and all of them together have 20: a
/// host whose settings service does not answer fails the plan, and the writes that follow keep the
/// time they need.
///
/// # Errors
///
/// Returns why the profile is not written.
pub fn plan(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    command: &[String],
    recorded: Option<&RecordedProfile>,
) -> Result<Plan, ProfileError> {
    tool::reading(|| work_out(terminal, home, command, recorded))
}

/// The work of [`plan`].
fn work_out(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    command: &[String],
    recorded: Option<&RecordedProfile>,
) -> Result<Plan, ProfileError> {
    if !is_present(terminal, home) {
        return Err(ProfileError::NotInstalled(terminal));
    }
    if recorded.is_some_and(|profile| !home.confines(profile))
        || profile_path(terminal, home).is_some_and(|destination| !home.may_write(&destination))
    {
        return Err(ProfileError::Outside(terminal));
    }
    match terminal {
        ProfileTerminal::Konsole => {
            let destination = konsole::profile_path(home);
            let text = keeping_the_look(
                terminal,
                &destination,
                konsole::profile_text(command)?,
                recorded,
            );
            plan_file(
                terminal,
                &destination,
                &konsole::watched(home),
                text,
                command,
                recorded,
            )
        }
        ProfileTerminal::Iterm2 => {
            let destination = iterm2::profile_path(home);
            // A profile written again is the same profile to iTerm2: the identifier the file holds
            // is kept, when it is the file kr wrote.
            let guid = match recorded.map(|profile| &profile.wrote) {
                Some(Wrote::File(wrote))
                    if files::presence(&destination)
                        == files::Presence::File(wrote.sha256.clone()) =>
                {
                    std::fs::read_to_string(&destination)
                        .ok()
                        .and_then(|text| iterm2::guid_in(&text))
                }
                _ => None,
            }
            .unwrap_or_else(iterm2::new_guid);
            let text = keeping_the_look(
                terminal,
                &destination,
                iterm2::profile_text(command, &guid),
                recorded,
            );
            plan_file(
                terminal,
                &destination,
                &iterm2::watched(home),
                text,
                command,
                recorded,
            )
        }
        ProfileTerminal::WindowsTerminal => {
            let (Some(destination), Some(watched)) = (
                windows_terminal::profile_path(home),
                windows_terminal::watched(home),
            ) else {
                return Err(ProfileError::NotOnThisPlatform(terminal));
            };
            plan_file(
                terminal,
                &destination,
                &watched,
                windows_terminal::profile_text(command),
                command,
                recorded,
            )
        }
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => {
            let spec = settings_spec(terminal)?;
            let earlier = match recorded.map(|profile| &profile.wrote) {
                Some(Wrote::Settings(wrote)) => Some(wrote),
                Some(_) => return Err(ProfileError::RecordedOtherwise(terminal)),
                None => None,
            };
            let plan =
                gsettings::plan(&home.settings, spec, &words::shell_words(command), earlier)?;
            // A profile that was changed after kr wrote it is not kr's to write over. The write
            // reads it again before it changes a key, and puts back what it changed if it fails.
            if let Some(earlier) = earlier {
                match gsettings::read(&home.settings, spec, earlier)? {
                    gsettings::Reading::Changed => {
                        return Err(ProfileError::Changed {
                            place: PathBuf::from(&earlier.path),
                        });
                    }
                    gsettings::Reading::Unchanged { .. } | gsettings::Reading::Gone => {}
                }
            }
            Ok(Plan {
                terminal,
                command: command.to_vec(),
                wrote: Wrote::Settings(plan.wrote.clone()),
                how: How::Settings(Box::new(plan)),
            })
        }
        ProfileTerminal::AppleTerminal => {
            let earlier = match recorded.map(|profile| &profile.wrote) {
                Some(Wrote::Preferences(wrote)) => Some(wrote),
                Some(_) => return Err(ProfileError::RecordedOtherwise(terminal)),
                None => None,
            };
            let plan = apple::plan(home, &words::exec_words(command), earlier)?;
            Ok(Plan {
                terminal,
                command: command.to_vec(),
                wrote: Wrote::Preferences(plan.wrote.clone()),
                how: How::Preferences(Box::new(plan)),
            })
        }
    }
}

/// The text of a profile file that an install writes again: the look the default gave the profile
/// (the parent profile it names) stays, where the file that stands is the one the record names. A
/// file that is not that one, or that names no parent, gives the text as it is, and the plan then
/// refuses or writes it as it does for any file.
fn keeping_the_look(
    terminal: ProfileTerminal,
    destination: &Path,
    text: String,
    recorded: Option<&RecordedProfile>,
) -> String {
    let standing = match recorded.map(|profile| &profile.wrote) {
        Some(Wrote::File(wrote))
            if files::presence(destination) == files::Presence::File(wrote.sha256.clone()) =>
        {
            std::fs::read_to_string(destination).ok()
        }
        _ => None,
    };
    let kept = standing.and_then(|standing| match terminal {
        ProfileTerminal::Konsole => {
            konsole::parent_in(&standing).and_then(|parent| konsole::with_parent(&text, &parent))
        }
        ProfileTerminal::Iterm2 => {
            iterm2::parent_in(&standing).and_then(|parent| iterm2::with_parent(&text, &parent))
        }
        _ => None,
    });
    kept.unwrap_or(text)
}

/// The settings layout of an application that keeps its profiles there.
fn settings_spec(terminal: ProfileTerminal) -> Result<gsettings::Spec, ProfileError> {
    match terminal {
        ProfileTerminal::GnomeTerminal => Ok(gsettings::GNOME),
        ProfileTerminal::Ptyxis => Ok(gsettings::PTYXIS),
        _ => Err(ProfileError::NotOnThisPlatform(terminal)),
    }
}

/// The plan of a profile that is one file in a directory the emulator watches.
fn plan_file(
    terminal: ProfileTerminal,
    destination: &Path,
    watched: &Path,
    text: String,
    command: &[String],
    recorded: Option<&RecordedProfile>,
) -> Result<Plan, ProfileError> {
    let place = destination.to_path_buf();
    let staging = watched
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| ProfileError::io(destination, std::io::ErrorKind::NotFound.into()))?;
    let earlier = match recorded.map(|profile| &profile.wrote) {
        Some(Wrote::File(wrote)) => Some(wrote),
        Some(_) => return Err(ProfileError::RecordedOtherwise(terminal)),
        None => None,
    };
    let (replace, made): (Option<String>, Vec<PathBuf>) =
        match (earlier, files::presence(destination)) {
            // Nothing the record names is there, and something is: it is not kr's.
            (
                None,
                files::Presence::File(_) | files::Presence::Unreadable(_) | files::Presence::Other,
            ) => {
                return Err(ProfileError::Foreign { place });
            }
            (None, files::Presence::Missing) => {
                (None, files::missing_directories(&parent_of(destination)))
            }
            (Some(earlier), presence) => {
                let recorded_file = earlier.file()?;
                if recorded_file != destination {
                    return Err(ProfileError::RecordedElsewhere {
                        terminal,
                        recorded: recorded_file,
                    });
                }
                match presence {
                    files::Presence::File(sha) if sha == earlier.sha256 => {
                        (Some(sha), earlier.made_directories()?)
                    }
                    files::Presence::File(_)
                    | files::Presence::Unreadable(_)
                    | files::Presence::Other => {
                        return Err(ProfileError::Changed { place });
                    }
                    // Gone since: written again, and the directories it needed are made again.
                    files::Presence::Missing => {
                        (None, files::missing_directories(&parent_of(destination)))
                    }
                }
            }
        };
    let wrote = Wrote::File(FileWrote::intending(destination, &text, &made));
    Ok(Plan {
        terminal,
        command: command.to_vec(),
        wrote,
        how: How::File {
            destination: destination.to_path_buf(),
            staging,
            text,
            made,
            replace,
        },
    })
}

/// The directory a file is in.
fn parent_of(path: &Path) -> PathBuf {
    path.parent().map_or_else(PathBuf::new, Path::to_path_buf)
}

/// Installs the profile `plan` describes: the record is told first, then the profile is written,
/// and a write that fails takes the record's entry back.
///
/// # Errors
///
/// Returns the failure of the record or of the write.
pub fn install(held: &HeldProfiles<'_>, plan: &Plan) -> Result<(), ProfileError> {
    let before = held.profile(plan.terminal)?;
    // An install again writes the profile and leaves what the entry holds of the emulator's default
    // as it is. A removal that waited is withdrawn by it: the profile is wanted again, and the host
    // must not take it out at the program's next exit.
    let (defaults, pending) = before.as_ref().map_or((Vec::new(), None), |profile| {
        (
            profile.defaults.clone(),
            profile
                .pending
                .filter(|pending| *pending != Pending::Remove),
        )
    });
    let recorded = |wrote: Wrote| RecordedProfile {
        terminal: plan.terminal,
        command: plan.command.clone(),
        wrote,
        defaults: defaults.clone(),
        pending,
    };
    // While a profile is written over one kr wrote before, it may hold either: the record says so,
    // and says it of the new write only until the write is known to hold.
    let while_written = match (&before, &plan.wrote) {
        // An entry is written whole, so it holds what it holds now or what is to be written: the
        // record says what it holds now, which is read, not taken from the record.
        (
            Some(RecordedProfile {
                wrote: Wrote::Preferences(recorded),
                ..
            }),
            Wrote::Preferences(wrote),
        ) => {
            let mut wrote = wrote.clone();
            wrote.earlier = apple::current_entry(recorded)?;
            Wrote::Preferences(wrote)
        }
        (Some(profile), wrote) => wrote.clone().over(&profile.wrote),
        (None, wrote) => wrote.clone(),
    };
    held.put(recorded(while_written.clone()))?;
    if let Err((error, left_over)) = write(plan) {
        // What the write could not take back stays recorded, so that a removal can finish the job.
        if !left_over {
            match before {
                Some(profile) => held.put(profile)?,
                None => held.forget(plan.terminal)?,
            }
        }
        return Err(error);
    }
    if while_written != plan.wrote {
        held.put(recorded(plan.wrote.clone()))?;
    }
    Ok(())
}

/// Records an install of Terminal's profile that waits for Terminal to quit: the entry is recorded
/// as it will be written, with the change pending, and nothing is written. [`apply`] writes it from
/// the record alone. Only a profile that is an entry of the program's own preferences waits whole;
/// a profile that is a file is written at once and only its default waits.
///
/// # Errors
///
/// Returns the failure of the record.
pub fn install_waiting(held: &HeldProfiles<'_>, plan: &Plan) -> Result<(), ProfileError> {
    let before = held.profile(plan.terminal)?;
    // An entry that stands over one kr wrote before is still what Terminal holds until it is
    // written, so the record names both texts, as an install does while it writes: the entry that
    // stands is read now, not taken from the record, and [`apply`] finds it again and writes over it.
    let wrote = match (&before, &plan.wrote) {
        (
            Some(RecordedProfile {
                wrote: Wrote::Preferences(standing),
                ..
            }),
            Wrote::Preferences(planned),
        ) => {
            let mut planned = planned.clone();
            planned.earlier = apple::current_entry(standing)?;
            Wrote::Preferences(planned)
        }
        (_, wrote) => wrote.clone(),
    };
    let defaults = before.map_or_else(Vec::new, |profile| profile.defaults);
    held.put(RecordedProfile {
        terminal: plan.terminal,
        command: plan.command.clone(),
        wrote,
        defaults,
        pending: Some(Pending::Install),
    })?;
    Ok(())
}

/// What applying a pending change came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The record holds no change that waits for the program.
    NothingPending,
    /// The program runs: the change waits, and the next exit of the program tries again.
    Waiting,
    /// The install was made and the default was tried, with this result.
    Installed(defaults::Defaulting),
    /// The removal was made, with this result.
    Removed(Removed),
}

/// Makes the change that waits for `terminal` to quit, working from the record alone: what the
/// entry's keys and the profile hold is read from the record's own places (for Konsole the key's
/// place, the earlier profile and the Snap look are read from the environment of this run), and
/// the gates are read again now. A program that runs again leaves the change pending, and so does
/// a failure, a trial that did not qualify and a key that could not be read. The change is over
/// once its default is made or is refused for a reason that lasts.
///
/// # Errors
///
/// Returns the failure of the record or of a write; the change stays pending then.
pub fn apply(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
    outside: &defaults::Outside,
) -> Result<Applied, ProfileError> {
    let Some(profile) = held.profile(terminal)? else {
        return Ok(Applied::NothingPending);
    };
    let Some(pending) = profile.pending else {
        return Ok(Applied::NothingPending);
    };
    if must_wait(terminal) {
        return Ok(Applied::Waiting);
    }
    if !home.confines(&profile) {
        return Err(ProfileError::Outside(terminal));
    }
    match pending {
        Pending::Remove => remove(held, terminal, home).map(Applied::Removed),
        Pending::Install => {
            // Terminal's entry waited too: it is written from the text the record holds, where
            // there is none and over the entry the record names where one stands (an install that
            // waited over an earlier release's entry). The record then holds the new text alone.
            if let (Wrote::Preferences(wrote), Standing::Missing | Standing::Matches) =
                (&profile.wrote, standing(&profile, home))
            {
                let plan = apple::PreferencesPlan {
                    domain: wrote.domain.clone(),
                    wrote: wrote.clone(),
                    previous: Some(wrote.clone()),
                    entry: wrote.canonical.clone(),
                };
                apple::write(&plan).map_err(|(error, _)| error)?;
                let mut written = wrote.clone();
                written.earlier = None;
                held.put(RecordedProfile {
                    wrote: Wrote::Preferences(written),
                    ..profile
                })?;
            }
            // The change waits on until its default is made or is refused for a reason that lasts:
            // a failure, a trial that did not qualify and a key that could not be read leave it
            // pending for the next exit of the program.
            let made = defaults::make_default(held, terminal, home, outside)?;
            let over = match &made {
                defaults::Defaulting::Made | defaults::Defaulting::Already => true,
                defaults::Defaulting::Waits => false,
                defaults::Defaulting::Not(reason) => !reason.may_pass(),
            };
            if over
                && let Some(profile) = held.profile(terminal)?
                && profile.pending.is_some()
            {
                held.put(RecordedProfile {
                    pending: None,
                    ..profile
                })?;
            }
            Ok(Applied::Installed(made))
        }
    }
}

/// Carries out a plan. A failure says whether anything may be left that the write could not take
/// back.
fn write(plan: &Plan) -> Result<(), (ProfileError, bool)> {
    match &plan.how {
        How::File {
            destination,
            staging,
            text,
            made,
            replace,
        } => match files::publish(destination, staging, text, made, replace.as_deref()) {
            Ok(files::Published::Written) => Ok(()),
            Ok(files::Published::Changed) => Err((
                ProfileError::Changed {
                    place: destination.clone(),
                },
                false,
            )),
            Err(error) => Err((ProfileError::io(destination, error), false)),
        },
        How::Settings(plan) => gsettings::write(plan),
        How::Preferences(plan) => apple::write(plan),
    }
}

/// Where a recorded profile stands against what is there now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// It is there and holds what was written.
    Matches,
    /// It is there and holds something else.
    Changed,
    /// It is not there.
    Missing,
    /// Its keys are written and it is not in the list the application reads its profiles from.
    Unlisted,
    /// It could not be read: the tool that reads it did not answer.
    Unreadable,
}

/// What `status` knows of one emulator.
#[derive(Clone, Debug)]
pub struct Status {
    /// The emulator.
    pub terminal: ProfileTerminal,
    /// Whether it is installed.
    pub present: bool,
    /// What the record names for it, if anything.
    pub recorded: Option<RecordedProfile>,
    /// Where the recorded profile stands, when one is recorded.
    pub standing: Option<Standing>,
    /// Whether something is at the profile's place that the record does not name.
    pub foreign: bool,
    /// Whether the recorded profile is the emulator's default.
    pub default: bool,
    /// Whether it could be read whether it is: where it could not, `default` is false and a
    /// removal would stop.
    pub default_known: bool,
}

/// Reads the state of `terminal`'s profile. It writes nothing and holds nothing.
#[must_use]
pub fn status(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    recorded: Option<RecordedProfile>,
) -> Status {
    let standing = recorded.as_ref().map(|profile| standing(profile, home));
    let foreign = recorded.is_none()
        && (profile_path(terminal, home)
            .is_some_and(|path| files::presence(&path) != files::Presence::Missing)
            || settings_spec(terminal).is_ok_and(|spec| {
                is_present(terminal, home) && gsettings::foreign(&home.settings, spec)
            })
            || (terminal == ProfileTerminal::AppleTerminal && apple::foreign(home)));
    let default_read = recorded
        .as_ref()
        .map(|profile| is_default(terminal, home, profile));
    let default = matches!(default_read, Some(Ok(true)));
    let default_known = !matches!(default_read, Some(Err(_)));
    Status {
        terminal,
        present: is_present(terminal, home),
        recorded,
        standing,
        foreign,
        default,
        default_known,
    }
}

/// Where a recorded profile stands.
fn standing(profile: &RecordedProfile, home: &ProfileHome) -> Standing {
    // A profile this run is confined away from is not looked at: what it holds is not known.
    if !home.confines(profile) {
        return Standing::Unreadable;
    }
    match &profile.wrote {
        Wrote::File(wrote) => match wrote.file().map(|file| files::presence(&file)) {
            Ok(files::Presence::Missing) => Standing::Missing,
            Ok(files::Presence::File(sha)) if sha == wrote.sha256 => Standing::Matches,
            Ok(files::Presence::Unreadable(_)) => Standing::Unreadable,
            _ => Standing::Changed,
        },
        Wrote::Settings(wrote) => settings_spec(profile.terminal).map_or(
            Standing::Changed,
            |spec| match gsettings::read(&home.settings, spec, wrote) {
                Ok(gsettings::Reading::Unchanged { in_list: true }) => Standing::Matches,
                Ok(gsettings::Reading::Unchanged { in_list: false }) => Standing::Unlisted,
                Ok(gsettings::Reading::Gone) => Standing::Missing,
                Ok(gsettings::Reading::Changed) => Standing::Changed,
                Err(_) => Standing::Unreadable,
            },
        ),
        Wrote::Preferences(wrote) => match apple::reading(&wrote.domain, wrote) {
            Ok(apple::Reading::Matches) => Standing::Matches,
            Ok(apple::Reading::Changed) => Standing::Changed,
            Ok(apple::Reading::Missing) => Standing::Missing,
            Err(_) => Standing::Unreadable,
        },
    }
}

/// Where a terminal application's profile file is, for those whose profile is a file.
fn profile_path(terminal: ProfileTerminal, home: &ProfileHome) -> Option<PathBuf> {
    match terminal {
        ProfileTerminal::Konsole => Some(konsole::profile_path(home)),
        ProfileTerminal::Iterm2 => Some(iterm2::profile_path(home)),
        ProfileTerminal::WindowsTerminal => windows_terminal::profile_path(home),
        _ => None,
    }
}

/// Whether the recorded profile is the emulator's default.
///
/// # Errors
///
/// Returns why that cannot be told: a tool or a settings file that does not answer is not taken to
/// mean the profile is not the default.
fn is_default(
    terminal: ProfileTerminal,
    home: &ProfileHome,
    profile: &RecordedProfile,
) -> Result<bool, ProfileError> {
    if !home.confines(profile) {
        return Err(ProfileError::Outside(terminal));
    }
    match terminal {
        ProfileTerminal::Konsole => konsole::is_default(home),
        ProfileTerminal::Iterm2 => match &profile.wrote {
            Wrote::File(wrote) => {
                let file = wrote.file()?;
                match std::fs::read_to_string(&file) {
                    Ok(text) => iterm2::guid_in(&text)
                        .map_or(Ok(false), |guid| iterm2::is_default(home, &guid)),
                    // No file, or a file where a folder on the way should be: no profile to be the default.
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(false)
                    }
                    Err(error) => Err(ProfileError::io(&file, error)),
                }
            }
            _ => Ok(false),
        },
        ProfileTerminal::WindowsTerminal => windows_terminal::is_default(home),
        ProfileTerminal::GnomeTerminal | ProfileTerminal::Ptyxis => match &profile.wrote {
            Wrote::Settings(wrote) => {
                gsettings::is_default(&home.settings, settings_spec(terminal)?, wrote)
            }
            _ => Ok(false),
        },
        ProfileTerminal::AppleTerminal => match &profile.wrote {
            Wrote::Preferences(wrote) => apple::is_default(&wrote.domain, wrote),
            _ => Ok(false),
        },
    }
}

/// What a removal came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removed {
    /// The record named nothing for the emulator.
    NotRecorded,
    /// The profile is taken out.
    Removed,
    /// The profile was already gone.
    AlreadyGone,
    /// The profile was changed after kr wrote it. It is left, and the record forgets it.
    Changed {
        /// Where the changed profile is.
        left_at: String,
    },
    /// The profile is the emulator's default. It is left and the record keeps it.
    Default,
    /// The removal waits for the program to quit: the record holds it as pending.
    Waiting,
}

/// Takes `terminal`'s profile out, working from the record alone. What became of each key of the
/// default is dropped: [`remove_reporting`] says it.
///
/// # Errors
///
/// Returns the failure of the record or of the removal; the record keeps the entry then.
pub fn remove(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
) -> Result<Removed, ProfileError> {
    remove_reporting(held, terminal, home).map(|(removed, _)| removed)
}

/// A profile that is still the program's default is left and stays recorded, with no removal
/// waiting for it: the keys were put back, the person chooses another default, and a removal that
/// stayed pending would be tried at each exit of the program with the same result.
fn left_as_default(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    ends: Vec<defaults::KeyEnd>,
) -> Result<(Removed, Vec<defaults::KeyEnd>), ProfileError> {
    if let Some(profile) = held.profile(terminal)?
        && profile.pending == Some(Pending::Remove)
    {
        held.put(RecordedProfile {
            pending: None,
            ..profile
        })?;
    }
    Ok((Removed::Default, ends))
}

/// Takes `terminal`'s profile out, working from the record alone, and says what became of each key
/// of the default it put back: none where the profile was never made the default, or where the
/// removal waits.
///
/// The default goes back first. Where the program runs and rewrites its settings when it quits, the
/// removal waits for it when the profile was made the default, and when the profile is an entry of
/// the program's own preferences: a profile that is still its default must not be taken out from
/// under it, and an entry written to the preferences while it runs is lost or written back when it
/// ends. A profile that is a file, with no default made, is taken out at once.
///
/// # Errors
///
/// Returns the failure of the record or of the removal; the record keeps the entry then.
pub fn remove_reporting(
    held: &HeldProfiles<'_>,
    terminal: ProfileTerminal,
    home: &ProfileHome,
) -> Result<(Removed, Vec<defaults::KeyEnd>), ProfileError> {
    let Some(profile) = held.profile(terminal)? else {
        return Ok((Removed::NotRecorded, Vec::new()));
    };
    if !home.confines(&profile) {
        return Err(ProfileError::Outside(terminal));
    }
    if must_wait(terminal)
        && (profile.made_the_default() || matches!(profile.wrote, Wrote::Preferences(_)))
    {
        held.put(RecordedProfile {
            pending: Some(Pending::Remove),
            ..profile
        })?;
        return Ok((Removed::Waiting, Vec::new()));
    }
    let ends = if profile.made_the_default() {
        defaults::restore(terminal, home, &profile)?
    } else {
        Vec::new()
    };
    let removed = match &profile.wrote {
        Wrote::File(wrote) => {
            let destination = wrote.file()?;
            if standing(&profile, home) != Standing::Missing
                && is_default(terminal, home, &profile)?
            {
                return left_as_default(held, terminal, ends);
            }
            let staging = match terminal {
                ProfileTerminal::Konsole => konsole::staging(&destination),
                ProfileTerminal::Iterm2 => iterm2::staging(&destination),
                ProfileTerminal::WindowsTerminal => windows_terminal::staging(&destination),
                _ => None,
            }
            .ok_or_else(|| ProfileError::io(&destination, std::io::ErrorKind::NotFound.into()))?;
            match files::remove_if_unchanged(
                &destination,
                &staging,
                &wrote.sha256,
                &wrote.made_directories()?,
            )
            .map_err(|error| ProfileError::io(&destination, error))?
            {
                files::Removal::Gone => Removed::AlreadyGone,
                files::Removal::Removed => Removed::Removed,
                files::Removal::Changed { left_at, .. } => Removed::Changed {
                    left_at: left_at.display().to_string(),
                },
            }
        }
        Wrote::Settings(wrote) => {
            let spec = settings_spec(terminal)?;
            let reading = gsettings::read(&home.settings, spec, wrote)?;
            if reading != gsettings::Reading::Gone && is_default(terminal, home, &profile)? {
                return left_as_default(held, terminal, ends);
            }
            match reading {
                gsettings::Reading::Gone => Removed::AlreadyGone,
                gsettings::Reading::Unchanged { in_list } => {
                    match gsettings::take_out(&home.settings, spec, wrote, in_list)? {
                        gsettings::TakenOut::Removed => Removed::Removed,
                        gsettings::TakenOut::Changed => Removed::Changed {
                            left_at: wrote.path.clone(),
                        },
                    }
                }
                gsettings::Reading::Changed => Removed::Changed {
                    left_at: wrote.path.clone(),
                },
            }
        }
        Wrote::Preferences(wrote) => match apple::take_out(&wrote.domain, wrote)? {
            apple::TakenOut::Default => return left_as_default(held, terminal, ends),
            apple::TakenOut::Removed => Removed::Removed,
            apple::TakenOut::AlreadyGone => Removed::AlreadyGone,
            apple::TakenOut::Changed => Removed::Changed {
                left_at: format!("{}.{}", wrote.key, wrote.entry),
            },
        },
    };
    held.forget(terminal)?;
    Ok((removed, ends))
}
