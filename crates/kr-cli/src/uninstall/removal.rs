//! What each remover does, in the order `Remover::ORDER` gives, and what is said of each.

use std::io::{BufRead as _, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::Store;
use kr_ipc::paths::HostPaths;
use kr_protocol::skill::{AgentTarget, AgentToolsParams};
use kr_shell_integration::host::startup::{EntryRecord, HomeLayout};
use kr_shell_integration::host::terminal_profile::record::ProfileRecord;

use super::sessions::{Live, Others};
use super::{Remover, path_block, records, remains, sessions};
use crate::cli::{
    LoginItemCommand, TerminalProfileArguments, TerminalProfileCommand, TerminalProfileRemove,
    UninstallArguments,
};
use crate::error::{CliError, Result};
use crate::output::{self, Document, Line};
use crate::report::Completion;
use crate::{host_stop, linger, login_item, service_manager, shell, skill, terminal_profile};

/// How long the offer to turn lingering off waits for an answer.
const OFFER_BOUND: Duration = Duration::from_secs(120);

/// What every remover works from.
struct Host<'a> {
    paths: &'a HostPaths,
    arguments: &'a UninstallArguments,
    json: bool,
    /// The person's home folder.
    home: PathBuf,
    /// The folder this `kr` runs from, which the search path block names, where it can be found.
    kr_directory: Option<PathBuf>,
    /// The release store of this host, where there is one.
    store: Option<Store>,
    /// The other environments that the store records, which uninstall leaves alone.
    others: Others,
}

/// What one remover took out and what it left, said by name.
#[derive(Default)]
struct Account {
    removed: Vec<Shown>,
    stays: Vec<Shown>,
    notes: Vec<Line>,
    /// Whether something was refused or could not be done, so that the command ends as a failure.
    problem: bool,
}

/// Whether the run goes on after a step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Go,
    Stop,
}

impl Account {
    /// Says what the remover did, at once: as lines to a person, or as one document under
    /// `--json`.
    fn say(&mut self, remover: Remover, json: bool) {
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

    fn removed(&mut self, what: Shown) {
        self.removed.push(what);
    }

    fn stays(&mut self, what: Shown) {
        self.stays.push(what);
    }

    fn refused(&mut self, what: Shown) {
        self.problem = true;
        self.stays.push(what);
    }

    /// A step that could not be done: what the command said, and the way to do it later.
    fn failed(&mut self, error: &CliError, cure: &'static str) {
        self.refused(shown!("{}. {}", kr_client::Said::said(error), cure));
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

/// Says the command's own last line, and ends the run with a failure where something stays.
fn finish(json: bool, result: &'static str, line: &Shown, failed: bool) -> Completion {
    if json {
        output::document(
            &Document::new()
                .with("step", "end")
                .with("result", result)
                .with("line", line.clone()),
        );
    } else {
        output::say(line);
    }
    if failed {
        Completion::Reported(CliError::Other(Shown::said(
            "uninstall left some things as they were, and said which",
        )))
    } else {
        Completion::Done
    }
}

/// Takes this host's entries out of the system, in the order of [`Remover::ORDER`], and says what
/// stays. It deletes no folder.
pub(super) async fn remove_host(
    paths: &HostPaths,
    arguments: &UninstallArguments,
    json: bool,
) -> Result<Completion> {
    // Root was refused before this, at the start of the program.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && home.parent().is_some())
        .ok_or_else(|| {
            CliError::Usage(Shown::said(
                "uninstall cannot find your home folder: HOME is not set to an absolute path \
                 other than /",
            ))
        })?;
    let store = this_store();
    let kr_directory = kr_ipc::install::this_process()
        .ok()
        .map(crate::setup::stable_directory);
    // What cannot be read stops the command here, before anything is removed.
    let others = sessions::others(paths, store.as_ref())?;
    let live = sessions::live(paths)?;
    let host = Host {
        paths,
        arguments,
        json,
        home,
        kr_directory,
        store,
        others,
    };
    if !arguments.yes {
        show_plan(&host, live.as_ref());
        return Ok(Completion::Done);
    }
    // The stop refuses inside a session: ask that before any step has removed something.
    crate::bind::require_outside_to_end_a_daemon(
        &crate::build_id(),
        "kr host uninstall",
        "No session was ended and nothing was removed.",
    )
    .await?;
    let found = found(&host);
    let mut left = false;
    for (index, remover) in Remover::ORDER.into_iter().enumerate() {
        let mut account = Account::default();
        let flow = take_out(remover, &host, live.as_ref(), &mut account).await;
        account.say(remover, json);
        left |= account.problem;
        if flow == Flow::Stop {
            let line = shown!(
                "Stopped after step {} ({}): nothing after it was done. Run this command again \
                 when the cause is gone: the programs stay, so a second run is always possible.",
                index + 1,
                remover.name()
            );
            return Ok(finish(json, "stopped", &line, true));
        }
    }
    remains::report(
        json,
        &remains::Programs::of(host.store.as_ref(), &host.home),
        &remains::Data::of(paths, &host.others, &host.home),
    );
    let (result, line) = if left {
        (
            "stays",
            Shown::said(
                "Done, with what is marked Stays above left as it was. Nothing was deleted. Run \
                 this command again when you have cured it: the programs stay, so it can always \
                 run again.",
            ),
        )
    } else if found.is_empty() && live.is_none() {
        (
            "done",
            Shown::said(
                "Done: this host had no entries left to remove. Nothing was deleted. This command \
                 can run again at any time.",
            ),
        )
    } else {
        (
            "done",
            Shown::said(
                "Done: this host's entries are removed and its daemon is stopped. Nothing was \
                 deleted. This command can run again at any time.",
            ),
        )
    };
    Ok(finish(json, result, &line, left))
}

/// Does what one remover does. A step that cannot be done is a line that says what stays and how
/// to do it later, and the run goes on with the steps that do not depend on it; where one does,
/// the run stops.
async fn take_out(
    remover: Remover,
    host: &Host<'_>,
    live: Option<&Live>,
    account: &mut Account,
) -> Flow {
    match remover {
        Remover::Sessions => {
            let Some(live) = live else {
                return Flow::Go;
            };
            if !host.arguments.end_sessions {
                account.refused(shown!(
                    "{} Nothing was removed. Close them, or run this again with --end-sessions.",
                    sessions::said(live)
                ));
                return Flow::Stop;
            }
            match sessions::end(host.paths, live).await {
                Ok(()) => account.removed(Shown::said("the live sessions are closed")),
                Err(error) => {
                    account.refused(shown!("{}", kr_client::Said::said(&error)));
                    return Flow::Stop;
                }
            }
        }
        Remover::AgentHooks => {
            if let Err(error) = agent_hooks(host, account).await {
                account.failed(
                    &error,
                    "The agents' hook entries stay. Run this again, or run for each agent that \
                     you connected: kr skill remove --agent <agent> --scope user",
                );
            }
        }
        Remover::LoginItem => match records::login_item(host.paths, &host.home) {
            Err(why) => account.refused(why),
            Ok(()) => match login_item::run(host.paths, &LoginItemCommand::Remove, host.json) {
                Ok(Completion::Done) => {}
                Ok(_) => account.refused(Shown::said(
                    "the login item stays, as said above. Run this again, or run: kr host \
                     login-item remove",
                )),
                Err(error) => account.failed(
                    &error,
                    "The login item stays. Run this again, or run: kr host login-item remove",
                ),
            },
        },
        Remover::ServiceDefinition => match records::service_definition(host.paths, &host.home) {
            Err(why) => account.refused(why),
            Ok(()) => {
                if let Err(error) = service_definition(host, account) {
                    account.failed(
                        &error,
                        "The service definition stays. Run this again when the cause is gone.",
                    );
                }
            }
        },
        Remover::Lingering => {
            if let Err(error) = lingering(host, account) {
                account.failed(
                    &error,
                    "Lingering stays on. To turn it off later, run: kr host linger --disable",
                );
            }
        }
        Remover::Daemon => return stop_daemon(host, account).await,
        Remover::ShellEntry => match records::shell_entries(host.paths, &host.home) {
            Err(why) => account.refused(why),
            Ok(()) => {
                if let Err(error) = shell_entry(host, account) {
                    account.failed(
                        &error,
                        "The shell entry stays. Run this again, or run: kr shell remove",
                    );
                }
            }
        },
        Remover::PathBlock => {
            let taken = path_block::take_out(
                host.paths.state_root(),
                &host.home,
                host.kr_directory.as_deref(),
            );
            for each in taken {
                match each {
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
            if let Err(why) = records::terminal_profiles(host.paths, &host.home) {
                account.refused(why);
                return Flow::Go;
            }
            let arguments = TerminalProfileArguments {
                command: TerminalProfileCommand::Remove(TerminalProfileRemove {
                    terminal: None,
                    dry_run: false,
                }),
            };
            match terminal_profile::run(host.paths, &arguments, host.json) {
                Ok(Completion::Done) => {}
                Ok(_) => account.refused(Shown::said(
                    "a terminal profile could not be taken out, as said above. Run this again \
                     when that terminal program is closed",
                )),
                Err(error) => account.failed(
                    &error,
                    "The terminal profiles stay. Run this again, or run: kr host terminal-profile \
                     remove",
                ),
            }
        }
    }
    Flow::Go
}

/// Stops the control daemon through the stop command, and reads the sessions again: none may run.
async fn stop_daemon(host: &Host<'_>, account: &mut Account) -> Flow {
    match host_stop::run(host.paths, host.json).await {
        Ok(Completion::Done) => {}
        Ok(_) => {
            account.refused(Shown::said(
                "the control daemon could not be stopped, as said above, so nothing more was \
                 removed",
            ));
            return Flow::Stop;
        }
        Err(error) => {
            account.failed(&error, "Nothing more was removed.");
            return Flow::Stop;
        }
    }
    // What the stop leaves to read: no session of this environment is live.
    match sessions::live(host.paths) {
        Ok(None) => account.removed(Shown::said(
            "no control daemon runs, and no session of this environment is live",
        )),
        Ok(Some(live)) => {
            account.refused(shown!(
                "the control daemon is stopped, and sessions still run, so nothing more was \
                 removed: {}",
                sessions::said(&live)
            ));
            return Flow::Stop;
        }
        Err(error) => {
            account.failed(&error, "Nothing more was removed.");
            return Flow::Stop;
        }
    }
    Flow::Go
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
    // Lingering is the person's own setting: it is offered by its own step, and never turned off
    // without a yes from a terminal.
    let removal = service_manager::take_back(
        &environment,
        &held,
        host.paths,
        linger::account_number(),
        service_manager::Lingering::LeaveToCaller,
    )?
    .removal;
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
    if !linger::recorded(host.paths.state_root(), linger::account_number()) {
        return Ok(());
    }
    let question = Shown::said(
        "Setup turned lingering on for your account, so the daemon could start at boot. Turn it \
         off now?",
    );
    if answered_yes(&question, host.json) {
        let change = linger::disable(host.paths, rustix::process::getuid().as_raw())?;
        account.removed(shown!("lingering is {}", change.setting.word()));
    } else {
        account.stays(Shown::said(
            "lingering stays on. To turn it off later, run: kr host linger --disable",
        ));
    }
    Ok(())
}

/// Asks one question and takes one line from a terminal, for at most [`OFFER_BOUND`]. Nothing is
/// asked under `--json` or where input is not a terminal, and no answer is no.
fn answered_yes(question: &Shown, json: bool) -> bool {
    let stdin = std::io::stdin();
    if json || !stdin.is_terminal() {
        return false;
    }
    // What was typed before the question is not its answer.
    let _ = rustix::termios::tcflush(&stdin, rustix::termios::QueueSelector::IFlush);
    output::say(&shown!("{} [y/N]", question.clone()));
    matches!(
        line_within(OFFER_BOUND)
            .map(|line| line.trim().to_ascii_lowercase())
            .as_deref(),
        Some("y" | "yes")
    )
}

/// Waits for one line on a terminal's standard input, for at most `bound`, and reads it. No thread
/// is left behind: the wait is a poll, and the read starts only where a line is there.
fn line_within(bound: Duration) -> Option<String> {
    let stdin = std::io::stdin();
    let deadline = Instant::now() + bound;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        let mut waiting = [rustix::event::PollFd::new(
            &stdin,
            rustix::event::PollFlags::IN,
        )];
        match rustix::event::poll(&mut waiting, Some(&timeout)) {
            Ok(0) => return None,
            Ok(_) => break,
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
    let mut line = String::new();
    stdin.lock().read_line(&mut line).ok()?;
    Some(line)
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

/// The agents whose user-scope installation this environment records, each with the parameters of
/// the command that removes it.
fn recorded_agents(state_dir: &Path) -> Vec<(AgentTarget, AgentToolsParams)> {
    AgentTarget::ALL
        .iter()
        .filter(|agent| kr_controller::agent_tools::holds_user_installation(state_dir, **agent))
        .filter_map(|agent| Some((*agent, skill::parse(agent.as_str(), "user", None).ok()?)))
        .collect()
}

/// Takes out what each recorded installation wrote, through the daemon, which is what `kr skill
/// remove --agent <agent> --scope user` does: the agent's hook elements that the record names, and
/// with them the skill and the tool server entry. An element that a person wrote or changed stays,
/// and the line says so. The daemon has to run: it holds the installer.
async fn agent_hooks(host: &Host<'_>, account: &mut Account) -> Result<()> {
    let Some(environment_id) = host.paths.recorded_environment_id()? else {
        return Ok(());
    };
    let environment = host.paths.environment(environment_id);
    let recorded = recorded_agents(environment.state_dir());
    if recorded.is_empty() {
        return Ok(());
    }
    let mut client = match crate::resolve::open_controller(&environment, crate::build_id()).await {
        Ok(client) => client,
        Err(error) => {
            for (agent, _) in &recorded {
                agent_stays(account, &error, *agent);
            }
            return Ok(());
        }
    };
    for (agent, params) in recorded {
        match skill::remove(&mut client, environment_id, &params).await {
            Ok(result) => {
                account.removed(shown!("what kr installed for {}", agent.as_str()));
                account.notes.extend(skill::remove_lines(&result));
            }
            Err(error) => agent_stays(account, &error, agent),
        }
    }
    Ok(())
}

/// What an agent's entries that stay are told with: the cause, and the command that takes them out
/// later.
fn agent_stays(account: &mut Account, error: &CliError, agent: AgentTarget) {
    account.refused(shown!(
        "{}. What kr installed for {} stays. Run this again, or run: kr skill remove --agent {} \
         --scope user",
        kr_client::Said::said(error),
        agent.as_str(),
        agent.as_str()
    ));
}

/// What each remover would take out, by the records that name it. A remover with nothing in the
/// list has nothing recorded.
fn found(host: &Host<'_>) -> Vec<(Remover, Shown)> {
    let mut found = Vec::new();
    let state = host.paths.state_root();
    let connected = host
        .paths
        .recorded_environment_id()
        .ok()
        .flatten()
        .map(|id| recorded_agents(host.paths.environment(id).state_dir()))
        .unwrap_or_default();
    if !connected.is_empty() {
        found.push((
            Remover::AgentHooks,
            shown!(
                "what kr installed for {}",
                Shown::joined(
                    connected
                        .iter()
                        .map(|(agent, _)| Shown::said(agent.as_str())),
                    ", "
                )
            ),
        ));
    }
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
    if linger::recorded(host.paths.state_root(), linger::account_number()) {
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
    match path_block::look(state, &host.home, host.kr_directory.as_deref()) {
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
    found
}

/// Shows what uninstall would do, and changes nothing.
fn show_plan(host: &Host<'_>, live: Option<&Live>) {
    let found = found(host);
    let mut lines: Vec<Shown> = Vec::new();
    for remover in Remover::ORDER {
        let line = match (remover, live) {
            (Remover::Sessions, None) => shown!("{}: none is live", remover.name()),
            (Remover::Sessions, Some(live)) => shown!(
                "{}: {}; {}",
                remover.name(),
                sessions::said(live),
                if host.arguments.end_sessions {
                    "they would be closed"
                } else {
                    "uninstall would stop here unless you give --end-sessions"
                }
            ),
            (Remover::Daemon, _) => shown!(
                "{}: it would be stopped, and no session of this environment may still run",
                remover.name()
            ),
            _ => match found.iter().find(|(named, _)| *named == remover) {
                Some((_, what)) => shown!("{}: {}", remover.name(), what.clone()),
                None => shown!("{}: nothing is recorded", remover.name()),
            },
        };
        lines.push(line);
    }
    let remains = remains::plan(&host.others);
    if host.json {
        output::document(
            &Document::new()
                .with("plan", lines)
                .with("remains", remains)
                .with("changed", false),
        );
        return;
    }
    output::say(&Shown::said(
        "This is the plan. Nothing has changed. Run the command again with --yes to carry it out.",
    ));
    for (number, line) in lines.into_iter().enumerate() {
        output::say(&shown!("{}. {}", number + 1, line));
    }
    for line in remains {
        output::say(&line);
    }
}
