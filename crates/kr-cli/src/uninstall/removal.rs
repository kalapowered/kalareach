//! What each remover does, in the order `Remover::ORDER` gives, and what is said of each.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::Store;
use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::startup::{EntryRecord, HomeLayout};
use kr_shell_integration::host::terminal_profile::record::ProfileRecord;

use super::{Remover, path_block, purge, refusal, sessions, store};
use crate::cli::{
    LoginItemCommand, TerminalProfileArguments, TerminalProfileCommand, TerminalProfileRemove,
    UninstallArguments,
};
use crate::error::{CliError, Result};
use crate::output::{self, Document, Line};
use crate::report::Completion;
use crate::{host_stop, linger, login_item, service_manager, shell, terminal_profile};

/// How long the offer to turn lingering off waits for an answer.
const OFFER_BOUND: Duration = Duration::from_secs(120);

/// What every remover works from.
struct Host<'a> {
    paths: &'a HostPaths,
    arguments: &'a UninstallArguments,
    json: bool,
    /// The person's home folder.
    home: PathBuf,
    /// The release store of this host, where there is one.
    store: Option<Store>,
}

/// What one remover took out and what it left, said by name.
#[derive(Default)]
pub(super) struct Account {
    removed: Vec<Shown>,
    stays: Vec<Shown>,
    notes: Vec<Line>,
    /// Whether something was refused or could not be done, so that the command ends as a failure.
    pub(super) problem: bool,
    /// Whether the state and runtime folders were deleted on the typed word.
    pub(super) purged: bool,
}

/// What the steps before the one that runs have come to.
#[derive(Clone, Copy, Default)]
struct Progress {
    /// Whether an earlier step left something as it was.
    left: bool,
    /// Whether the state and runtime folders were deleted.
    purged: bool,
}

impl Account {
    /// Says what the remover did: as lines to a person, or as one document under `--json`.
    pub(super) fn say(&mut self, remover: Remover, json: bool) {
        let notes = std::mem::take(&mut self.notes);
        if json {
            output::document(
                &Document::new()
                    .with("step", remover.name())
                    .with("removed", self.removed.clone())
                    .with("stays", self.stays.clone())
                    .with("notes", notes),
            );
            return;
        }
        for removed in &self.removed {
            output::say(&shown!("Removed ({}): {}", remover.name(), removed.clone()));
        }
        output::lines(&notes);
        for stays in &self.stays {
            output::say(&shown!("Stays ({}): {}", remover.name(), stays.clone()));
        }
    }

    pub(super) fn removed(&mut self, what: Shown) {
        self.removed.push(what);
    }

    pub(super) fn stays(&mut self, what: Shown) {
        self.stays.push(what);
    }

    pub(super) fn refused(&mut self, what: Shown) {
        self.problem = true;
        self.stays.push(what);
    }
}

/// The store this process belongs to, or the host's own where this process is a build outside any.
fn this_store() -> Option<Store> {
    let own = kr_ipc::install::this_process()
        .ok()
        .and_then(kr_ipc::install::Running::store)
        .cloned();
    own.or_else(|| Store::default_root().map(Store::at).filter(Store::is_store))
}

/// Whether this process runs as root.
fn running_as_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Removes what this host added, in the order of [`Remover::ORDER`].
pub(super) async fn remove_host(
    paths: &HostPaths,
    arguments: &UninstallArguments,
    json: bool,
) -> Result<Completion> {
    // Before anything is read, looked for or removed.
    if let Some(why) = refusal(running_as_root()) {
        return Err(CliError::Usage(why));
    }
    // The copy of this program that removes the store reads nothing else and starts nothing.
    if let Some(root) = &arguments.finish_store {
        let mut account = Account::default();
        store::finish(root, &mut account)?;
        account.say(Remover::Store, json);
        // The first run hands `--purge` over only where it deleted the folders.
        say_what_stays(paths, arguments, arguments.purge, false);
        return Ok(if account.problem || arguments.finish_left {
            Completion::Reported(CliError::Other(Shown::said(
                "uninstall left some things as they were, and said which",
            )))
        } else {
            Completion::Done
        });
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| {
            CliError::Usage(Shown::said(
                "uninstall cannot find your home folder: HOME is not set to an absolute path",
            ))
        })?;
    let host = Host {
        paths,
        arguments,
        json,
        home,
        store: this_store(),
    };
    // The sessions are read first, and an inventory that cannot be read stops everything.
    let lives = sessions::live(host.paths, host.store.as_ref()).await?;
    if !arguments.yes {
        show_plan(&host, &lives);
        return Ok(Completion::Done);
    }
    let found = found(&host);
    let mut progress = Progress::default();
    for remover in Remover::ORDER {
        let mut account = Account::default();
        if let Some(completion) = take_out(remover, &host, &lives, progress, &mut account).await? {
            return Ok(completion);
        }
        account.say(remover, json);
        progress.left |= account.problem;
        progress.purged |= account.purged;
    }
    say_what_stays(
        paths,
        arguments,
        progress.purged,
        found.is_empty() && lives.is_empty(),
    );
    if progress.left {
        return Ok(Completion::Reported(CliError::Other(Shown::said(
            "uninstall left some things as they were, and said which",
        ))));
    }
    Ok(Completion::Done)
}

/// Does what one remover does. Where it returns a completion, the command ends with it.
async fn take_out(
    remover: Remover,
    host: &Host<'_>,
    lives: &[sessions::Live],
    progress: Progress,
    account: &mut Account,
) -> Result<Option<Completion>> {
    match remover {
        Remover::Sessions => {
            if lives.is_empty() {
                return Ok(None);
            }
            if !host.arguments.end_sessions {
                let mut said = sessions::said(lives);
                said.push(Shown::said(
                    "Nothing was removed. Close them, or run this again with --end-sessions.",
                ));
                return Err(CliError::Usage(join(&said)));
            }
            sessions::end(host.paths, host.store.as_ref(), lives).await?;
            account.removed(Shown::said("the live sessions are closed"));
        }
        Remover::LoginItem => {
            return Ok(stopped(login_item::run(
                host.paths,
                &LoginItemCommand::Remove,
                host.json,
            )?));
        }
        Remover::ServiceDefinition => service_definition(host, account)?,
        Remover::Lingering => lingering(host, account)?,
        Remover::Daemon => {
            if let Some(completion) = stopped(host_stop::run(host.paths, host.json).await?) {
                return Ok(Some(completion));
            }
            // What the stop leaves to read: no session of any environment of this store is live.
            let lives = sessions::live(host.paths, host.store.as_ref()).await?;
            if !lives.is_empty() {
                return Err(CliError::Other(shown!(
                    "the control daemon is stopped, and sessions still run, so nothing more was \
                     removed: {}",
                    join(&sessions::said(&lives))
                )));
            }
            account.removed(Shown::said(
                "no control daemon runs, and no session of this store is live",
            ));
        }
        Remover::ShellEntry => shell_entry(host, account)?,
        Remover::PathBlock => {
            for taken in path_block::take_out(host.paths.state_root(), &host.home) {
                match taken {
                    path_block::Taken::Nothing => {}
                    path_block::Taken::Out(file) => {
                        account.removed(shown!("the search path block in {}", Shown::root(&file)));
                    }
                    path_block::Taken::Stays(file, why) => {
                        account.refused(shown!("{}: {}", Shown::root(&file), why));
                    }
                }
            }
        }
        Remover::TerminalProfile => {
            let arguments = TerminalProfileArguments {
                command: TerminalProfileCommand::Remove(TerminalProfileRemove {
                    terminal: None,
                    dry_run: false,
                }),
            };
            match terminal_profile::run(host.paths, &arguments, host.json) {
                Ok(Completion::Done) => {}
                Ok(_) => account.refused(Shown::said(
                    "a terminal profile could not be taken out, as said above",
                )),
                Err(error) => account.refused(shown!(
                    "the terminal profiles could not be looked at: {}",
                    kr_client::Said::said(&error)
                )),
            }
        }
        Remover::StateFolders => {
            if host.arguments.purge {
                purge_folders(host, account)?;
            }
        }
        Remover::Store => {
            let Some(store) = &host.store else {
                return Ok(None);
            };
            let installed = kr_ipc::install::this_process()
                .ok()
                .and_then(kr_ipc::install::Running::store)
                .is_some();
            if installed {
                // This program holds its own release, so it is replaced by a copy outside the
                // store, which removes the store and says the rest. This returns only on failure.
                return Err(store::replace_with_a_copy(
                    store,
                    progress.left,
                    progress.purged,
                ));
            }
            store::remove_store(store, account)?;
        }
    }
    Ok(None)
}

/// A completion that ends the command, or nothing where the step was done.
fn stopped(completion: Completion) -> Option<Completion> {
    match completion {
        Completion::Done => None,
        other => Some(other),
    }
}

/// One text from several sentences.
fn join(said: &[Shown]) -> Shown {
    let mut words = said.iter();
    let Some(first) = words.next() else {
        return Shown::said("nothing");
    };
    words.fold(first.clone(), |text, next| {
        shown!("{} {}", text, next.clone())
    })
}

/// Takes the service definition and its boot start out by the service record.
fn service_definition(host: &Host<'_>, account: &mut Account) -> Result<()> {
    let Some(id) = host.paths.recorded_environment_id()? else {
        return Ok(());
    };
    let environment = host.paths.environment(id);
    if !environment.state_dir().is_dir() {
        return Ok(());
    }
    let held = service_manager::lock(&environment)?;
    let removal = service_manager::remove(&environment, &held)?;
    for file in &removal.removed {
        account.removed(shown!("{}", Shown::root(file)));
    }
    for (file, why) in removal.left {
        account.stays(shown!("{}: {}", Shown::root(&file), why));
    }
    account.notes = removal.notes;
    Ok(())
}

/// Offers to turn lingering off, only where setup's record says that setup turned it on.
fn lingering(host: &Host<'_>, account: &mut Account) -> Result<()> {
    if !linger::recorded(host.paths, linger::account_number()) {
        return Ok(());
    }
    let question = Shown::said(
        "Setup turned lingering on for your account, so the daemon could start at boot. Turn it \
         off now?",
    );
    if answered_yes(&question) {
        let change = linger::disable(host.paths, rustix::process::getuid().as_raw())?;
        account.removed(shown!("lingering is {}", change.setting.word()));
    } else {
        account.stays(Shown::said(
            "lingering stays on. To turn it off later, run: kr host linger --disable",
        ));
    }
    Ok(())
}

/// Asks one question and waits for one line, for at most [`OFFER_BOUND`]. No answer is no.
fn answered_yes(question: &Shown) -> bool {
    output::say(&shown!("{} [y/N]", question.clone()));
    matches!(
        typed()
            .as_deref()
            .map(|line| line.trim().to_ascii_lowercase())
            .as_deref(),
        Some("y" | "yes")
    )
}

/// Waits for one line on standard input, for at most [`OFFER_BOUND`]. No line is none.
fn typed() -> Option<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        // A closed receiver means the wait ended first, and nobody needs the line.
        let _ = sender.send(read.ok().map(|_| line));
    });
    receiver.recv_timeout(OFFER_BOUND).ok().flatten()
}

/// Lists the folders that `--purge` deletes, says what it leaves in the system's key store, and
/// deletes the folders only when the person types the word.
fn purge_folders(host: &Host<'_>, account: &mut Account) -> Result<()> {
    let environments = sessions::environments(host.paths, host.store.as_ref())?;
    let folders = purge::listed(&environments);
    for line in purge::offer(&folders) {
        output::say(&line);
    }
    if folders.is_empty() {
        return Ok(());
    }
    output::say(&shown!(
        "Type the word {} to delete these folders. Anything else keeps them:",
        purge::WORD
    ));
    let typed = typed();
    if typed.as_deref().map(str::trim) != Some(purge::WORD) {
        account.stays(Shown::said(
            "the word was not typed, so no folder was deleted",
        ));
        return Ok(());
    }
    purge::delete(&folders, account);
    Ok(())
}

/// Takes the shell entries out by the record that `kr shell install` keeps.
fn shell_entry(host: &Host<'_>, account: &mut Account) -> Result<()> {
    let packages = shell::packages();
    let layout = packages
        .as_ref()
        .ok()
        .and_then(|packages| {
            packages
                .get(kr_shell_integration::contract::qualification::ShellKind::PowerShell)
                .map(kr_shell_integration::host::startup::PowerShell::of_package)
        })
        .map_or_else(HomeLayout::from_environment, |powershell| {
            HomeLayout::from_environment().launching(powershell)
        });
    let record = EntryRecord::in_state_directory(host.paths.state_root());
    let reports = shell::shells(None)?
        .into_iter()
        .map(|kind| shell::remove(kind, &layout, &record, host.paths, false))
        .collect::<Result<Vec<_>>>()?;
    for report in &reports {
        for entry in &report.entries {
            match &entry.change {
                Some(_) => account.removed(shown!("the entry in {}", Shown::root(&entry.file))),
                None => account.stays(shown!(
                    "{}: {}",
                    Shown::root(&entry.file),
                    Shown::said(entry.reason)
                )),
            }
        }
    }
    Ok(())
}

/// What each remover would take out, by the records that name it. A remover with nothing in the
/// list has nothing recorded.
fn found(host: &Host<'_>) -> Vec<(Remover, Shown)> {
    let mut found = Vec::new();
    let state = host.paths.state_root();
    let in_environment = |name: &str| {
        host.paths
            .recorded_environment_id()
            .ok()
            .flatten()
            .map(|id| host.paths.environment(id).state_dir().join(name))
            .filter(|file| file.exists())
    };
    if let Some(file) = in_environment(login_item::RECORD_FILE) {
        found.push((
            Remover::LoginItem,
            shown!("the login item that {} records", Shown::root(&file)),
        ));
    }
    if let Some(file) = in_environment(service_manager::RECORD_FILE) {
        found.push((
            Remover::ServiceDefinition,
            shown!("the service definition that {} records", Shown::root(&file)),
        ));
    }
    if linger::recorded(host.paths, linger::account_number()) {
        found.push((
            Remover::Lingering,
            Shown::said("lingering, which setup turned on (offered, never taken without a yes)"),
        ));
    }
    let entries = EntryRecord::in_state_directory(state);
    if entries.path().exists() {
        found.push((
            Remover::ShellEntry,
            shown!(
                "the shell entries that {} records",
                Shown::root(entries.path())
            ),
        ));
    }
    match path_block::look(state, &host.home) {
        path_block::Look::NoRecord => {}
        path_block::Look::UnreadableRecord => found.push((
            Remover::PathBlock,
            Shown::said("the search path block (setup's record cannot be read)"),
        )),
        path_block::Look::Files(files) => {
            for (file, held) in files {
                if !matches!(held, path_block::Held::Nothing) {
                    found.push((
                        Remover::PathBlock,
                        shown!("the search path block in {}", Shown::root(&file)),
                    ));
                }
            }
        }
    }
    let profiles = ProfileRecord::in_state_directory(state);
    if profiles.path().exists() {
        found.push((
            Remover::TerminalProfile,
            shown!(
                "the terminal profiles that {} records",
                Shown::root(profiles.path())
            ),
        ));
    }
    if let Some(store) = &host.store {
        found.push((
            Remover::Store,
            shown!("the release store {}", Shown::root(store.root())),
        ));
    }
    found
}

/// Shows what uninstall would do, and changes nothing.
fn show_plan(host: &Host<'_>, lives: &[sessions::Live]) {
    let found = found(host);
    let mut lines: Vec<Shown> = Vec::new();
    for remover in Remover::ORDER {
        let line = match remover {
            Remover::Sessions if lives.is_empty() => {
                shown!("{}: none is live", remover.name())
            }
            Remover::Sessions => shown!(
                "{}: {}; {}",
                remover.name(),
                join(&sessions::said(lives)),
                if host.arguments.end_sessions {
                    "they would be closed"
                } else {
                    "uninstall would stop here unless you give --end-sessions"
                }
            ),
            Remover::Daemon => shown!(
                "{}: it would be stopped, and no session of this store may still run",
                remover.name()
            ),
            Remover::StateFolders if host.arguments.purge => shown!(
                "{}: {}",
                remover.name(),
                join(&purge::offer(
                    &sessions::environments(host.paths, host.store.as_ref())
                        .map(|environments| purge::listed(&environments))
                        .unwrap_or_default()
                ))
            ),
            Remover::StateFolders => shown!(
                "{}: they stay, and so does your data in them; give --purge to delete them",
                remover.name()
            ),
            other => match found.iter().find(|(named, _)| *named == other) {
                Some((_, what)) => shown!("{}: {}", remover.name(), what.clone()),
                None => shown!("{}: nothing is recorded", remover.name()),
            },
        };
        lines.push(line);
    }
    if host.json {
        output::document(&Document::new().with("plan", lines).with("changed", false));
        return;
    }
    output::say(&Shown::said(
        "This is the plan. Nothing has changed. Run the command again with --yes to carry it out.",
    ));
    for (number, line) in lines.into_iter().enumerate() {
        output::say(&shown!("{}. {}", number + 1, line));
    }
    say_what_stays(host.paths, host.arguments, false, false);
}

/// Says where the person's data stays, and that nothing was left to remove where that is so. Where
/// the state folders were deleted, says that instead, and what stays in the system's key store.
fn say_what_stays(
    paths: &HostPaths,
    arguments: &UninstallArguments,
    purged: bool,
    nothing_left: bool,
) {
    if nothing_left && arguments.yes {
        output::say(&Shown::said(
            "Nothing of KalaReach's is left to remove: the second run finds nothing to do.",
        ));
    }
    if purged {
        output::say(&Shown::said(
            "The state and runtime folders listed above were deleted.",
        ));
        for line in purge::key_store() {
            output::say(&line);
        }
        return;
    }
    output::say(&shown!(
        "Your data stays in {} (pairings, keys and records of your sessions). Run this with \
         --purge to delete it.",
        Shown::root(paths.state_root())
    ));
}
