//! `--purge`: the state and runtime folders of the environments this host serves, listed by exact
//! path and deleted only when the person types the word.
//!
//! Only these folders go, and the keys the host keeps in a folder of its own with them. Items in
//! the system's key store are not touched: there is no call that lists them, so the command says
//! that some may remain, under which service name, and how a person finds them.

use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::verify::CONTROLLER_SECRET_SERVICE;
use kr_protocol::ids::EnvironmentId;

use super::removal::Account;

/// The word that a person types to have the listed folders deleted.
pub(super) const WORD: &str = "purge";

/// Whether `folder` is a folder of its own, and no link, that lies inside `root` once every link
/// on the way is followed.
fn inside(folder: &Path, root: &Path) -> bool {
    let a_folder = std::fs::symlink_metadata(folder).is_ok_and(|about| about.file_type().is_dir());
    let (Ok(real_folder), Ok(real_root)) =
        (std::fs::canonicalize(folder), std::fs::canonicalize(root))
    else {
        return false;
    };
    a_folder && real_folder != real_root && real_folder.starts_with(&real_root)
}

/// The folders that `--purge` deletes: the state folder and the runtime folder of each
/// environment, where each stands inside its own root. Anything else is not listed.
pub(super) fn listed(environments: &[(EnvironmentId, EnvironmentPaths)]) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    for (_, environment) in environments {
        for (folder, root) in [
            (environment.state_dir(), environment.state_root()),
            (environment.runtime_dir(), environment.runtime_root()),
        ] {
            if inside(folder, root) && !folders.iter().any(|known| known == folder) {
                folders.push(folder.to_path_buf());
            }
        }
    }
    folders
}

/// What a person is told about the key store: that some key items of this host may remain in it,
/// under which service name, and how to find and delete them. No item's name or value is shown.
pub(super) fn key_store() -> Vec<Shown> {
    let service = Shown::said(CONTROLLER_SECRET_SERVICE);
    vec![
        shown!(
            "Key items of this host may remain in the system's key store under the service name \
             {}. --purge does not touch the key store.",
            service.clone()
        ),
        shown!(
            "On macOS, open Keychain Access, search for {} and delete the items under that name.",
            service.clone()
        ),
        shown!(
            "On Linux, open your keyring application (for example Passwords and Keys), search \
             for {} and delete the items under that name.",
            service
        ),
    ]
}

/// What is said before the typed word: each folder by its exact path, and the key store.
pub(super) fn offer(folders: &[PathBuf]) -> Vec<Shown> {
    let mut lines = Vec::new();
    if folders.is_empty() {
        lines.push(Shown::said(
            "No state or runtime folder of this host was found, so --purge has no folder to delete.",
        ));
    } else {
        lines.push(Shown::said(
            "--purge deletes these folders and everything in them (pairings, keys kept in a folder \
             and records of your sessions):",
        ));
        for folder in folders {
            lines.push(shown!("  {}", Shown::root(folder)));
        }
    }
    lines.extend(key_store());
    lines
}

/// Deletes each listed folder that is still a folder of its own, and says what went and what
/// stayed. A folder that is already gone counts as deleted.
pub(super) fn delete(folders: &[PathBuf], account: &mut Account) {
    let mut any = false;
    for folder in folders {
        if !std::fs::symlink_metadata(folder).is_ok_and(|about| about.file_type().is_dir()) {
            account.refused(shown!(
                "{} is no longer a folder of its own, so it is left as it is",
                Shown::root(folder)
            ));
            continue;
        }
        match std::fs::remove_dir_all(folder) {
            Ok(()) => {
                any = true;
                account.removed(shown!("{}", Shown::root(folder)));
            }
            Err(error) => account.refused(shown!("{}: {}", Shown::root(folder), Shown::io(&error))),
        }
    }
    account.purged = any;
}
