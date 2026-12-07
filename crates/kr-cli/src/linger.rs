//! `kr host linger`: lingering for the user, which keeps the user's service manager running while
//! nobody is signed in, and so lets a daemon that the manager starts at boot run at all.
//!
//! The command reads the setting, turns it on for the user it runs as, and turns it off again only
//! where its own record says that it turned it on. It never uses `sudo` and never asks for a
//! password: where the system refuses, it changes nothing and prints the command an administrator
//! runs. The one place an outside program starts is [`loginctl`], with argument lists made here from
//! fixed words and the user's number.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::LingerArguments;
use crate::error::{CliError, Result};
use crate::output::{self, Document};
use crate::report::Completion;

/// The file in the state root that records that this command turned lingering on.
pub const MARKER_FILE: &str = "host-linger";

/// What the marker holds: a fixed line. Its presence is the record; nothing reads its words.
const MARKER_TEXT: &[u8] = b"kr host linger turned lingering on\n";

/// The most a marker can hold and still be one.
const MARKER_LIMIT: u64 = 256;

/// How long one `loginctl` command may take.
const LOGINCTL_BOUND: Duration = Duration::from_secs(20);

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

/// What `--enable` and `--disable` came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    /// The setting after the command.
    pub setting: Setting,
    /// Whether this command changed the setting.
    pub changed: bool,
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
    let uid = kr_ipc::paths::current_uid();
    if (arguments.enable || arguments.disable)
        && let Some(why) = refusal(uid)
    {
        return Err(CliError::Usage(why));
    }
    if arguments.enable {
        let change = enable(paths, uid)?;
        say(json, change, recorded(paths));
    } else if arguments.disable {
        let before = recorded(paths);
        let change = disable(paths, uid)?;
        say(json, change, before);
        if !before && !json {
            output::say(&shown!(
                "kr host linger did not turn lingering on, so it leaves it as it is. To turn it \
                 off yourself, run: loginctl disable-linger {}",
                uid
            ));
        }
    } else {
        let setting = present(uid);
        let recorded = recorded(paths);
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

/// Says what a change came to, for a person or as a document.
fn say(json: bool, change: Change, recorded_before: bool) {
    if json {
        output::document(
            &Document::new()
                .with("ok", true)
                .with("linger", change.setting.word())
                .with("changed", change.changed),
        );
    } else if change.changed {
        output::say(&shown!("Lingering is now {}.", change.setting.word()));
    } else if change.setting == Setting::On && recorded_before {
        output::say(&Shown::said(
            "Lingering is on; kr host linger turned it on.",
        ));
    } else {
        output::say(&shown!(
            "Lingering is {}; this command changed nothing.",
            change.setting.word()
        ));
    }
}

/// Turns lingering on for `uid`, where it is off, and records that this command did.
///
/// # Errors
///
/// Returns what the system refused, with the command an administrator runs; nothing else is
/// changed then.
pub fn enable(paths: &HostPaths, uid: u32) -> Result<Change> {
    let before = present(uid);
    if before == Setting::On {
        return Ok(Change {
            setting: Setting::On,
            changed: false,
        });
    }
    let number = uid.to_string();
    let ran = loginctl(&["--no-pager", "--no-ask-password", "enable-linger", &number]);
    if !ran.is_some_and(|ran| ran.ok) {
        // The account is named by its number, which a person can read and an administrator can
        // give to `loginctl` as it is.
        return Err(CliError::HostUnavailable(shown!(
            "the system did not let this command turn lingering on. Ask an administrator to run: \
             sudo loginctl enable-linger {}",
            uid
        )));
    }
    let after = present(uid);
    // A change from no to yes is the only one this command records as its own: an unreadable
    // earlier value says nothing of who made the setting.
    let changed = before == Setting::Off && after == Setting::On;
    if changed {
        write_marker(paths)?;
    }
    Ok(Change {
        setting: after,
        changed,
    })
}

/// Turns lingering off for `uid` only where the marker says this command turned it on, and takes
/// the marker away once the system has done it. Otherwise nothing is changed.
///
/// # Errors
///
/// Returns what the system refused, with the plain command, and keeps the marker.
pub fn disable(paths: &HostPaths, uid: u32) -> Result<Change> {
    if !recorded(paths) {
        return Ok(Change {
            setting: present(uid),
            changed: false,
        });
    }
    let number = uid.to_string();
    let ran = loginctl(&["--no-pager", "--no-ask-password", "disable-linger", &number]);
    if !ran.is_some_and(|ran| ran.ok) {
        return Err(CliError::HostUnavailable(shown!(
            "the system did not let this command turn lingering off. To do it yourself, run: \
             loginctl disable-linger {}",
            uid
        )));
    }
    let _ = std::fs::remove_file(marker_path(paths));
    Ok(Change {
        setting: present(uid),
        changed: true,
    })
}

/// The marker's place.
fn marker_path(paths: &HostPaths) -> std::path::PathBuf {
    paths.state_root().join(MARKER_FILE)
}

/// Whether the marker is there: a regular file of this user's that holds what this command wrote.
#[must_use]
pub fn recorded(paths: &HostPaths) -> bool {
    kr_ipc::paths::read_owner_only_file(&marker_path(paths), MARKER_LIMIT)
        .is_ok_and(|bytes| bytes.as_deref() == Some(MARKER_TEXT))
}

fn write_marker(paths: &HostPaths) -> Result<()> {
    kr_ipc::paths::create_dir_all_owner_only(paths.state_root()).map_err(|error| {
        CliError::Other(shown!(
            "lingering is on, but the record that this command turned it on could not be made: {}",
            Shown::io(&error)
        ))
    })?;
    kr_ipc::paths::write_owner_only_file(&marker_path(paths), MARKER_TEXT).map_err(CliError::Ipc)
}

/// What the system says lingering is for `uid` now.
fn present(uid: u32) -> Setting {
    let number = uid.to_string();
    loginctl(&[
        "--no-pager",
        "show-user",
        &number,
        "--property=Linger",
        "--value",
    ])
    .filter(|ran| ran.ok)
    .map_or(Setting::Unknown, |ran| Setting::of(&ran.printed))
}

/// What a `loginctl` command came to.
struct Ran {
    ok: bool,
    printed: String,
}

/// Runs `loginctl` with `arguments`, within [`LOGINCTL_BOUND`]: the one place this command starts
/// an outside program. What it prints on its error stream is not kept.
fn loginctl(arguments: &[&str]) -> Option<Ran> {
    let mut child = Command::new("loginctl")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let reader = child.stdout.take().and_then(|pipe| {
        std::thread::Builder::new()
            .name("loginctl answer".to_owned())
            .spawn(move || {
                let mut pipe = pipe;
                let mut bytes = Vec::new();
                let _ = pipe.by_ref().take(4096).read_to_end(&mut bytes);
                bytes
            })
            .ok()
    });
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
    let printed = reader
        .and_then(|reader| reader.join().ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    Some(Ran {
        ok: status.is_some_and(|status| status.success()),
        printed,
    })
}
