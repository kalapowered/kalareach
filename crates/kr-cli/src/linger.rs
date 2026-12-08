//! `kr host linger`: lingering for the user, which keeps the user's service manager running while
//! nobody is signed in, and so lets a daemon that the manager starts at boot run at all.
//!
//! The command reads the setting, turns it on for the user it runs as, and turns it off again only
//! while its own record still fits: the record holds which file the login manager made for this
//! user when this command turned lingering on, and a person or an administrator who turned it off
//! and on again since has made another. It never uses `sudo` and never asks for a password: where
//! the system refuses, it changes nothing and prints the command an administrator runs. The one
//! place an outside program starts is `loginctl`, with argument lists made here from fixed words and
//! the user's number.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::LingerArguments;
use crate::error::{CliError, Result};
use crate::output::{self, Document};
use crate::report::{self, Completion};

/// The file in the state root that records that this command turned lingering on.
pub const MARKER_FILE: &str = "host-linger";

/// The folder in which the login manager keeps one file for each user whose lingering is on.
pub const LOGIN_FOLDER: &str = "/var/lib/systemd/linger";

/// What a record starts with: a fixed line, then the identity of the login manager's file.
const MARKER_HEAD: &str = "kr host linger turned lingering on\n";

/// The most a marker can hold and still be one.
const MARKER_LIMIT: u64 = 256;

/// The most of what `loginctl` prints that is kept.
const OUTPUT_LIMIT: usize = 4096;

/// How long one `loginctl` command may take.
const LOGINCTL_BOUND: Duration = Duration::from_secs(20);

/// The longest account name this command takes as a file name.
#[cfg(unix)]
const NAME_LIMIT: usize = 256;

/// The number of the account that runs this command. A build with the `testing` feature takes it
/// from `KR_TESTING_ACCOUNT_NUMBER` where that holds a number, so that a case can run a command as
/// the superuser against stand-in tools; no shipped build has the feature.
#[must_use]
pub fn account_number() -> u32 {
    #[cfg(feature = "testing")]
    if let Some(number) = std::env::var("KR_TESTING_ACCOUNT_NUMBER")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        return number;
    }
    kr_ipc::paths::current_uid()
}

/// Where the login manager's files are: [`LOGIN_FOLDER`]. A build with the `testing` feature takes
/// the folder from `KR_TESTING_LOGIN_FOLDER` where that names one.
fn login_folder() -> PathBuf {
    #[cfg(feature = "testing")]
    if let Some(folder) = std::env::var_os("KR_TESTING_LOGIN_FOLDER") {
        return PathBuf::from(folder);
    }
    PathBuf::from(LOGIN_FOLDER)
}

/// What the system says about lingering for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    /// Lingering is on.
    On,
    /// Lingering is off.
    Off,
    /// The system gave no answer this command can read.
    Unknown,
}

impl Setting {
    /// The setting as `loginctl show-user --property=Linger --value` prints it.
    #[must_use]
    pub fn of(printed: &str) -> Self {
        match printed.trim() {
            "yes" => Self::On,
            "no" => Self::Off,
            _ => Self::Unknown,
        }
    }

    /// The word the command says it with.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Unknown => "unknown",
        }
    }
}

/// What a change left as it was, where it changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Nothing to say beyond the setting.
    Nothing,
    /// There is no record that this command turned lingering on.
    NoRecord,
    /// Lingering is off already, and the record of it is taken away.
    AlreadyOff,
    /// Lingering is on, but the login manager's file is not the one the record names: it was turned
    /// off and on again since, and the record is taken away.
    NotThisCommands,
    /// The setting or the login manager's file could not be read, so nothing is changed.
    Unreadable,
}

/// What `--enable` and `--disable` came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    /// The setting after the command.
    pub setting: Setting,
    /// Whether this command changed the setting.
    pub changed: bool,
    /// What it left as it was, and why.
    pub left: Left,
}

/// The end that `kr host linger --enable` reached. A document of the command names it in the field
/// `end`, and setup says one sentence for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Lingering was off, it is on now, and the record that this command turned it on is made.
    TurnedOnAndRecorded,
    /// Lingering was on already, and is left alone and unrecorded.
    AlreadyOn,
    /// The system did not let the command turn lingering on, and nothing is changed.
    RefusedBySystem,
    /// Lingering was turned on, the record could not be made, and lingering is off again.
    TakenBackRecord,
    /// Lingering was turned on, its value could not be read back, and lingering is off again.
    TakenBackUnreadable,
    /// Lingering was turned on and the command could not take it back: it may be on with no record.
    TakingBackFailed,
}

impl End {
    /// The ends, in the order of the words below.
    pub const ALL: [Self; 6] = [
        Self::TurnedOnAndRecorded,
        Self::AlreadyOn,
        Self::RefusedBySystem,
        Self::TakenBackRecord,
        Self::TakenBackUnreadable,
        Self::TakingBackFailed,
    ];

    /// The word that names the end in a document.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::TurnedOnAndRecorded => "turned_on_and_recorded",
            Self::AlreadyOn => "already_on_and_left_alone",
            Self::RefusedBySystem => "refused_by_the_system",
            Self::TakenBackRecord => "taken_back_record_not_written",
            Self::TakenBackUnreadable => "taken_back_value_unreadable",
            Self::TakingBackFailed => "taking_back_failed",
        }
    }

    /// The end that `word` names, where it names one.
    #[must_use]
    pub fn of(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|end| end.word() == word)
    }
}

/// What `--enable` came to once it had asked the system to turn lingering on, or found it on.
enum Enabled {
    /// The command ended well.
    Done { change: Change, end: End },
    /// The command failed at `end`, with `setting` as the last read of the system gave it.
    Failed {
        end: End,
        setting: Setting,
        error: CliError,
    },
}

/// Which file the login manager made for this user: which file it is and when it last changed. The
/// manager makes a new one at each enable and removes it at each disable. The device number is kept
/// in the record for a person who reads it and is never compared: a device's number can change
/// at a reboot, and the start at boot means reboots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    file: u64,
    seconds: i64,
    nanos: i64,
}

impl Identity {
    /// Whether `other` is the same file as this one, by its file number and its change time.
    fn is_the_file_of(self, other: Self) -> bool {
        self.file == other.file && self.seconds == other.seconds && self.nanos == other.nanos
    }

    fn text(self) -> String {
        format!(
            "{MARKER_HEAD}device {}\nfile {}\nchanged {} {}\n",
            self.device, self.file, self.seconds, self.nanos
        )
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?.strip_prefix(MARKER_HEAD)?;
        let mut lines = text.lines();
        let device = lines.next()?.strip_prefix("device ")?.parse().ok()?;
        let file = lines.next()?.strip_prefix("file ")?.parse().ok()?;
        let mut changed = lines.next()?.strip_prefix("changed ")?.split(' ');
        let seconds = changed.next()?.parse().ok()?;
        let nanos = changed.next()?.parse().ok()?;
        (changed.next().is_none() && lines.next().is_none()).then_some(Self {
            device,
            file,
            seconds,
            nanos,
        })
    }
}

/// Why the command does not run for the user `uid`, where it does not: lingering is the user's own
/// setting, so root, which has no sessions of its own to keep, is refused before anything is read.
#[must_use]
pub fn refusal(uid: u32) -> Option<Shown> {
    (uid == 0).then(|| {
        Shown::said(
            "lingering is set for your own user, never as root: run this again as the user the \
             host belongs to",
        )
    })
}

/// Why a command that sets up `what` for the user `uid` does not run, where it does not: such a
/// setting is the user's own, and root is refused before the command selects an environment, takes
/// a lock or writes anything.
#[must_use]
pub fn own_user_only(what: &'static str, uid: u32) -> Option<Shown> {
    (uid == 0).then(|| {
        shown!(
            "{} is set for your own user, never as root: run this again as the user the host \
             belongs to",
            what
        )
    })
}

/// Runs `kr host linger`.
///
/// # Errors
///
/// Returns a usage failure on a system without lingering and for root, and says what the system
/// refused where it did not let the change be made.
pub fn command(paths: &HostPaths, arguments: &LingerArguments, json: bool) -> Result<Completion> {
    if !cfg!(target_os = "linux") {
        return Err(CliError::Usage(Shown::said(
            "lingering is a setting of Linux's login manager; this system has none",
        )));
    }
    let uid = account_number();
    if (arguments.enable || arguments.disable)
        && let Some(why) = refusal(uid)
    {
        return Err(CliError::Usage(why));
    }
    let folder = login_folder();
    if arguments.enable {
        match enable_in(paths, uid, &folder)? {
            Enabled::Done { change, end } => say(
                json,
                change,
                uid,
                fits(paths.state_root(), uid, &folder),
                Some(end),
            ),
            Enabled::Failed {
                end,
                setting,
                error,
            } => {
                if json {
                    output::document(&report::with_failure(
                        Document::new()
                            .with("linger", setting.word())
                            .with("end", end.word()),
                        &error,
                    ));
                } else {
                    report::failed(&error);
                }
                return Ok(Completion::Reported(error));
            }
        }
    } else if arguments.disable {
        let change = disable_in(paths, uid, &folder)?;
        say(json, change, uid, false, None);
    } else {
        let setting = present(uid);
        let recorded = fits(paths.state_root(), uid, &folder);
        if json {
            output::document(
                &Document::new()
                    .with("ok", true)
                    .with("linger", setting.word())
                    .with("recorded", recorded),
            );
        } else {
            output::say(&shown!(
                "Lingering is {}{}.",
                setting.word(),
                if recorded {
                    "; kr host linger turned it on"
                } else {
                    ""
                }
            ));
        }
    }
    Ok(Completion::Done)
}

/// Says what a change came to, for a person or as a document. `recorded` is whether the record
/// still fits the setting now. `end` is the end that `--enable` reached, which only a document
/// names.
fn say(json: bool, change: Change, uid: u32, recorded: bool, end: Option<End>) {
    if json {
        let mut document = Document::new()
            .with("ok", true)
            .with("linger", change.setting.word())
            .with("changed", change.changed);
        if let Some(end) = end {
            document.set("end", end.word());
        }
        output::document(&document);
        return;
    }
    if change.changed {
        output::say(&shown!("Lingering is now {}.", change.setting.word()));
        return;
    }
    match change.left {
        Left::NoRecord => output::say(&shown!(
            "Lingering is {}; kr host linger did not turn it on, so it leaves it as it is. To turn \
             it off yourself, run: loginctl disable-linger {}",
            change.setting.word(),
            uid
        )),
        Left::AlreadyOff => output::say(&Shown::said(
            "Lingering is off already; the record that kr host linger turned it on is removed.",
        )),
        Left::NotThisCommands => output::say(&shown!(
            "Lingering is on, but it was turned off and on again since kr host linger turned it \
             on, so it is no longer this command's: it is left as it is and the record is \
             removed. To turn it off yourself, run: loginctl disable-linger {}",
            uid
        )),
        Left::Unreadable => output::say(&shown!(
            "kr host linger could not tell whether lingering is still the one it turned on, so it \
             changed nothing. To see the setting, run: loginctl show-user {} --property=Linger",
            uid
        )),
        Left::Nothing if change.setting == Setting::On && recorded => output::say(&Shown::said(
            "Lingering is on; kr host linger turned it on.",
        )),
        Left::Nothing => output::say(&shown!(
            "Lingering is {}; this command changed nothing.",
            change.setting.word()
        )),
    }
}

/// Turns lingering on for `uid`, where it is off, and records that this command did.
///
/// The setting is read first and again after the request, whatever the request came to: a request
/// that failed or ran out of time may have been carried out. Lingering that is on now, and was off
/// before, is this command's, and its record is made from the login manager's file. Where the
/// record cannot be made, or the setting cannot be read after the request, lingering is turned off
/// again, which returns it to the state before: the command turns it on from a known `off` alone.
/// Where that fails too the error says what may be left on and the command that removes it.
///
/// # Errors
///
/// Returns the failure before anything was asked of the system: no `loginctl`, or a setting that
/// could not be read at first.
fn enable_in(paths: &HostPaths, uid: u32, folder: &Path) -> Result<Enabled> {
    match read_setting(uid) {
        Err(Unrun::Absent) => return Err(CliError::HostUnavailable(absent_words())),
        Err(Unrun::Failed) | Ok(Setting::Unknown) => {
            return Err(CliError::HostUnavailable(shown!(
                "lingering was not changed: the system did not say whether it is on. To see the \
                 setting, run: loginctl show-user {} --property=Linger",
                uid
            )));
        }
        Ok(Setting::On) => {
            return Ok(Enabled::Done {
                change: Change {
                    setting: Setting::On,
                    changed: false,
                    left: Left::Nothing,
                },
                end: End::AlreadyOn,
            });
        }
        Ok(Setting::Off) => {}
    }
    let number = uid.to_string();
    let _ = loginctl(&["--no-pager", "--no-ask-password", "enable-linger", &number]);
    Ok(match present(uid) {
        Setting::On => {
            match login_file(folder, uid).and_then(|identity| write_marker(paths, identity)) {
                Ok(()) => Enabled::Done {
                    change: Change {
                        setting: Setting::On,
                        changed: true,
                        left: Left::Nothing,
                    },
                    end: End::TurnedOnAndRecorded,
                },
                Err(why) => {
                    let (taken_back, setting) = take_back(uid, &number);
                    Enabled::Failed {
                        end: if taken_back {
                            End::TakenBackRecord
                        } else {
                            End::TakingBackFailed
                        },
                        setting,
                        error: CliError::Other(if taken_back {
                            shown!(
                                "lingering was turned off again, because the record that this \
                                 command turned it on could not be made: {}",
                                why
                            )
                        } else {
                            shown!(
                                "lingering is on, and the record that this command turned it on \
                                 could not be made: {}. To turn lingering off, run: loginctl \
                                 disable-linger {}",
                                why,
                                uid
                            )
                        }),
                    }
                }
            }
        }
        Setting::Off => Enabled::Failed {
            end: End::RefusedBySystem,
            setting: Setting::Off,
            // The account is named by its number, which a person can read and an administrator can
            // give to `loginctl` as it is.
            error: CliError::HostUnavailable(shown!(
                "the system did not let this command turn lingering on. Ask an administrator to \
                 run: sudo loginctl enable-linger {}",
                uid
            )),
        },
        Setting::Unknown => {
            let (taken_back, setting) = take_back(uid, &number);
            Enabled::Failed {
                end: if taken_back {
                    End::TakenBackUnreadable
                } else {
                    End::TakingBackFailed
                },
                setting,
                error: CliError::HostUnavailable(if taken_back {
                    shown!(
                        "lingering was turned off again, because the system took the request to \
                         turn it on and then did not say whether it is on"
                    )
                } else {
                    shown!(
                        "the system took the request to turn lingering on, the setting cannot be \
                         read back, and this command could not turn it off again, so lingering \
                         may be on with no record. To see it, run: loginctl show-user {} \
                         --property=Linger; to turn it off, run: loginctl disable-linger {}",
                        uid,
                        uid
                    )
                }),
            }
        }
    })
}

/// Turns lingering off again for `uid` after this command turned it on from `off`, and says whether
/// that came out, with the setting read afterwards: the call must end well and the system must say
/// that lingering is off.
fn take_back(uid: u32, number: &str) -> (bool, Setting) {
    let ended = loginctl(&["--no-pager", "--no-ask-password", "disable-linger", number])
        .is_ok_and(|ran| ran.ok);
    let setting = present(uid);
    (ended && setting == Setting::Off, setting)
}

/// Turns lingering off for `uid` only while the record still fits, and takes the record away once
/// it has. Otherwise nothing is changed.
///
/// # Errors
///
/// Returns what the system refused, with the plain command, and keeps the record; and a record
/// that could not be removed.
pub fn disable(paths: &HostPaths, uid: u32) -> Result<Change> {
    disable_in(paths, uid, &login_folder())
}

/// [`disable`], with the folder of the login manager's files given.
///
/// It reads the setting and the login manager's file first. Where lingering is off, or the file is
/// not the one the record names (it was turned off and on again for a need of someone's own), the
/// record is removed and nothing else is changed. Where the setting or the file cannot be read,
/// nothing is changed, and the record stays.
fn disable_in(paths: &HostPaths, uid: u32, folder: &Path) -> Result<Change> {
    let setting = present(uid);
    let Some(recorded) = marker(paths.state_root()) else {
        return Ok(Change {
            setting,
            changed: false,
            left: Left::NoRecord,
        });
    };
    let left = |setting, left| {
        Ok(Change {
            setting,
            changed: false,
            left,
        })
    };
    match setting {
        Setting::Unknown => return left(Setting::Unknown, Left::Unreadable),
        Setting::Off => {
            remove_marker(paths)?;
            return left(Setting::Off, Left::AlreadyOff);
        }
        Setting::On => {}
    }
    match login_file(folder, uid) {
        Err(_) => return left(Setting::On, Left::Unreadable),
        Ok(now) if !now.is_the_file_of(recorded) => {
            remove_marker(paths)?;
            return left(Setting::On, Left::NotThisCommands);
        }
        Ok(_) => {}
    }
    let number = uid.to_string();
    if !loginctl(&["--no-pager", "--no-ask-password", "disable-linger", &number])
        .is_ok_and(|ran| ran.ok)
    {
        return Err(CliError::HostUnavailable(shown!(
            "the system did not let this command turn lingering off. To do it yourself, run: \
             loginctl disable-linger {}",
            uid
        )));
    }
    remove_marker(paths)?;
    Ok(Change {
        setting: present(uid),
        changed: true,
        left: Left::Nothing,
    })
}

/// Words for a system that has no `loginctl`.
fn absent_words() -> Shown {
    Shown::said(
        "lingering is set with loginctl, which this system does not have, so nothing was changed",
    )
}

/// The marker's place.
fn marker_path(paths: &HostPaths) -> PathBuf {
    paths.state_root().join(MARKER_FILE)
}

/// What the record in `state_root` holds, where it is there, is this user's and reads as one this
/// command wrote.
fn marker(state_root: &Path) -> Option<Identity> {
    kr_ipc::paths::read_owner_only_file(&state_root.join(MARKER_FILE), MARKER_LIMIT)
        .ok()
        .flatten()
        .and_then(|bytes| Identity::parse(&bytes))
}

/// Whether the record in `state_root` still fits: lingering is on, and the login manager's file is
/// the one the record names.
fn fits(state_root: &Path, uid: u32, folder: &Path) -> bool {
    marker(state_root).is_some_and(|recorded| {
        present(uid) == Setting::On
            && login_file(folder, uid).is_ok_and(|now| now.is_the_file_of(recorded))
    })
}

/// Whether this command turned lingering on and nothing has changed it since: the record in
/// `state_root` fits what stands now. A record that only parses is no such sign. This is the one
/// test of the record: the offer of the later uninstall, the take-back of the boot start and what
/// `kr host startup --clear` says of lingering all ask it.
#[must_use]
pub fn recorded(state_root: &Path, uid: u32) -> bool {
    fits(state_root, uid, &login_folder())
}

fn write_marker(paths: &HostPaths, identity: Identity) -> std::result::Result<(), Shown> {
    kr_ipc::paths::create_dir_all_owner_only(paths.state_root())
        .map_err(|error| Shown::io(&error))?;
    kr_ipc::paths::write_owner_only_file(&marker_path(paths), identity.text().as_bytes())
        .map_err(|error| Shown::ipc(&error))
}

/// Takes the record away, where it is there; a failure is the command's to report.
fn remove_marker(paths: &HostPaths) -> Result<()> {
    let path = marker_path(paths);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CliError::Other(shown!(
            "the record {} could not be removed, so a later kr host linger --disable still \
             finds it: {}",
            Shown::root(&path),
            Shown::io(&error)
        ))),
    }
}

/// The login manager's file for `uid`, named by the account's name.
#[cfg(unix)]
fn login_file(folder: &Path, uid: u32) -> std::result::Result<Identity, Shown> {
    use std::os::unix::fs::MetadataExt as _;

    let name = account_name(uid)
        .ok_or_else(|| Shown::said("the login manager did not give this account's name"))?;
    let path = folder.join(name);
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        shown!(
            "the login manager's file {} cannot be read: {}",
            Shown::root(&path),
            Shown::io(&error)
        )
    })?;
    if !metadata.file_type().is_file() {
        return Err(shown!(
            "the login manager's file {} is not a regular file",
            Shown::root(&path)
        ));
    }
    Ok(Identity {
        device: metadata.dev(),
        file: metadata.ino(),
        seconds: metadata.ctime(),
        nanos: metadata.ctime_nsec(),
    })
}

/// A system without Unix files has no login manager file.
#[cfg(not(unix))]
fn login_file(_folder: &Path, _uid: u32) -> std::result::Result<Identity, Shown> {
    Err(Shown::said("this system has no login manager file"))
}

/// The name of the account `uid`, as the login manager gives it, where it is a name that can stand
/// as a file name.
#[cfg(unix)]
fn account_name(uid: u32) -> Option<String> {
    let number = uid.to_string();
    let ran = loginctl(&[
        "--no-pager",
        "show-user",
        &number,
        "--property=Name",
        "--value",
    ])
    .ok()
    .filter(|ran| ran.ok)?;
    let name = ran.printed.trim();
    let sound = !name.is_empty()
        && name.len() <= NAME_LIMIT
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.chars().any(char::is_control);
    sound.then(|| name.to_owned())
}

/// What the system says lingering is for `uid` now, or that no `loginctl` is there to ask.
fn read_setting(uid: u32) -> std::result::Result<Setting, Unrun> {
    let number = uid.to_string();
    let ran = loginctl(&[
        "--no-pager",
        "show-user",
        &number,
        "--property=Linger",
        "--value",
    ])?;
    Ok(if ran.ok {
        Setting::of(&ran.printed)
    } else {
        Setting::Unknown
    })
}

/// What the system says lingering is for `uid` now.
fn present(uid: u32) -> Setting {
    read_setting(uid).unwrap_or(Setting::Unknown)
}

/// What a `loginctl` command came to.
struct Ran {
    ok: bool,
    printed: String,
}

/// Why `loginctl` was not run.
enum Unrun {
    /// There is no such program.
    Absent,
    /// It could not be started.
    Failed,
}

/// Runs `loginctl` with `arguments`, within [`LOGINCTL_BOUND`]: the one place this command starts
/// an outside program. What it prints on its error stream is not kept.
fn loginctl(arguments: &[&str]) -> std::result::Result<Ran, Unrun> {
    let mut child = Command::new("loginctl")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Unrun::Absent
            } else {
                Unrun::Failed
            }
        })?;
    let reader = child
        .stdout
        .take()
        .and_then(|pipe| crate::child_output::collect(pipe, OUTPUT_LIMIT, "loginctl answer").ok());
    let deadline = Instant::now() + LOGINCTL_BOUND;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet, so the number is still its.
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // A program the child started can hold its pipe open: the reader is not waited for after the
    // child was ended at its limit, and only for a short time after it ended on its own.
    let wait = if status.is_some() {
        crate::child_output::GRACE
    } else {
        Duration::ZERO
    };
    let printed = reader
        .map(|reader| String::from_utf8_lossy(&reader.finish(wait).bytes).into_owned())
        .unwrap_or_default();
    Ok(Ran {
        ok: status.is_some_and(|status| status.success()),
        printed,
    })
}
