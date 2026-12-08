//! Admitting the release a package manager put on this host.
//!
//! A package manager unpacks the signed release under a prefix of its own and puts that release's
//! `kr` on the search path. That `kr` is outside the store of releases, and a store keeps every
//! release a live worker runs from, so the prefix is never what the host runs from: the first
//! command of such a `kr` admits its release into the store, and then the command runs as the
//! store's own copy.
//!
//! * With no release in the store, the release is installed as `kr host install` installs one.
//! * With another release current, and this one newer and not kept yet, the release is packed as a
//!   release archive and handed to the current release's `kr` as an update
//!   (`kr host update --archive <archive>`), which checks it against the update channel's root,
//!   hands the daemons over and switches, or waits for a live worker as any update does. The
//!   current release may be one that knows nothing of package managers, so what it is offered is
//!   what every release takes of an update. A wait is not a failure: the command goes on with the
//!   release still current, and the release the update left staged is offered again at the next
//!   command. An update that fails after it staged the release is refused once, and the release is
//!   not offered again.
//! * A release that is the current one, one the store already keeps, and one no newer than the
//!   current is not put in the store again, and the command goes on with the release that is
//!   current. A release kept after a rollback is not switched back to by running its `kr`.
//!
//! A release that carries no update channel root is refused, so that a package manager's release is
//! always checked against the keys it names: the first installation by hand is the one that takes a
//! release with none. A release that cannot be checked is refused, with the reason, and the command
//! does not run. Two first commands at once serialise on the store's own locks: the one that does
//! not take them goes on with the release that is current.
//!
//! The store names the package manager in a file of its own, which only records who admitted the
//! releases.
//!
//! A `kr` of a store, a build outside any package manager's prefix and the commands that read
//! nothing of the host (`--help`, `--version`, a mistake in the arguments) do none of this. Nor do
//! the commands a person reaches for when the release in the prefix is the trouble (`kr host
//! rollback`, `kr host versions` and `kr doctor`): they run as the store's copy of the release that
//! is current ([`run_as_current`]). A refusal names that copy, which takes every command. The
//! automatic update (`kr host update --automatic`) and the policy command (`--policy`) run the same
//! way: they read the host's policy before they change anything, and admitting the release in the
//! prefix first would switch the host to it whatever the policy says.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::{CurrentRelease, Program, Running, Store};
use kr_protocol::update::ReleaseName;

use super::{install, release, said};
use crate::error::{CliError, Result};

/// How long a first command waits for another first command to finish installing.
const INSTALL_WAIT: Duration = Duration::from_secs(60);

/// The release this `kr` is part of when it is a package manager's, and which manager.
///
/// `None` for a `kr` of a store and for one outside a store that no package manager put there. A
/// `kr` in a package manager's prefix is one whether or not its release is whole: a prefix that has
/// lost its manifest is refused by [`admit`], and is never taken for a build of this checkout.
#[must_use]
pub fn unadmitted() -> Option<(PathBuf, &'static str)> {
    let Ok(Running::Loose { directory }) = kr_ipc::install::this_process() else {
        return None;
    };
    let tree = directory.parent()?;
    Some((tree.to_path_buf(), installer_of(tree)?))
}

/// The package manager whose prefix `tree` is in: the release's directory under the package's own
/// name in the directory that manager keeps releases in.
pub(crate) fn installer_of(tree: &Path) -> Option<&'static str> {
    let parts: Vec<_> = tree
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    parts.windows(2).find_map(|pair| match pair {
        [Some("Cellar" | "Caskroom"), Some("kalareach")] => Some("homebrew"),
        _ => None,
    })
}

/// Runs this command again as the store's `kr` without admitting the release in the prefix: for
/// the commands that recover from a release the current one refuses, and for the ones that read the
/// host's policy before any release is switched to. It returns when the store has no current
/// release, and the command then runs as this `kr`.
///
/// # Errors
///
/// Returns the failure to start the store's `kr`.
pub fn run_as_current() -> Result<()> {
    let Some(store) = Store::default_root().map(Store::at) else {
        return Ok(());
    };
    if store.current().ok().flatten().is_none() {
        return Ok(());
    }
    Err(start_stores_kr(&store))
}

/// The release `current` names, read once and held. Its `kr` has no link in its path, so the start
/// that follows walks nothing a switch replaces and runs the release that was read, and the release
/// stays on disk until that `kr` holds it itself, though updates collect releases meanwhile.
fn current_release(store: &Store) -> std::result::Result<CurrentRelease, Shown> {
    match store.hold_current() {
        Ok(Some(current)) => Ok(current),
        Ok(None) => Err(shown!(
            "the store at {} names no current release",
            Shown::root(store.root())
        )),
        Err(error) => Err(said(&error)),
    }
}

/// Starts the store's `kr` on this command's arguments, in place of this process. It returns only
/// the failure to do so.
fn start_stores_kr(store: &Store) -> CliError {
    let current = match current_release(store) {
        Ok(current) => current,
        Err(why) => {
            return CliError::Other(shown!(
                "the release this host keeps could not be started: {}",
                why
            ));
        }
    };
    // A line that standard error refused before this point (a notice that this release is not
    // offered as an update, or the reason an update waits) is lost: the program that replaces this
    // process knows nothing of it, and the command goes on in that program, as it does after any
    // line that standard error refuses.
    let mut command = std::process::Command::new(current.program(Program::Kr));
    // The words the parser took at the start of this run, held since then: the streams and the
    // terminal are not asked again, so a bare `kr` that a person put into the background while the
    // release was admitted still reaches a release older than the rule that reads `kr` alone at a
    // terminal as `kr new` with the word that release needs.
    let words = match crate::cli::words_of_this_run() {
        Ok(words) => words,
        Err(sentence) => return CliError::Usage(Shown::said(sentence)),
    };
    command.args(words.into_iter().skip(1));
    // The program starts already holding the release.
    let error = current.into_hold().exec(&mut command);
    CliError::Other(shown!(
        "the release this host keeps could not be started: {}",
        Shown::io(&error)
    ))
}

/// Admits the release in `tree`, and then runs this command again as the store's `kr`.
///
/// # Errors
///
/// Returns the reason the release was refused or could not be made current, and the failure to
/// start the store's `kr` if that is what went wrong. A refusal names the store's own `kr`, which
/// runs the release that is current. It returns nothing otherwise, since the command then runs as
/// another program.
pub async fn admit(tree: &Path, installer: &str) -> Result<Infallible> {
    let root = Store::default_root().ok_or_else(|| {
        CliError::HostUnavailable(Shown::said(
            "this user's store of releases has no place on this system",
        ))
    })?;
    let store = Store::at(root);
    admit_to(&store, tree, installer)
        .await
        .map_err(|error| naming_the_stores_kr(error, &store))?;
    Err(start_stores_kr(&store))
}

/// Adds to a refusal where the way out is: the store's own `kr`, which runs the release that is
/// current and takes every command, `kr host rollback` among them. A store with no release current
/// has no such `kr`, and the refusal stands as it is.
fn naming_the_stores_kr(error: CliError, store: &Store) -> CliError {
    match error {
        CliError::Other(why) if store.current().ok().flatten().is_some() => {
            CliError::Other(shown!(
                "{}; the store's own kr, {}, runs the release that is current",
                why,
                Shown::root(&store.stable(Program::Kr))
            ))
        }
        other => other,
    }
}

/// Puts the release in `tree` where the command can run as the store's copy of it, or says why not.
async fn admit_to(store: &Store, tree: &Path, installer: &str) -> Result<()> {
    let document = release::manifest_document(tree)?;
    let manifest = release::read_manifest(&document)?;
    if release::ChannelRoot::read(tree)?.is_none() {
        return Err(CliError::Other(shown!(
            "the release at {} carries no update channel root, so it cannot be checked, and this \
             command did not run",
            Shown::root(tree)
        )));
    }

    let deadline = Instant::now() + INSTALL_WAIT;
    loop {
        let current = store
            .current()
            .map_err(|error| CliError::Other(said(&error)))?;
        match current {
            Some(current) if current == manifest.release => {
                // The store's own copy runs, so what the prefix holds changes nothing, but the
                // manager takes ownership only of the release it put there: the same manifest,
                // byte for byte.
                let kept = release::manifest_document(&store.release_directory(&current))?;
                if kept != document {
                    return Err(CliError::Other(shown!(
                        "the release at {} has the name of the one in this host's store and is not \
                         it, and this command did not run",
                        Shown::root(tree)
                    )));
                }
                super::write_installer(store, installer)?;
                break;
            }
            Some(current) => {
                if let Some(why) = not_to_admit(store, &current, &manifest) {
                    crate::report::say(&shown!(
                        "kr: {}; this command runs as the release that is current",
                        why
                    ));
                    break;
                }
                hand_to_current(store, tree, &manifest.release, installer)?;
                break;
            }
            None => match install(Some(tree), None, Some(installer)).await {
                Ok(_) => break,
                // Another first command holds the store, or finished installing between the look
                // and the lock: look again.
                Err(CliError::UpdateDeferred(_) | CliError::Usage(_))
                    if Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(error) => return Err(error),
            },
        }
    }

    Ok(())
}

/// Why `release` is not offered to the current release as an update, when it is not: the store
/// keeps it already and no update left it staged, or it is no newer than the current release.
fn not_to_admit(
    store: &Store,
    current: &ReleaseName,
    release: &kr_protocol::update::ReleaseManifest,
) -> Option<Shown> {
    if store.release_directory(&release.release).exists() {
        // An update that waited leaves its release in the store, staged for the next attempt, which
        // is this one; a release kept after a rollback is not staged.
        let staged = super::Record::read(store)
            .is_ok_and(|record| record.staged.as_ref() == Some(&release.release));
        if !staged {
            return Some(shown!(
                "release {} is in this host's store already",
                crate::shown::release(&release.release)
            ));
        }
    }
    let newer = release::manifest_document(&store.release_directory(current))
        .and_then(|document| release::read_manifest(&document))
        .map(|held| release.sequence.get() > held.sequence.get());
    match newer {
        Ok(true) => None,
        Ok(false) => Some(shown!(
            "release {} is no newer than release {}, which this host runs",
            crate::shown::release(&release.release),
            crate::shown::release(current)
        )),
        // A current release whose manifest cannot be read is for the update to refuse by name.
        Err(_) => None,
    }
}

/// Offers `tree` to the current release's `kr` as an update.
///
/// The tree is packed as the release archive that update takes, in a directory of the store's
/// staging place that only this user reads, and the package manager is named once the release is
/// current. An update that waits (exit 9) leaves the current release in place and is not a failure.
/// A current `kr` that cannot start its security library (exit 69) made no update either: the
/// offer ends as a wait does, and the command goes on as that `kr`, which says why.
/// An update that fails is a refusal, and is not offered again. The current `kr` says why on
/// standard error; a reason that stream refuses is lost, and a current release of this version or
/// a later one still ends a wait with 9. What it prints to standard output is its report of the
/// update, which the command that follows must not be preceded by. It reads nothing from standard
/// input, which belongs to the command that follows.
fn hand_to_current(
    store: &Store,
    tree: &Path,
    release: &kr_protocol::update::ReleaseName,
    installer: &str,
) -> Result<()> {
    let staging = store.staging().join(kr_ipc::new_uuid().to_string());
    let handed = pack_and_hand(store, tree, release, &staging);
    let _ = std::fs::remove_dir_all(&staging);
    let status = handed?;
    match status.code() {
        Some(0 | 9 | 69) => {}
        // Another command's update may have switched to this release between the look and the
        // lock, which the current release's own refusal then reads as no update to make.
        _ if store.current().ok().flatten().as_ref() == Some(release) => {}
        code => {
            if code.is_some() {
                stop_offering(store, release);
            }
            return Err(CliError::Other(shown!(
                "the release at {} was not admitted to this host's store, and this command did not \
                 run",
                Shown::root(tree)
            )));
        }
    }
    // The store names the package manager once this release is current.
    if store.current().ok().flatten().as_ref() == Some(release) {
        super::write_installer(store, installer)?;
    }
    Ok(())
}

/// Stops offering `release` at each command after an update failed once it had staged it: the
/// failure is refused to the person, and what asked for another offer, the mark that an update
/// waits for it, comes off. An update that is still under way keeps the mark, as does one that
/// another command holds.
fn stop_offering(store: &Store, release: &ReleaseName) {
    let Ok(Some(_update)) = store.try_lock_update() else {
        return;
    };
    let Ok(mut record) = super::Record::read(store) else {
        return;
    };
    if record.update.is_none() && record.staged.as_ref() == Some(release) {
        record.staged = None;
        // A record that cannot be written leaves the mark, and the next command offers again.
        let _ = record.write(store);
    }
}

/// Packs `tree` into `staging` and runs the current release's `kr` on the archive.
fn pack_and_hand(
    store: &Store,
    tree: &Path,
    release: &kr_protocol::update::ReleaseName,
    staging: &Path,
) -> Result<std::process::ExitStatus> {
    kr_ipc::paths::create_private_tree(store.root(), staging)?;
    let top = format!("kalareach-{}-{release}", release::this_target());
    let archive = staging.join(format!("{top}.tar.gz"));
    release::pack_tree(tree, &top, &archive)?;
    // Held until the update has ended, which is longer than the start needs: the update's own `kr`
    // holds the release from its first moment.
    let current = current_release(store).map_err(|why| {
        CliError::Other(shown!(
            "the current release's kr could not be started to take in the release at {}: {}",
            Shown::root(tree),
            why
        ))
    })?;
    std::process::Command::new(current.program(Program::Kr))
        .args(["host", "update", "--archive"])
        .arg(&archive)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|error| {
            CliError::Other(shown!(
                "the current release's kr could not be started to take in the release at {}: {}",
                Shown::root(tree),
                Shown::io(&error)
            ))
        })
}
