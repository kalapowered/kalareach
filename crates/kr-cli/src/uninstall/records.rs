//! The records that uninstall hands to an existing remover are not trusted blindly. A record names
//! a path or a label, and before a remover acts on it the target is checked to be this account's
//! own of its kind: a login item's or a unit's file in the account's own folder for such files, a
//! shell's startup file inside the home folder, a terminal profile's file inside it too. A record
//! that names anything else is refused with words, and that step stays as it was.

use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::startup::EntryRecord;
use kr_shell_integration::host::terminal_profile::record::{ProfileRecord, Wrote};

use crate::{login_item, service_manager, shell};

/// The folder of this account where a login item's file stands: the launch agents' folder on
/// macOS, the autostart folder elsewhere.
fn login_folder(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/LaunchAgents")
    } else {
        configuration(home).join("autostart")
    }
}

/// The folder of this account where a service definition's file stands.
fn unit_folder(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/LaunchAgents")
    } else {
        configuration(home).join("systemd/user")
    }
}

/// The account's configuration folder: `XDG_CONFIG_HOME` where it is an absolute path, and
/// `.config` in the home folder otherwise.
fn configuration(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
}

/// What a record that names a path outside this account's own is told.
fn outside(path: &Path, what: &'static str, folder: &Path) -> Shown {
    shown!(
        "the record of {} names {}, which is not in {}, so it is left as it is",
        what,
        Shown::root(path),
        Shown::root(folder)
    )
}

/// Checks the login item's record: its file stands in the account's own folder for such files.
///
/// # Errors
///
/// Returns the words that say the record is refused. A record that is missing or cannot be read is
/// left to the remover, which says so in its own words.
pub(super) fn login_item(paths: &HostPaths, home: &Path) -> Result<(), Shown> {
    let Ok(Some(id)) = paths.recorded_environment_id() else {
        return Ok(());
    };
    let file = paths
        .environment(id)
        .state_dir()
        .join(login_item::RECORD_FILE);
    let Ok(bytes) = std::fs::read(&file) else {
        return Ok(());
    };
    let Ok(record) = serde_json::from_slice::<Item>(&bytes) else {
        return Ok(());
    };
    let folder = login_folder(home);
    if record.path.parent() == Some(folder.as_path()) {
        Ok(())
    } else {
        Err(outside(&record.path, "the login item", &folder))
    }
}

/// What the check reads of the login item's record: the file that the item is. The remover reads
/// the rest of the record whole.
#[derive(serde::Deserialize)]
struct Item {
    /// The item's file.
    path: PathBuf,
}

/// Checks the service definition's record: its label is this environment's, and its file is the
/// one that label names in the account's own folder for such files.
///
/// # Errors
///
/// Returns the words that say the record is refused.
pub(super) fn service_definition(paths: &HostPaths, home: &Path) -> Result<(), Shown> {
    let Ok(Some(id)) = paths.recorded_environment_id() else {
        return Ok(());
    };
    let environment = paths.environment(id);
    let Ok(Some(record)) = service_manager::Record::read(&environment) else {
        return Ok(());
    };
    let folder = unit_folder(home);
    let extension = if cfg!(target_os = "macos") {
        "plist"
    } else {
        "service"
    };
    let expected = folder.join(format!(
        "{}.{extension}",
        service_manager::label(&environment)
    ));
    if record.label == service_manager::label(&environment) && record.path == expected {
        Ok(())
    } else {
        Err(outside(&record.path, "the service definition", &folder))
    }
}

/// Checks the shell entries' record: every startup file it names is inside the home folder, which
/// is not `/`.
///
/// # Errors
///
/// Returns the words that say the record is refused.
pub(super) fn shell_entries(paths: &HostPaths, home: &Path) -> Result<(), Shown> {
    let record = EntryRecord::in_state_directory(paths.state_root());
    let Ok(kinds) = shell::shells(None) else {
        return Ok(());
    };
    for kind in kinds {
        for file in record.files(kind).unwrap_or_default() {
            if !(home.parent().is_some() && file.is_absolute() && file.starts_with(home)) {
                return Err(outside(&file, "the shell entries", home));
            }
        }
    }
    Ok(())
}

/// Checks the terminal profiles' record: every file it names is inside the home folder, and every
/// preferences entry names a domain and not a path.
///
/// # Errors
///
/// Returns the words that say the record is refused.
pub(super) fn terminal_profiles(paths: &HostPaths, home: &Path) -> Result<(), Shown> {
    let record = ProfileRecord::in_state_directory(paths.state_root());
    for profile in record.profiles().unwrap_or_default() {
        match &profile.wrote {
            Wrote::File(wrote) => {
                if let Ok(file) = wrote.file()
                    && !(home.parent().is_some() && file.starts_with(home))
                {
                    return Err(outside(&file, "the terminal profiles", home));
                }
            }
            Wrote::Preferences(wrote) => {
                if wrote.domain.contains('/') {
                    return Err(shown!(
                        "the record of the terminal profiles names {}, which is a path and no \
                         preferences domain, so it is left as it is",
                        Shown::root(Path::new(&wrote.domain))
                    ));
                }
            }
            Wrote::Settings(_) => {}
        }
    }
    Ok(())
}
