//! `kr host terminal-profile`: show, add and take out the optional terminal profile.
//!
//! The profile is one named `KalaReach` in one terminal application's own profile mechanism, whose
//! command is `kr new --attach --or-shell`, so each window or tab opened through it is a session of
//! its own, and a window where none can be made is the person's own shell. (Windows Terminal's
//! command keeps `--hold-on-failure`.) An install makes it the application's default where every
//! gate holds, after a trial session of the person's shell; a removal puts the earlier default back
//! first; and where the application runs, a change to its settings waits for it to quit and is made
//! by `apply`. The command itself reaches no daemon (the trial session is a `kr new` of its own) and
//! never writes a shell startup file, a service definition or a login item.

use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;
use kr_protocol::hostinfo::configuration::ControllerStartup;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::startup::{EntryInPlace, EntryRecord};
use kr_shell_integration::host::terminal_profile;
use kr_shell_integration::host::terminal_profile::defaults::{
    Defaulting, KeyEnd, NoDefault, Outside, ShellEntry, Trial, make_default, outside_gate,
    undo_commands, why_no_default, writes_a_default,
};
use kr_shell_integration::host::terminal_profile::record::{
    PROFILE_WRITTEN, Pending, ProfileRecord, RecordError, RecordedProfile, Wrote,
};
use kr_shell_integration::host::terminal_profile::{
    Applied, Place, ProfileError, ProfileHome, ProfileTerminal, Removed, Standing,
};

use crate::cli::{
    TerminalProfileArguments, TerminalProfileCommand, TerminalProfileInstall, TerminalProfileRemove,
};
use crate::error::{CliError, Result};
use crate::output::{self, Asked, Document, Request};
use crate::report::Completion;
use crate::stdout_line;
use crate::trial;

/// What a profile's command runs after the program: the options that make each window a session of
/// its own and end it in the person's own shell where no session can be made.
const ARGUMENTS: [&str; 3] = ["new", "--attach", "--or-shell"];

/// The options that keep a window open on a failure instead. Windows Terminal's profile keeps them,
/// since a window there has no shell to end in, and a profile written by an earlier release has
/// them for every application until the next install writes it again.
const HELD_ARGUMENTS: [&str; 3] = ["new", "--attach", "--hold-on-failure"];

/// The options the command of `terminal`'s profile has.
const fn options_of(terminal: ProfileTerminal) -> [&'static str; 3] {
    match terminal {
        ProfileTerminal::WindowsTerminal => HELD_ARGUMENTS,
        _ => ARGUMENTS,
    }
}

/// The options of a command that this or an earlier release writes, where `rest` is them.
fn written_arguments(rest: &[String]) -> Option<[&'static str; 3]> {
    [ARGUMENTS, HELD_ARGUMENTS]
        .into_iter()
        .find(|written| rest == written)
}

/// The terminal applications this command refuses by name, each with its reason.
const REFUSED: [(&str, &str); 7] = [
    ("xfce4-terminal", "it has no profiles"),
    ("xterm", "it has no profiles"),
    (
        "Alacritty",
        "its configuration is one file with no list of profiles",
    ),
    (
        "kitty",
        "its configuration is one file with no list of profiles",
    ),
    ("Ghostty", "its configuration is a file of the person's own"),
    (
        "WezTerm",
        "its configuration is a script of the person's own",
    ),
    (
        "VS Code's terminal",
        "its profiles are the editor's settings",
    ),
];

/// Runs the command.
///
/// # Errors
///
/// Returns a usage failure for a terminal application this platform has no profile for or that is
/// not installed, a refusal to write over a file that is not kr's, and a resource failure when the
/// record or a file cannot be used. A removal that took some profiles out and could not take out
/// another has written its result already, and says so in the completion it returns.
pub fn run(
    paths: &HostPaths,
    arguments: &TerminalProfileArguments,
    json: bool,
) -> Result<Completion> {
    let record = ProfileRecord::in_state_directory(paths.state_root());
    match &arguments.command {
        TerminalProfileCommand::Status => status(paths, &record, json).map(|()| Completion::Done),
        TerminalProfileCommand::Install(install) => {
            install_profile(paths, &record, install, json).map(|()| Completion::Done)
        }
        TerminalProfileCommand::Remove(remove) => remove_profiles(paths, &record, remove, json),
        TerminalProfileCommand::Apply => apply_pending(paths, &record, json),
    }
}

/// What the gates that need nothing of a terminal application read now: the host's start, the
/// person's shell and its startup entry, and the roots. `trial` is what the trial session came
/// to, where the caller made one.
fn outside_facts(paths: &HostPaths, trial: Trial) -> Outside {
    outside_from(&readiness(paths), trial)
}

/// [`outside_facts`] from what was read already.
fn outside_from(readiness: &Readiness, trial: Trial) -> Outside {
    Outside {
        starts_at_sign_in: readiness.sign_in.is_some(),
        shell_entry: match &readiness.shell {
            Some((_, EntryInPlace::Yes)) => ShellEntry::InPlace,
            Some(_) => ShellEntry::NotInPlace,
            None => ShellEntry::NoShell,
        },
        roots_from_environment: roots_from_environment(),
        trial,
    }
}

/// The trial session of a change that makes `terminal`'s profile the default, made with the `kr`
/// at `program`. It is made before the writers' lock, because it can take as long as its bounds,
/// and only where the program has a default to make and every other gate holds: a program that
/// runs leaves it to the change that waits.
fn trial_for(paths: &HostPaths, terminal: ProfileTerminal, program: &Path) -> Trial {
    if !writes_a_default(terminal) {
        return Trial::NotRun;
    }
    if terminal_profile::must_wait(terminal) {
        return Trial::Later;
    }
    if outside_gate(&outside_facts(paths, Trial::Qualified)).is_err() {
        return Trial::NotRun;
    }
    trial::run(program)
}

/// The trial session of the installs that wait for a program that has quit: one for all of them,
/// and none where no such install stands.
fn trial_for_pending(paths: &HostPaths, record: &ProfileRecord) -> Result<Trial> {
    let recorded = record
        .profiles()
        .map_err(|error| record_failure(record, &error))?;
    let waiting = recorded.iter().find(|profile| {
        profile.pending == Some(Pending::Install)
            && writes_a_default(profile.terminal)
            && !terminal_profile::must_wait(profile.terminal)
    });
    Ok(waiting.map_or(Trial::NotRun, |profile| {
        command(profile.terminal).map_or(Trial::NotRun, |command| {
            trial_for(paths, profile.terminal, Path::new(&command[0]))
        })
    }))
}

/// Makes the changes that wait for a terminal application to quit, for each one that has quit.
/// The host runs this when an application ends, and the record is all it needs: a change that
/// cannot be made yet stays pending, and the next exit tries again. An install that makes the
/// default makes the trial session first, once for the whole run and before the writers' lock: no
/// default is made without a trial that qualified.
fn apply_pending(paths: &HostPaths, record: &ProfileRecord, json: bool) -> Result<Completion> {
    let trial = trial_for_pending(paths, record)?;
    let writers = crate::barrier::hold(paths)?;
    let permit = crate::barrier::permit(&writers, &PROFILE_WRITTEN)?;
    let home = &this_user()?;
    let held = record
        .hold(&permit)
        .map_err(|error| record_failure(record, &error))?;
    let waiting: Vec<ProfileTerminal> = held
        .profiles()
        .map_err(|error| record_failure(record, &error))?
        .iter()
        .filter(|profile| profile.pending.is_some())
        .map(|profile| profile.terminal)
        .collect();
    let outside = outside_facts(paths, trial);
    let results: Vec<(ProfileTerminal, std::result::Result<Applied, ProfileError>)> = waiting
        .into_iter()
        .map(|terminal| {
            (
                terminal,
                terminal_profile::apply(&held, terminal, home, &outside),
            )
        })
        .collect();
    let mut failed = None;
    let mut documents = Vec::new();
    for (terminal, result) in &results {
        let name = Shown::said(terminal.name());
        let document = Document::new().with("terminal", terminal.id());
        match result {
            Ok(applied) => {
                let (line, word) = applied_words(*terminal, applied);
                if !json {
                    output::say(&line);
                }
                documents.push(document.with("result", word));
            }
            Err(error) => {
                let error = failure(error, home);
                if !json {
                    output::say(&shown!(
                        "{}: the change is still pending: {}",
                        name,
                        error.machine_message()
                    ));
                }
                documents.push(
                    document
                        .with("result", "failed")
                        .with("message", error.machine_message()),
                );
                failed.get_or_insert(error);
            }
        }
    }
    if json {
        output::document(
            &Document::new()
                .with("ok", failed.is_none())
                .with("applied", documents),
        );
        return Ok(failed.map_or(Completion::Done, Completion::Reported));
    }
    if results.is_empty() {
        output::say(&Shown::said("no terminal profile change is waiting"));
    }
    Ok(failed.map_or(Completion::Done, Completion::Reported))
}

/// A sentence for a person and a word for a script, for one change that was applied.
fn applied_words(terminal: ProfileTerminal, applied: &Applied) -> (Shown, &'static str) {
    let name = Shown::said(terminal.name());
    match applied {
        Applied::NothingPending => (shown!("{}: nothing is waiting", name), "nothing_pending"),
        Applied::Waiting => (
            shown!("{} is still running; the change waits for it to quit", name),
            "waiting",
        ),
        Applied::Installed(Defaulting::Made) => (
            shown!("{}: the KalaReach profile is now its default", name),
            "made_default",
        ),
        Applied::Installed(Defaulting::Already) => (
            shown!("{}: the KalaReach profile already was its default", name),
            "already_default",
        ),
        Applied::Installed(Defaulting::Waits) => (
            shown!("{} started again; the change waits for it to quit", name),
            "waiting",
        ),
        Applied::Installed(Defaulting::Not(gate)) => (
            shown!(
                "{}: the profile is not made the default: {}",
                name,
                Shown::said(gate.said())
            ),
            "no_default",
        ),
        Applied::Removed(removed) => (
            RemovalReport::Did(removed.clone(), Vec::new()).say(terminal),
            "removed",
        ),
    }
}

/// The places this person's terminal applications keep their profiles in.
fn this_user() -> Result<ProfileHome> {
    ProfileHome::of_this_user().map_err(|error| CliError::Usage(Shown::said(error.said())))
}

/// The argument vector a profile runs: this installation's own `kr`, through the store's
/// `current` where it is a release of one, so an update keeps what the profile names. The release
/// this process is would be gone once an update replaced it, which a window opened later must
/// not meet, so the program named is the one an update replaces (`stable`), not this release's own.
fn command(terminal: ProfileTerminal) -> Result<Vec<String>> {
    let running = kr_ipc::install::this_process()
        .map_err(|error| CliError::Other(crate::update::said(error)))?;
    let program = running.stable(kr_ipc::install::Program::Kr);
    let program = program.to_str().ok_or_else(|| {
        CliError::Usage(shown!(
            "{} is not text, which a terminal application's profile cannot name",
            Shown::root(&program)
        ))
    })?;
    Ok(std::iter::once(program.to_owned())
        .chain(options_of(terminal).map(str::to_owned))
        .collect())
}

/// A profile's command as a person is shown it: the program, then the options. Only a command that
/// this or an earlier release writes is shown whole; any other is shown as another command.
fn command_shown(command: &[String]) -> Shown {
    match command.split_first() {
        Some((program, rest)) => match written_arguments(rest) {
            Some(written) => shown!(
                "{} {}",
                Shown::root(Path::new(program)),
                Shown::joined(written.map(Shown::said), " ")
            ),
            None => Shown::said("a command of another kind"),
        },
        None => Shown::said("a command of another kind"),
    }
}

/// The same, for a script: the program and each option as a word.
fn command_words(command: &[String]) -> Vec<Shown> {
    match command.split_first() {
        Some((program, rest)) => written_arguments(rest).map_or_else(Vec::new, |written| {
            std::iter::once(Shown::root(Path::new(program)))
                .chain(written.map(Shown::said))
                .collect()
        }),
        None => Vec::new(),
    }
}

/// What a terminal application's own menus call the way to choose a profile, and the command that
/// opens a window with it.
const fn how_to_choose(terminal: ProfileTerminal) -> &'static str {
    match terminal {
        ProfileTerminal::Konsole => {
            "open a window with `konsole --profile KalaReach`, or choose KalaReach in Konsole's \
             menus"
        }
        ProfileTerminal::Iterm2 => "choose KalaReach in iTerm2's Profiles menu",
        ProfileTerminal::AppleTerminal => "choose KalaReach in Terminal's Shell menu, New Window",
        ProfileTerminal::GnomeTerminal => {
            "open a window with `gnome-terminal --profile=KalaReach`, or choose KalaReach in \
             GNOME Terminal's File menu"
        }
        ProfileTerminal::Ptyxis => {
            "choose KalaReach in Ptyxis's new-tab menu, or open a tab with `ptyxis \
             --tab-with-profile=<identifier>`, the identifier being the last part of the path above"
        }
        ProfileTerminal::WindowsTerminal => {
            "open a window with `wt -p KalaReach`, or choose KalaReach in the new-tab menu"
        }
    }
}

/// Where each terminal application's own menus open a window with a profile of the person's choice.
const fn where_to_open(terminal: ProfileTerminal) -> &'static str {
    match terminal {
        ProfileTerminal::Konsole => "Konsole, File menu, New Window",
        ProfileTerminal::Iterm2 => "iTerm2, Profiles menu",
        ProfileTerminal::AppleTerminal => "Terminal, Shell menu, New Window",
        ProfileTerminal::GnomeTerminal => "GNOME Terminal, File menu",
        ProfileTerminal::Ptyxis => "Ptyxis, new-tab menu",
        ProfileTerminal::WindowsTerminal => "Windows Terminal, new-tab menu",
    }
}

/// The one way to a plain terminal, as the end of the sentence `Run it in ...`: a window of a profile
/// other than KalaReach in each terminal application that has an entry in `recorded`, then, each
/// time, the general words. Another profile runs no `kr`, so it works where KalaReach does not.
///
/// The general words stand alone where no entry is recorded, and for a person whose terminal
/// application has no profile to open another with.
fn plain_window_for(recorded: &[RecordedProfile]) -> Shown {
    let ways: Vec<Shown> = ProfileTerminal::ALL
        .iter()
        .filter(|terminal| {
            recorded
                .iter()
                .any(|profile| profile.terminal == **terminal)
        })
        .map(|terminal| Shown::said(where_to_open(*terminal)))
        .collect();
    if ways.is_empty() {
        return Shown::said(
            "a terminal of this account that is not a KalaReach session, such as an SSH login",
        );
    }
    shown!(
        "a window of a profile other than KalaReach ({}), or any other terminal of this account \
         that is not a KalaReach session, such as an SSH login",
        Shown::joined(ways, "; ")
    )
}

/// [`plain_window_for`] the entries this installation's record holds now. A record that cannot be
/// read, or a host whose directories cannot be found, gives the general words alone: a refusal
/// must not fail for that.
pub(crate) fn plain_window() -> Shown {
    let recorded = HostPaths::discover()
        .ok()
        .and_then(|paths| {
            ProfileRecord::in_state_directory(paths.state_root())
                .profiles()
                .ok()
        })
        .unwrap_or_default();
    plain_window_for(&recorded)
}

/// The line that says a change waits for a program, for the entries in `recorded`: each program with
/// a change pending, and what to wait for. Nothing where no change waits.
fn pending_words(recorded: &[RecordedProfile]) -> Option<Shown> {
    let waiting: Vec<Shown> = ProfileTerminal::ALL
        .iter()
        .filter(|terminal| {
            recorded
                .iter()
                .any(|profile| profile.terminal == **terminal && profile.pending.is_some())
        })
        .map(|terminal| Shown::said(terminal.name()))
        .collect();
    (!waiting.is_empty()).then(|| {
        shown!(
            "a terminal profile change is pending for {}; do not remove kr until kr host \
             terminal-profile status shows none",
            Shown::joined(waiting, ", ")
        )
    })
}

/// [`pending_words`] for the entries this installation's record holds now, for `kr host stop` and
/// `kr host restart`. A record that is not there or cannot be read says nothing: a stop must not
/// fail for it.
pub(crate) fn pending_said(paths: &HostPaths) -> Option<Shown> {
    let recorded = ProfileRecord::in_state_directory(paths.state_root())
        .profiles()
        .ok()?;
    pending_words(&recorded)
}

/// Says what the profile writes, for a person.
fn say_place(place: Place<'_>) {
    match place {
        Place::File(file) => output::say(&shown!("  where: {}", Shown::root(file))),
        Place::Settings { schema, path } => output::line(&stdout_line!(
            "  where: the settings of {} at {}",
            Asked::text(Request::TerminalProfile, schema),
            Asked::text(Request::TerminalProfile, path)
        )),
        Place::Preferences { domain, key, entry } => output::line(&stdout_line!(
            "  where: the {} entry {} of the preferences of {}",
            Asked::text(Request::TerminalProfile, key),
            Asked::text(Request::TerminalProfile, entry),
            Asked::text(Request::TerminalProfile, domain)
        )),
    }
}

/// Adds what the profile writes to a document for a script.
fn json_place(document: Document, place: Place<'_>) -> Document {
    match place {
        Place::File(file) => document.with("file", Shown::root(file)),
        Place::Settings { schema, path } => document.with(
            "settings",
            Document::new()
                .with("schema", Asked::text(Request::TerminalProfile, schema))
                .with("path", Asked::text(Request::TerminalProfile, path)),
        ),
        Place::Preferences { domain, key, entry } => document.with(
            "preferences",
            Document::new()
                .with("domain", Asked::text(Request::TerminalProfile, domain))
                .with("key", Asked::text(Request::TerminalProfile, key))
                .with("entry", Asked::text(Request::TerminalProfile, entry)),
        ),
    }
}

/// The words for a profile's state.
const fn standing_word(standing: Standing) -> &'static str {
    match standing {
        Standing::Matches => "matches",
        Standing::Changed => "changed",
        Standing::Missing => "missing",
        Standing::Unlisted => "unlisted",
        Standing::Unreadable => "unreadable",
    }
}

/// The state of one application's profile, in one word.
fn state_word(status: &terminal_profile::Status) -> &'static str {
    match (&status.recorded, status.standing) {
        (None, _) if status.foreign => "foreign",
        (None, _) => "none",
        (Some(_), _) if status.default => "default",
        (Some(_), Some(standing)) => standing_word(standing),
        (Some(_), None) => "none",
    }
}

/// What a window opened through the profile needs to find ready, as far as it can be read with no
/// daemon.
struct Readiness {
    /// The shell the next session would launch, and whether it has the startup entry that opens
    /// the bridge.
    shell: Option<(ShellKind, EntryInPlace)>,
    /// What starts the host with no command typed, where something does.
    sign_in: Option<SignInStart>,
}

/// What starts the host when a person signs in or the computer starts. The choice of `kr host
/// startup` is not one of these: a `service` start runs only when a command asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SignInStart {
    /// The login item stands (a launch agent or an autostart entry).
    LoginItem,
    /// The boot start stands: chosen, enabled in the user's service manager, and its file is what
    /// this installation writes.
    Boot,
}

impl SignInStart {
    /// The word `status --json` gives it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::LoginItem => "login_item",
            Self::Boot => "boot",
        }
    }
}

/// What starts the host with no command typed, read from what is on disk and what the user's
/// service manager says of the boot unit: never from the choice of `kr host startup` alone.
fn sign_in_start(
    paths: &HostPaths,
    environment: &kr_ipc::paths::EnvironmentPaths,
) -> Option<SignInStart> {
    // The login item and the boot start are written on macOS and Linux only: Windows has neither
    // here, and its start (a task that `kr new` asks to run) waits for a command as well.
    if cfg!(windows) {
        return None;
    }
    let service_chosen =
        crate::startup::Chosen::read(environment).controller == Some(ControllerStartup::Service);
    if crate::login_item::stands(paths) {
        return Some(SignInStart::LoginItem);
    }
    let boot_stands = service_chosen
        && matches!(
            crate::service_manager::inspect(environment, true),
            Some(Ok(inspection))
                if inspection.boot
                    && matches!(inspection.boot_enabled, Ok(true))
                    && inspection.state == crate::service_manager::State::Matches
        );
    boot_stands.then_some(SignInStart::Boot)
}

/// The shell this person has, where it is one KalaReach qualifies, and whether the record has its
/// startup entry in place.
#[must_use]
pub fn shell_entry(paths: &HostPaths) -> Option<(ShellKind, EntryInPlace)> {
    std::env::var_os("SHELL")
        .map(PathBuf::from)
        .and_then(|shell| shell.file_name().map(std::ffi::OsStr::to_os_string))
        .and_then(|name| name.into_string().ok())
        .and_then(|name| {
            let name = if name == "pwsh" { "powershell" } else { &name };
            ShellKind::ALL
                .iter()
                .copied()
                .find(|kind| kind.as_str() == name)
        })
        .map(|kind| {
            let record = EntryRecord::in_state_directory(paths.state_root());
            (kind, record.opening_entry(kind))
        })
}

/// Reads what needs no daemon: the startup entry of the shell this person has, and what starts the
/// host at sign-in or at boot.
fn readiness(paths: &HostPaths) -> Readiness {
    let shell = shell_entry(paths);
    let sign_in = crate::resolve::select(paths, None)
        .ok()
        .and_then(|environment| sign_in_start(paths, &environment.paths));
    Readiness { shell, sign_in }
}

impl Readiness {
    /// The lines a person is shown.
    fn say(&self) {
        output::say(&Shown::said(
            "a window opened through the profile creates a session only if these are ready:",
        ));
        match &self.shell {
            Some((kind, EntryInPlace::Yes)) => output::say(&shown!(
                "  the {} startup entry: installed",
                Shown::said(kind.as_str())
            )),
            Some((kind, EntryInPlace::No)) => output::say(&shown!(
                "  the {} startup entry: not installed; run kr shell install",
                Shown::said(kind.as_str())
            )),
            Some((kind, EntryInPlace::Unknown)) => output::say(&shown!(
                "  the {} startup entry: its record could not be read; run kr shell status",
                Shown::said(kind.as_str())
            )),
            None => output::say(&Shown::said(
                "  the startup entry: your shell is not one KalaReach qualifies, so a managed \
                 session cannot start in it; kr host shell-mode --set native_compat makes new \
                 sessions use the shell as it is",
            )),
        }
        match self.sign_in {
            Some(SignInStart::LoginItem) => {
                output::say(&Shown::said(
                    "  the host's start at sign-in: the login item",
                ));
            }
            Some(SignInStart::Boot) => {
                output::say(&Shown::said("  the host's start at boot: the boot start"));
            }
            None => output::say(&Shown::said(if cfg!(windows) {
                "  the host's start at sign-in: none on this system, so a window finds no host \
                 running and says so"
            } else {
                "  the host's start at sign-in or at boot: none, so a window finds no host running \
                 and says so; run kr host login-item install"
            })),
        }
        output::say(&Shown::said(
            "  anything a running daemon holds is read by kr doctor",
        ));
    }

    /// The same, for a script.
    fn json(&self) -> Document {
        Document::new()
            .with("shell", self.shell.as_ref().map(|(kind, _)| kind.as_str()))
            .with(
                "shell_entry",
                self.shell.as_ref().map(|(_, entry)| match entry {
                    EntryInPlace::Yes => "installed",
                    EntryInPlace::No => "not_installed",
                    EntryInPlace::Unknown => "unknown",
                }),
            )
            .with("sign_in_start", self.sign_in.map(SignInStart::as_str))
    }
}

/// Shows what each terminal application this platform has a profile for holds. Nothing is written.
fn status(paths: &HostPaths, record: &ProfileRecord, json: bool) -> Result<()> {
    let home = &this_user()?;
    let recorded = record
        .profiles()
        .map_err(|error| record_failure(record, &error))?;
    let statuses: Vec<terminal_profile::Status> = ProfileTerminal::on_this_platform()
        .iter()
        .map(|terminal| {
            let recorded = recorded
                .iter()
                .find(|profile| profile.terminal == *terminal)
                .cloned();
            terminal_profile::status(*terminal, home, recorded)
        })
        .collect();
    let readiness = readiness(paths);
    let outside = outside_from(&readiness, Trial::Later);
    let no_default: Vec<Option<NoDefault>> = statuses
        .iter()
        .map(|status| no_default_of(status, home, &outside))
        .collect();
    if json {
        output::document(
            &Document::new()
                .with("ok", true)
                .with(
                    "terminals",
                    statuses
                        .iter()
                        .zip(&no_default)
                        .map(|(status, reason)| status_json(status, *reason))
                        .collect::<Vec<_>>(),
                )
                .with(
                    "no_profile_to_add_to",
                    REFUSED
                        .iter()
                        .map(|(name, why)| {
                            Document::new().with("terminal", *name).with("why", *why)
                        })
                        .collect::<Vec<_>>(),
                )
                .with("readiness", readiness.json()),
        );
        return Ok(());
    }
    if statuses.is_empty() {
        output::say(&Shown::said(
            "this platform has no terminal application kr writes a profile for yet",
        ));
    }
    for (status, reason) in statuses.iter().zip(&no_default) {
        output::say(&status_line(status));
        if let Some(pending) = status
            .recorded
            .as_ref()
            .and_then(|recorded| recorded.pending)
        {
            let what = Shown::said(match pending {
                Pending::Install => "install",
                Pending::Remove => "removal",
            });
            output::say(&pending_line(watcher(paths), status.terminal, what));
        }
        if let Some(reason) = reason {
            output::say(&shown!("  not the default: {}", Shown::said(reason.said())));
        }
        say_undo(&undo_of(status));
        match status.recorded.as_ref().map(|recorded| &recorded.wrote) {
            Some(Wrote::File(wrote)) => {
                if let Ok(file) = wrote.file() {
                    output::say(&shown!("  file: {}", Shown::root(&file)));
                }
            }
            Some(Wrote::Settings(wrote)) => output::line(&stdout_line!(
                "  settings: {} at {}",
                Asked::text(Request::TerminalProfile, &wrote.schema),
                Asked::text(Request::TerminalProfile, &wrote.path)
            )),
            Some(Wrote::Preferences(wrote)) => output::line(&stdout_line!(
                "  preferences: the {} entry {} of {}",
                Asked::text(Request::TerminalProfile, &wrote.key),
                Asked::text(Request::TerminalProfile, &wrote.entry),
                Asked::text(Request::TerminalProfile, &wrote.domain)
            )),
            None => {}
        }
    }
    output::say(&shown!(
        "no profile can be added to: {}",
        Shown::joined(
            REFUSED.map(|(name, why)| shown!("{} ({})", Shown::said(name), Shown::said(why))),
            ", "
        )
    ));
    output::say(&shown!(
        "a plain terminal, with no session: {}",
        plain_window_for(&recorded)
    ));
    readiness.say();
    Ok(())
}

/// Whether the record is an install of Terminal's entry that is not written yet: the application
/// writes its settings again when it quits, so the entry is first written after it has. Until then
/// the entry reads as missing, which is no fault of the profile and no reason against a default.
fn entry_waits_for_its_first_write(status: &terminal_profile::Status) -> bool {
    matches!(status.standing, Some(Standing::Missing))
        && status.recorded.as_ref().is_some_and(|recorded| {
            recorded.pending == Some(Pending::Install)
                && matches!(recorded.wrote, Wrote::Preferences(_))
        })
}

/// One terminal application's state, as a sentence.
fn status_line(status: &terminal_profile::Status) -> Shown {
    let name = Shown::said(status.terminal.name());
    if !status.present && status.recorded.is_none() {
        return shown!("{}: not installed", name);
    }
    let installed = if status.present {
        Shown::said("installed")
    } else {
        Shown::said("not installed")
    };
    if entry_waits_for_its_first_write(status) {
        return shown!(
            "{}: {}; the profile is written when {} quits",
            name,
            installed,
            Shown::said(status.terminal.name())
        );
    }
    let state = match state_word(status) {
        "foreign" => {
            Shown::said("a KalaReach profile is there that kr did not write, and is left alone")
        }
        "none" => Shown::said("no profile written"),
        "matches" => Shown::said("the profile is written and unchanged"),
        "changed" => Shown::said("the profile was changed after kr wrote it"),
        "missing" => Shown::said("the profile kr wrote is gone"),
        "unlisted" => Shown::said(
            "the profile's settings are written, but it is not in the list the application \
             reads its profiles from; install puts it back",
        ),
        "unreadable" => Shown::said(
            "the profile could not be read, because the program that reads it did not answer",
        ),
        _ => Shown::said("the profile is this terminal application's default"),
    };
    shown!("{}: {}; {}", name, installed, state)
}

/// Why a profile that is not its program's default is not made one now, as far as the gates read
/// with no trial and no program say: nothing where it is the default, where a removal waits, where
/// Terminal's entry waits for its first write, where no profile is recorded, or where every gate
/// holds.
fn no_default_of(
    status: &terminal_profile::Status,
    home: &ProfileHome,
    outside: &Outside,
) -> Option<NoDefault> {
    let recorded = status.recorded.as_ref()?;
    if status.default
        || recorded.pending == Some(Pending::Remove)
        || entry_waits_for_its_first_write(status)
    {
        return None;
    }
    why_no_default(status.terminal, home, Some(recorded.clone()), outside)
}

/// One terminal application's state, for a script.
fn status_json(status: &terminal_profile::Status, no_default: Option<NoDefault>) -> Document {
    let pending = status
        .recorded
        .as_ref()
        .and_then(|recorded| recorded.pending)
        .map(|pending| match pending {
            Pending::Install => "install",
            Pending::Remove => "remove",
        });
    let mut document = Document::new()
        .with("terminal", status.terminal.id())
        .with("name", status.terminal.name())
        .with("installed", status.present)
        .with("profile", state_word(status))
        .with("pending", pending)
        .with("no_default", no_default.map(NoDefault::id))
        .with("undo", undo_words(&undo_of(status)))
        .with(
            "default_made",
            status
                .recorded
                .as_ref()
                .is_some_and(RecordedProfile::made_the_default),
        );
    if let Some(recorded) = &status.recorded {
        document.set("command", command_words(&recorded.command));
        match &recorded.wrote {
            Wrote::File(wrote) => {
                if let Ok(file) = wrote.file() {
                    document.set("file", Shown::root(&file));
                }
            }
            Wrote::Settings(wrote) => document.set(
                "settings",
                Document::new()
                    .with(
                        "schema",
                        Asked::text(Request::TerminalProfile, &wrote.schema),
                    )
                    .with("path", Asked::text(Request::TerminalProfile, &wrote.path)),
            ),
            Wrote::Preferences(wrote) => document.set(
                "preferences",
                Document::new()
                    .with(
                        "domain",
                        Asked::text(Request::TerminalProfile, &wrote.domain),
                    )
                    .with("key", Asked::text(Request::TerminalProfile, &wrote.key))
                    .with("entry", Asked::text(Request::TerminalProfile, &wrote.entry)),
            ),
        }
    }
    document
}

/// Finds the terminal application a person named, and refuses what this platform has no profile
/// for.
fn named(text: &str) -> Result<ProfileTerminal> {
    let available = || {
        Shown::joined(
            ProfileTerminal::on_this_platform()
                .iter()
                .map(|terminal| Shown::said(terminal.id())),
            ", ",
        )
    };
    let terminal = ProfileTerminal::from_id(text).ok_or_else(|| {
        CliError::Usage(shown!(
            "the terminal application given is not one kr writes a profile for; this platform has: {}",
            available()
        ))
    })?;
    if ProfileTerminal::on_this_platform().contains(&terminal) {
        Ok(terminal)
    } else {
        Err(CliError::Usage(shown!(
            "{} is not on this platform's list of terminal applications kr writes a profile for: {}",
            Shown::said(terminal.name()),
            available()
        )))
    }
}

/// What an install came to about the application's default. A dry run makes none of the three.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Made {
    /// The profile is the application's default.
    default: bool,
    /// The change waits for the application to quit.
    pending: bool,
    /// The profile itself waits, as an entry of the application's own preferences does: nothing is
    /// written yet.
    profile_waits: bool,
    /// The profile is written and no default is made, for this reason.
    no_default: Option<NoDefault>,
}

impl Made {
    /// What making the default came to, as an install reports it.
    const fn of(defaulting: Defaulting) -> Self {
        match defaulting {
            Defaulting::Made | Defaulting::Already => Self {
                default: true,
                pending: false,
                profile_waits: false,
                no_default: None,
            },
            Defaulting::Waits => Self {
                default: false,
                pending: true,
                profile_waits: false,
                no_default: None,
            },
            Defaulting::Not(gate) => Self {
                default: false,
                pending: false,
                profile_waits: false,
                no_default: Some(gate),
            },
        }
    }

    /// The line a person is shown, where there is one. A change that waits for the program says what
    /// the host of this account, which `watcher` reads, does about it; it is read only then.
    fn line(self, terminal: ProfileTerminal, watcher: impl FnOnce() -> Watcher) -> Option<Shown> {
        let name = Shown::said(terminal.name());
        if self.default {
            Some(shown!(
                "  default: {} opens the KalaReach profile in each new window; kr host \
                 terminal-profile remove puts the earlier default back",
                name
            ))
        } else if self.pending {
            Some(match watcher() {
                Watcher::Makes => shown!(
                    "  default: {} is running, so the change is made when it quits; kr host \
                     terminal-profile status shows it, or run kr host terminal-profile apply once \
                     it has quit",
                    name
                ),
                Watcher::OwnRoots => shown!(
                    "  default: {} is running, and the host runs with roots of its own, so it \
                     makes no change when {} quits; once it has quit, run kr host \
                     terminal-profile apply",
                    name,
                    name
                ),
                Watcher::NoHost => shown!(
                    "  default: {} is running, and no KalaReach host runs to make the change when \
                     it quits: run kr host restart, and the host makes it when {} quits; or once \
                     it has quit run kr host terminal-profile apply",
                    name,
                    name
                ),
                Watcher::NoHostOnSetRoots => shown!(
                    "  default: {} is running, and no KalaReach host runs; a host that runs with \
                     these roots makes no change when {} quits, so once it has quit run kr host \
                     terminal-profile apply",
                    name,
                    name
                ),
            })
        } else {
            self.no_default
                .map(|gate| shown!("  default: not made: {}", Shown::said(gate.said())))
        }
    }

    /// Says [`Self::line`].
    fn say(self, terminal: ProfileTerminal, watcher: impl FnOnce() -> Watcher) {
        if let Some(line) = self.line(terminal, watcher) {
            output::say(&line);
        }
    }
}

/// The commands that put the earlier default back with no `kr`, where the profile is the default or
/// may be. Where it was read not to be, the person has moved the default, and the commands would
/// take it back from them.
fn undo_of(status: &terminal_profile::Status) -> Vec<String> {
    status
        .recorded
        .as_ref()
        .filter(|_| status.default || !status.default_known)
        .map(undo_commands)
        .unwrap_or_default()
}

/// The commands that put the earlier default back with no `kr`, as a script is given them.
fn undo_words(undo: &[String]) -> Vec<Asked> {
    undo.iter()
        .map(|line| Asked::text(Request::TerminalProfile, line))
        .collect()
}

/// The line above the commands that put the earlier default back with no `kr`. The program that
/// holds the default writes its settings again when it quits, so it is quit first.
const UNDO_LEAD_IN: &str = "  with no kr, from an SSH login or a text console, with the program quit first, this puts the earlier default back:";

/// Says the commands that put the earlier default back with no `kr`, for a person whose profile is
/// broken and who has no `kr` to run `remove` with: from an SSH login or a text console.
fn say_undo(undo: &[String]) {
    if undo.is_empty() {
        return;
    }
    output::say(&Shown::said(UNDO_LEAD_IN));
    for line in undo {
        output::line(&stdout_line!(
            "    {}",
            Asked::text(Request::TerminalProfile, line)
        ));
    }
}

/// Writes the profile for one terminal application, makes it the application's default where every
/// gate holds, or says what it would write.
fn install_profile(
    paths: &HostPaths,
    record: &ProfileRecord,
    arguments: &TerminalProfileInstall,
    json: bool,
) -> Result<()> {
    let terminal = named(&arguments.terminal)?;
    let home = &this_user()?;
    let command = command(terminal)?;
    // An application that is not there is refused before anything is held or written.
    if !terminal_profile::is_present(terminal, home) {
        return Err(failure(&ProfileError::NotInstalled(terminal), home));
    }
    let (plan, made, undo) = if arguments.dry_run {
        let recorded = record
            .profiles()
            .map_err(|error| record_failure(record, &error))?
            .into_iter()
            .find(|profile| profile.terminal == terminal);
        let plan = terminal_profile::plan(terminal, home, &command, recorded.as_ref())
            .map_err(|error| failure(&error, home))?;
        (plan, Made::default(), Vec::new())
    } else {
        // The trial session comes before the writers' lock: it can take as long as its bounds, and
        // no other command waits for it.
        let trial = trial_for(paths, terminal, Path::new(&command[0]));
        // The writers' lock and the permit for the record before anything is written, so a
        // release that reads the record at another version refuses the install, with nothing
        // written; the record is held until the profile is, so a removal run at the same time
        // waits for the whole install.
        let writers = crate::barrier::hold(paths)?;
        let permit = crate::barrier::permit(&writers, &PROFILE_WRITTEN)?;
        let held = record
            .hold(&permit)
            .map_err(|error| record_failure(record, &error))?;
        let recorded = held
            .profile(terminal)
            .map_err(|error| record_failure(record, &error))?;
        let plan = terminal_profile::plan(terminal, home, &command, recorded.as_ref())
            .map_err(|error| failure(&error, home))?;
        // The person's own Terminal rewrites its preferences when it ends, and what an outside
        // write does while it runs is lost: its whole profile waits for it. A profile that is a
        // file is written at once, and only its default waits.
        let made = if terminal_profile::must_wait(terminal)
            && matches!(plan.wrote, Wrote::Preferences(_))
        {
            terminal_profile::install_waiting(&held, &plan)
                .map_err(|error| failure(&error, home))?;
            Made {
                pending: true,
                profile_waits: true,
                ..Made::default()
            }
        } else {
            terminal_profile::install(&held, &plan).map_err(|error| failure(&error, home))?;
            let defaulted = make_default(&held, terminal, home, &outside_facts(paths, trial))
                .map_err(|error| {
                    let error = failure(&error, home);
                    CliError::Other(shown!(
                        "the profile is written, and its default was not made: {}",
                        error.machine_message()
                    ))
                })?;
            Made::of(defaulted)
        };
        // Where the profile is the default, the commands that put the earlier default back with no
        // `kr`, from the keys the record holds now.
        let undo = if made.default {
            held.profile(terminal)
                .ok()
                .flatten()
                .map(|profile| undo_commands(&profile))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        (plan, made, undo)
    };
    let readiness = readiness(paths);
    if json {
        output::document(
            &json_place(
                Document::new()
                    .with("ok", true)
                    .with("terminal", terminal.id())
                    .with("dry_run", arguments.dry_run),
                plan.place(),
            )
            .with("command", command_words(&plan.command))
            .with("default", made.default)
            .with("pending", made.pending)
            .with("no_default", made.no_default.map(NoDefault::id))
            .with("undo", undo_words(&undo))
            .with("roots_from_environment", roots_from_environment())
            .with("readiness", readiness.json()),
        );
        return Ok(());
    }
    let name = Shown::said(terminal.name());
    output::say(&if arguments.dry_run {
        shown!("would write the KalaReach profile for {}", name)
    } else if made.profile_waits {
        shown!(
            "recorded the KalaReach profile for {}: it is written when {} quits",
            name,
            name
        )
    } else {
        shown!("wrote the KalaReach profile for {}", name)
    });
    say_place(plan.place());
    output::say(&shown!("  command: {}", command_shown(&plan.command)));
    output::say(&shown!(
        "  unchanged: {}'s other profiles, and your shell startup files",
        name
    ));
    output::say(&shown!(
        "  choose it: {}",
        Shown::said(how_to_choose(terminal))
    ));
    made.say(terminal, || watcher(paths));
    say_undo(&undo);
    if terminal != ProfileTerminal::WindowsTerminal {
        output::say(&Shown::said(
            "  where a window opened through it cannot make a session, it is your own shell, after \
             one line that says why",
        ));
    }
    output::say(&Shown::said(
        "  a window closes when its session ends, and the session goes on running when the window \
         is closed first: a profile that is the default starts a session for each window",
    ));
    if roots_from_environment() {
        // Terminal opens the person's shell, whose startup files can set either variable.
        let startup = if matches!(terminal, ProfileTerminal::AppleTerminal) {
            ", unless a startup file of the shell Terminal opens sets them"
        } else {
            ""
        };
        output::say(&shown!(
            "  KR_STATE_DIR or KR_RUNTIME_DIR is set here, and a window opened through the profile \
             does not have it: that window uses the default roots{}, and remove finds this record \
             only with the same variable set",
            Shown::said(startup)
        ));
    }
    readiness.say();
    Ok(())
}

/// Whether this run's own roots come from the environment, which a window the emulator opens does
/// not have.
fn roots_from_environment() -> bool {
    ["KR_STATE_DIR", "KR_RUNTIME_DIR"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

/// Takes out the profiles the record names, for one terminal application or for every one.
fn remove_profiles(
    paths: &HostPaths,
    record: &ProfileRecord,
    arguments: &TerminalProfileRemove,
    json: bool,
) -> Result<Completion> {
    let only = arguments
        .terminal
        .as_deref()
        .map(|text| {
            ProfileTerminal::from_id(text).ok_or_else(|| {
                CliError::Usage(Shown::said(
                    "the terminal application given is not one kr writes a profile for",
                ))
            })
        })
        .transpose()?;
    // The writers' lock and the permit for the record come before anything else is done, so a
    // release that reads the record at another version refuses the removal with nothing touched.
    let writers = (!arguments.dry_run)
        .then(|| crate::barrier::hold(paths))
        .transpose()?;
    let permit = writers
        .as_ref()
        .map(|writers| crate::barrier::permit(writers, &PROFILE_WRITTEN))
        .transpose()?;
    let home = &this_user()?;
    let watcher = watcher(paths);
    let results: Vec<(
        ProfileTerminal,
        std::result::Result<RemovalReport, CliError>,
    )> = if let Some(permit) = &permit {
        let held = record
            .hold(permit)
            .map_err(|error| record_failure(record, &error))?;
        let recorded = held
            .profiles()
            .map_err(|error| record_failure(record, &error))?;
        recorded
            .iter()
            .filter(|profile| only.is_none_or(|only| only == profile.terminal))
            .map(|profile| {
                let removed = terminal_profile::remove_reporting(&held, profile.terminal, home)
                    .map_err(|error| failure(&error, home))
                    .and_then(|(removed, ends)| {
                        match refusal_without_host(&removed, watcher, profile.terminal) {
                            Some(refusal) => Err(refusal),
                            None => Ok(RemovalReport::Did(removed, ends)),
                        }
                    });
                (profile.terminal, removed)
            })
            .collect()
    } else {
        let recorded = record
            .profiles()
            .map_err(|error| record_failure(record, &error))?;
        recorded
            .iter()
            .filter(|profile| only.is_none_or(|only| only == profile.terminal))
            .map(|profile| {
                let status =
                    terminal_profile::status(profile.terminal, home, Some(profile.clone()));
                (profile.terminal, Ok(RemovalReport::Would(Box::new(status))))
            })
            .collect()
    };
    if json {
        let mut failed = None;
        let documents = results
            .into_iter()
            .map(|(terminal, result)| {
                let document = Document::new().with("terminal", terminal.id());
                match result {
                    Ok(report) => report.json(document),
                    Err(error) => {
                        let document = document
                            .with("result", "failed")
                            .with("code", output::said(&error.code()))
                            .with("message", error.machine_message())
                            .with("exit_code", error.exit_code());
                        failed.get_or_insert(error);
                        document
                    }
                }
            })
            .collect::<Vec<_>>();
        output::document(
            &Document::new()
                .with("ok", failed.is_none())
                .with("dry_run", arguments.dry_run)
                .with("profiles", documents),
        );
        // The document is the result: a failure is reported by the exit status alone.
        return Ok(failed.map_or(Completion::Done, Completion::Reported));
    }
    if results.is_empty() {
        output::say(&Shown::said(
            "no terminal profile is recorded; nothing to remove",
        ));
    }
    let mut failed = None;
    for (terminal, result) in results {
        match result {
            Ok(report) => {
                output::say(&report.say(terminal));
                for end in report.ends_said(terminal) {
                    output::say(&end);
                }
            }
            Err(error) => {
                output::say(&shown!(
                    "{}: not removed, and the record keeps it: {}",
                    Shown::said(terminal.name()),
                    error.machine_message()
                ));
                failed.get_or_insert(error);
            }
        }
    }
    Ok(failed.map_or(Completion::Done, Completion::Reported))
}

/// What a removal, or a dry run of one, came to for one profile.
enum RemovalReport {
    /// What a removal would do, from the profile's state now.
    Would(Box<terminal_profile::Status>),
    /// What a removal did, and what became of each key of the default it put back.
    Did(Removed, Vec<KeyEnd>),
}

/// The word a script is given for what became of a key of the default.
const fn end_word(end: &KeyEnd) -> &'static str {
    match end {
        KeyEnd::Restored => "restored",
        KeyEnd::Cleared => "cleared",
        KeyEnd::TheirsKept => "theirs_kept",
        KeyEnd::EarlierGone(_) => "earlier_gone",
        KeyEnd::NotRestorable => "not_restorable",
    }
}

impl RemovalReport {
    /// What became of the keys of the default, each kind once and in the order they came.
    fn distinct_ends(&self) -> Vec<&KeyEnd> {
        let mut distinct: Vec<&KeyEnd> = Vec::new();
        if let Self::Did(_, ends) = self {
            for end in ends {
                if !distinct.iter().any(|seen| end_word(seen) == end_word(end)) {
                    distinct.push(end);
                }
            }
        }
        distinct
    }

    /// The lines that say what became of the default, one for each distinct end.
    fn ends_said(&self, terminal: ProfileTerminal) -> Vec<Shown> {
        let name = Shown::said(terminal.name());
        self.distinct_ends()
            .into_iter()
            .map(|end| match end {
                KeyEnd::Restored => shown!("  default: the earlier default of {} is back", name),
                KeyEnd::Cleared => shown!(
                    "  default: the setting of {} is as it was before the profile became the default",
                    name
                ),
                KeyEnd::TheirsKept => shown!(
                    "  default: the default of {} was changed since, so your choice stays",
                    name
                ),
                KeyEnd::EarlierGone(Some(_)) => shown!(
                    "  default: the earlier default of {} is gone, so another of its profiles is the default now",
                    name
                ),
                KeyEnd::EarlierGone(None) => shown!(
                    "  default: the earlier default of {} is gone, so its default setting was cleared",
                    name
                ),
                KeyEnd::NotRestorable => shown!(
                    "  default: the earlier default of {} was not known, so nothing was put back",
                    name
                ),
            })
            .collect()
    }

    /// A sentence for a person.
    fn say(&self, terminal: ProfileTerminal) -> Shown {
        let name = Shown::said(terminal.name());
        match self {
            Self::Would(status) => {
                let made = status
                    .recorded
                    .as_ref()
                    .is_some_and(RecordedProfile::made_the_default);
                let in_preferences = status
                    .recorded
                    .as_ref()
                    .is_some_and(|recorded| matches!(recorded.wrote, Wrote::Preferences(_)));
                match (status.standing, status.default) {
                    _ if !status.default_known => shown!(
                        "{}: whether the profile is the application's default could not be read; a \
                         removal would stop and keep the record",
                        name
                    ),
                    _ if terminal_profile::must_wait(terminal) && (made || in_preferences) => {
                        shown!(
                            "{} is running: would record the removal, which is made when it quits",
                            name
                        )
                    }
                    (_, true) if made => shown!(
                        "{}: would put the earlier default back, then remove the profile",
                        name
                    ),
                    (_, true) => shown!(
                        "{}: would leave the profile, which is the application's default",
                        name
                    ),
                    (Some(Standing::Matches), _) => shown!("{}: would remove the profile", name),
                    (Some(Standing::Missing), _) => {
                        shown!("{}: the profile is already gone; would forget it", name)
                    }
                    (Some(Standing::Unlisted), _) => shown!(
                        "{}: the profile is not in the application's list; would take out its settings",
                        name
                    ),
                    (Some(Standing::Unreadable), _) => shown!(
                        "{}: the profile could not be read; would take nothing out and keep the record",
                        name
                    ),
                    _ => shown!(
                        "{}: the profile was changed after kr wrote it; would leave it and forget it",
                        name
                    ),
                }
            }
            Self::Did(Removed::NotRecorded, _) => shown!("{}: no profile is recorded", name),
            Self::Did(Removed::Removed, _) => shown!("{}: removed the profile", name),
            Self::Did(Removed::AlreadyGone, _) => {
                shown!("{}: the profile was already gone", name)
            }
            Self::Did(Removed::Changed { left_at }, _) => shown!(
                "{}: left the profile at {}: it was changed after kr wrote it, so it is no longer \
                 kr's to remove",
                name,
                Shown::root(Path::new(left_at))
            ),
            Self::Did(Removed::Default, _) => shown!(
                "{}: left the profile, which is the application's default. Choose another default, \
                 then run this command again.",
                name
            ),
            Self::Did(Removed::Waiting, _) => shown!(
                "{} is running: the removal is recorded and is made when it quits; kr host \
                 terminal-profile status shows it, or run kr host terminal-profile apply once it \
                 has quit",
                name
            ),
        }
    }

    /// The same, for a script. What became of the keys of the default is a list of words, present
    /// only where a key was put back.
    fn json(&self, document: Document) -> Document {
        let ends: Vec<&str> = self.distinct_ends().into_iter().map(end_word).collect();
        let document = match self {
            Self::Would(status) => document.with("result", state_word(status)),
            Self::Did(Removed::NotRecorded, _) => document.with("result", "not_recorded"),
            Self::Did(Removed::Removed, _) => document.with("result", "removed"),
            Self::Did(Removed::AlreadyGone, _) => document.with("result", "already_gone"),
            Self::Did(Removed::Changed { left_at }, _) => document
                .with("result", "left_changed")
                .with("left", Asked::text(Request::TerminalProfile, left_at)),
            Self::Did(Removed::Default, _) => document.with("result", "left_default"),
            Self::Did(Removed::Waiting, _) => document.with("result", "pending"),
        };
        if ends.is_empty() {
            document
        } else {
            document.with("defaults", ends)
        }
    }
}

/// Whether a control daemon runs for this installation: the one that watches for a program to quit
/// and makes the change that waits for it.
fn host_runs(paths: &HostPaths) -> bool {
    crate::resolve::select(paths, None)
        .ok()
        .is_some_and(|environment| crate::host_stop::named_daemon(&environment.paths).is_some())
}

/// What a change that waits for a program to quit can count on from the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watcher {
    /// A host runs on this account's own roots and makes the change when the program quits.
    Makes,
    /// No host runs, and one started on this account's own roots makes the change.
    NoHost,
    /// No host runs, and the roots of this command are not the account's own: a host started with
    /// them makes no change either.
    NoHostOnSetRoots,
    /// A host runs on roots of its own, and its watch makes no change.
    OwnRoots,
}

/// What a change that waits can count on from a host, given whether one runs and whether the roots
/// this command is run with are the account's own: the host's watch runs the change only on those.
/// Where no host runs, nothing makes the change now, and a host started makes it only on those roots.
const fn watcher_of(host_runs: bool, own_roots: bool) -> Watcher {
    match (host_runs, own_roots) {
        (true, true) => Watcher::Makes,
        (true, false) => Watcher::OwnRoots,
        (false, true) => Watcher::NoHost,
        (false, false) => Watcher::NoHostOnSetRoots,
    }
}

/// What a change that waits can count on from the host of `paths`.
fn watcher(paths: &HostPaths) -> Watcher {
    watcher_of(host_runs(paths), paths.are_the_defaults())
}

/// The line `status` gives under a profile whose `what` (an install or a removal) waits for its
/// program to quit, by what the host of this account does about it.
fn pending_line(watcher: Watcher, terminal: ProfileTerminal, what: Shown) -> Shown {
    let name = Shown::said(terminal.name());
    match watcher {
        Watcher::Makes => shown!("  pending: applies when you quit {} ({})", name, what),
        Watcher::OwnRoots => shown!(
            "  pending: {} ({}) is not made by the host, which runs with roots of its own; once it \
             has quit, run kr host terminal-profile apply",
            name,
            what
        ),
        Watcher::NoHost => shown!(
            "  pending: {} ({}) is not made, for no KalaReach host runs; run kr host restart, and \
             the host makes it when {} quits, or once it has quit run kr host terminal-profile \
             apply",
            name,
            what,
            name
        ),
        Watcher::NoHostOnSetRoots => shown!(
            "  pending: {} ({}) is not made, for no KalaReach host runs, and a host that runs with \
             these roots makes no change that waits; once {} has quit, run kr host \
             terminal-profile apply",
            name,
            what,
            name
        ),
    }
}

/// The refusal of a removal that came to waiting for a program to quit when nothing would make it:
/// no host runs, or the host runs on roots of its own and makes no change that waits. The command
/// fails and says how to have the removal made. A person with this one terminal program has no place
/// to type `apply` once it has quit, so where no host runs on the account's own roots the first way
/// named needs none: start the host, which makes the change when the program quits. Where the roots
/// are set, a host makes no change, and `apply` with the same roots is the way. The removal stays
/// recorded, so that the host or `apply` has it to make.
fn refusal_without_host(
    removed: &Removed,
    watcher: Watcher,
    terminal: ProfileTerminal,
) -> Option<CliError> {
    if !matches!(removed, Removed::Waiting) {
        return None;
    }
    match watcher {
        Watcher::Makes => None,
        Watcher::NoHost => Some(CliError::Usage(shown!(
            "{} is running and no KalaReach host runs to make the removal when it quits: the \
             removal is recorded. Run kr host restart, and the host makes it when {} quits; or \
             quit {} and run kr host terminal-profile apply in another terminal application or \
             an SSH login",
            Shown::said(terminal.name()),
            Shown::said(terminal.name()),
            Shown::said(terminal.name())
        ))),
        Watcher::NoHostOnSetRoots => Some(CliError::Usage(shown!(
            "{} is running and no KalaReach host runs, and a host that runs with these roots makes \
             no change when {} quits: the removal is recorded. Quit {} and run kr host \
             terminal-profile apply, in another terminal application or an SSH login, with the \
             same roots",
            Shown::said(terminal.name()),
            Shown::said(terminal.name()),
            Shown::said(terminal.name())
        ))),
        Watcher::OwnRoots => Some(CliError::Usage(shown!(
            "{} is running, and the KalaReach host runs with roots of its own, so it makes no \
             change when {} quits: the removal is recorded. Quit {} and run kr host \
             terminal-profile apply, in another terminal application or an SSH login, with the \
             same roots",
            Shown::said(terminal.name()),
            Shown::said(terminal.name()),
            Shown::said(terminal.name())
        ))),
    }
}

/// What a failure of the record says: where it is, and what to do about one that is not a record.
fn record_failure(record: &ProfileRecord, error: &RecordError) -> CliError {
    match error {
        RecordError::Store(error) => CliError::Other(shown!(
            "the record of the terminal profiles kr host terminal-profile wrote, {}: {}",
            Shown::root(record.path()),
            Shown::ipc(error)
        )),
        RecordError::NotARecord => CliError::Other(shown!(
            "{} is not a record of terminal profiles this build reads; move it aside, and kr host \
             terminal-profile records the profiles it writes again",
            Shown::root(record.path())
        )),
        RecordError::Later { found } => CliError::Other(shown!(
            "{} is a record of format {}, which a later release of kr wrote and this one does not \
             read; it was left as it was",
            Shown::root(record.path()),
            *found
        )),
        RecordError::Barred(refused) => CliError::from(refused),
    }
}

/// Says why a profile was not written or taken out.
fn failure(error: &ProfileError, home: &ProfileHome) -> CliError {
    match error {
        ProfileError::NotInstalled(terminal) => {
            let installed: Vec<Shown> = ProfileTerminal::on_this_platform()
                .iter()
                .filter(|other| terminal_profile::is_present(**other, home))
                .map(|other| Shown::said(other.name()))
                .collect();
            if installed.is_empty() {
                CliError::TerminalUnavailable(shown!(
                    "{} is not installed here, and none of the terminal applications kr writes a \
                     profile for is; nothing was written",
                    Shown::said(terminal.name())
                ))
            } else {
                CliError::TerminalUnavailable(shown!(
                    "{} is not installed here; installed: {}; nothing was written",
                    Shown::said(terminal.name()),
                    Shown::joined(installed, ", ")
                ))
            }
        }
        ProfileError::NotOnThisPlatform(terminal) => CliError::Usage(shown!(
            "{} has no profile this platform writes",
            Shown::said(terminal.name())
        )),
        ProfileError::Foreign { place } => CliError::Usage(shown!(
            "{} is there and kr did not write it, so it was left alone and nothing was written",
            Shown::root(place)
        )),
        ProfileError::Changed { place } => CliError::Usage(shown!(
            "{} was changed after kr wrote it, so it is no longer kr's to replace; nothing was \
             written. Remove it with kr host terminal-profile remove, which leaves it as it is \
             now, or move it aside",
            Shown::root(place)
        )),
        ProfileError::KonsoleExpands { word } => CliError::Usage(shown!(
            "Konsole expands a $ and a leading ~ in a profile's command, so it cannot run {}; \
             nothing was written",
            Shown::root(word)
        )),
        ProfileError::Outside(terminal) => CliError::Usage(shown!(
            "the record names {}'s profile outside the home this run is confined to, so it was \
             left alone and nothing was written",
            Shown::said(terminal.name())
        )),
        ProfileError::RecordedElsewhere { terminal, recorded } => CliError::Usage(shown!(
            "the record names {}'s profile at {}, not where this install writes it; run kr host \
             terminal-profile remove first",
            Shown::said(terminal.name()),
            Shown::root(recorded)
        )),
        ProfileError::RecordedOtherwise(terminal) => CliError::Usage(shown!(
            "the record names {}'s profile as another kind of write than this platform makes; \
             run kr host terminal-profile remove first",
            Shown::said(terminal.name())
        )),
        ProfileError::NoProfiles(terminal) => CliError::Usage(shown!(
            "{}'s preferences hold no profile to copy, so there is nothing to base the KalaReach \
             profile on; open {} once and run this again. Nothing was written",
            Shown::said(terminal.name()),
            Shown::said(terminal.name())
        )),
        ProfileError::ToolMissing(terminal) => CliError::Usage(shown!(
            "{} keeps its profiles in the settings database, and gsettings is not installed; \
             nothing was written",
            Shown::said(terminal.name())
        )),
        ProfileError::ToolFailed { terminal, status } => {
            let tool = if *terminal == ProfileTerminal::AppleTerminal {
                "defaults or plutil"
            } else {
                "gsettings"
            };
            CliError::Other(match status {
                Some(status) => shown!(
                    "{} failed (exit status {}) while kr read or wrote {}'s profile",
                    Shown::said(tool),
                    *status,
                    Shown::said(terminal.name())
                ),
                None => shown!(
                    "{} failed or gave no answer while kr read or wrote {}'s profile; what is \
                     recorded is kept",
                    Shown::said(tool),
                    Shown::said(terminal.name())
                ),
            })
        }
        ProfileError::DefaultUnknown { terminal, place } => CliError::Other(shown!(
            "{} does not read, so which profile {} opens by default is not known and the profile \
             was left; correct or move aside that file, and run this again",
            Shown::root(place),
            Shown::said(terminal.name())
        )),
        ProfileError::SchemaAbsent(terminal) => CliError::Usage(shown!(
            "{}'s settings schema is not installed, so its profiles cannot be read or written, and \
             what was recorded is kept; install the application again to run this, or take the \
             profile's settings out of the settings database by hand",
            Shown::said(terminal.name())
        )),
        ProfileError::NoDefaultProfile(terminal) => CliError::Usage(shown!(
            "{} has no default profile in its list of profiles, and a profile written into a list \
             like that could become its default; open {} once, then run this again; nothing was \
             written",
            Shown::said(terminal.name()),
            Shown::said(terminal.name())
        )),
        ProfileError::ForeignProfile(terminal) => CliError::Usage(shown!(
            "{} has a profile named KalaReach that kr did not write, which would make choosing it \
             by name ambiguous; nothing was written",
            Shown::said(terminal.name())
        )),
        ProfileError::NotPersisted(terminal) => CliError::Usage(shown!(
            "{}'s settings did not keep what kr wrote or reset, which is what a session with no \
             settings service does; run this in a desktop session. What kr could not put back is \
             kept in its record, and kr host terminal-profile remove takes it out",
            Shown::said(terminal.name())
        )),
        ProfileError::Changing(terminal) => CliError::Other(shown!(
            "{}'s profile changed while kr was writing it, so kr stopped; what is recorded is \
             kept, and running this again tries again",
            Shown::said(terminal.name())
        )),
        ProfileError::ListBusy(terminal) => CliError::Other(shown!(
            "{}'s list of profiles changed each time kr tried to write it, so whether the profile is \
             in it is not known: kr host terminal-profile status says, and running this again \
             tries again",
            Shown::said(terminal.name())
        )),
        ProfileError::Io { place, source } => {
            CliError::Other(shown!("{}: {}", Shown::root(place), Shown::io(source)))
        }
        ProfileError::Record(error) => CliError::Other(match error {
            RecordError::Store(error) => shown!(
                "the record of the terminal profiles kr host terminal-profile wrote: {}",
                Shown::ipc(error)
            ),
            RecordError::NotARecord | RecordError::Later { .. } => Shown::said(
                "the record of the terminal profiles kr host terminal-profile wrote cannot be used",
            ),
            RecordError::Barred(refused) => return CliError::from(refused),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use kr_shell_integration::host::terminal_profile::defaults::{Defaulting, KeyEnd, NoDefault};
    use kr_shell_integration::host::terminal_profile::record::{
        DefaultPlace, DefaultWrite, EarlierDefault, FileWrote, Pending, PreferencesWrote,
        RecordedProfile, Wrote,
    };
    use kr_shell_integration::host::terminal_profile::{Standing, Status};

    use super::{
        ARGUMENTS, Document, HELD_ARGUMENTS, Made, ProfileTerminal, RemovalReport, Removed, Shown,
        UNDO_LEAD_IN, Watcher, command_shown, command_words, entry_waits_for_its_first_write,
        options_of, pending_line, pending_words, plain_window_for, refusal_without_host,
        status_line, undo_of, watcher_of, where_to_open, written_arguments,
    };

    /// Terminal's record with the entry not yet written: an install that waits for the program.
    fn waiting_terminal(pending: Option<Pending>, standing: Standing) -> Status {
        let mut recorded = entry(ProfileTerminal::AppleTerminal);
        recorded.wrote = Wrote::Preferences(PreferencesWrote {
            domain: "com.apple.Terminal".to_owned(),
            key: "Window Settings".to_owned(),
            entry: "KalaReach".to_owned(),
            canonical: String::new(),
            earlier: None,
        });
        recorded.pending = pending;
        Status {
            terminal: ProfileTerminal::AppleTerminal,
            present: true,
            recorded: Some(recorded),
            standing: Some(standing),
            foreign: false,
            default: false,
            default_known: true,
        }
    }

    /// Terminal's entry that waits for its first write is not "gone" and is not "not as kr wrote it":
    /// the line says it is written when the program quits. Any other missing entry keeps its words.
    #[test]
    fn an_entry_that_waits_for_its_first_write_is_not_said_to_be_gone() {
        let waiting = waiting_terminal(Some(Pending::Install), Standing::Missing);
        assert!(entry_waits_for_its_first_write(&waiting));
        let said = status_line(&waiting);
        assert!(
            said.as_str()
                .contains("the profile is written when Terminal quits"),
            "{said}"
        );
        assert!(!said.as_str().contains("is gone"), "{said}");
        for gone in [
            waiting_terminal(None, Standing::Missing),
            waiting_terminal(Some(Pending::Remove), Standing::Missing),
            waiting_terminal(Some(Pending::Install), Standing::Matches),
        ] {
            assert!(!entry_waits_for_its_first_write(&gone));
        }
        let gone = status_line(&waiting_terminal(None, Standing::Missing));
        assert!(
            gone.as_str().contains("the profile kr wrote is gone"),
            "{gone}"
        );
    }

    /// The line above the undo commands says to quit the program first: a program that runs writes
    /// its settings again when it quits, and puts the profile back as the default.
    #[test]
    fn the_line_above_the_undo_commands_says_to_quit_the_program_first() {
        assert!(
            UNDO_LEAD_IN.contains("with the program quit first"),
            "{UNDO_LEAD_IN}"
        );
        assert!(UNDO_LEAD_IN.contains("with no kr"), "{UNDO_LEAD_IN}");
    }

    /// `status` gives the commands that put the earlier default back where the profile is the
    /// default, or where that could not be read. A default that the person moved to another profile
    /// is theirs, and the commands would take it back.
    #[test]
    fn the_commands_that_put_the_earlier_default_back_are_given_where_the_profile_is_the_default() {
        let mut made = waiting_terminal(None, Standing::Matches);
        made.recorded
            .as_mut()
            .expect("the record is there")
            .defaults = vec![DefaultWrite {
            place: DefaultPlace {
                holder: "com.apple.Terminal".to_owned(),
                section: None,
                key: "Default Window Settings".to_owned(),
            },
            was: EarlierDefault::Value("Pro".to_owned()),
            wrote: "KalaReach".to_owned(),
            name: None,
        }];
        let line = "defaults write com.apple.Terminal 'Default Window Settings' -string Pro";

        made.default = true;
        assert_eq!(undo_of(&made), [line], "the profile is the default");
        made.default = false;
        assert!(
            undo_of(&made).is_empty(),
            "the default was read and is another profile"
        );
        made.default_known = false;
        assert_eq!(
            undo_of(&made),
            [line],
            "whether it is the default could not be read"
        );
    }

    /// An entry of the record for `terminal`: what a window of it runs and what it wrote do not
    /// matter to the words that name a way out.
    fn entry(terminal: ProfileTerminal) -> RecordedProfile {
        RecordedProfile {
            terminal,
            command: Vec::new(),
            wrote: Wrote::File(FileWrote::intending(Path::new("/profile"), "", &[])),
            defaults: Vec::new(),
            pending: None,
        }
    }

    /// The general words that end the way out every time, with or without an entry.
    const GENERAL: &str = "that is not a KalaReach session, such as an SSH login";

    /// With no entry the way out is the general words alone, and names no program.
    #[test]
    fn a_way_out_with_no_entry_is_the_general_words_alone() {
        let said = plain_window_for(&[]);
        assert_eq!(
            said.as_str(),
            "a terminal of this account that is not a KalaReach session, such as an SSH login"
        );
        for terminal in ProfileTerminal::ALL {
            assert!(!said.as_str().contains(terminal.name()), "{said}");
        }
    }

    /// An entry names where its program opens a window of another profile, and the general words
    /// still end the line.
    #[test]
    fn a_way_out_names_each_program_with_an_entry_and_ends_in_the_general_words() {
        for terminal in ProfileTerminal::ALL {
            let said = plain_window_for(&[entry(terminal)]);
            assert!(
                said.as_str()
                    .starts_with("a window of a profile other than KalaReach ("),
                "{said}"
            );
            assert!(said.as_str().contains(where_to_open(terminal)), "{said}");
            assert!(said.as_str().ends_with(GENERAL), "{said}");
            for other in ProfileTerminal::ALL
                .into_iter()
                .filter(|other| *other != terminal)
            {
                assert!(
                    !said.as_str().contains(where_to_open(other)),
                    "{terminal:?} names {other:?}: {said}"
                );
            }
        }
        let two = plain_window_for(&[
            entry(ProfileTerminal::Konsole),
            entry(ProfileTerminal::Iterm2),
        ]);
        assert_eq!(
            two.as_str(),
            format!(
                "a window of a profile other than KalaReach ({}; {}), or any other terminal of \
                 this account {GENERAL}",
                where_to_open(ProfileTerminal::Iterm2),
                where_to_open(ProfileTerminal::Konsole),
            ),
            "the programs are named in the order they are listed in"
        );
    }

    /// The command of Windows Terminal's profile keeps the hold; every other application's ends in
    /// the person's shell.
    #[test]
    fn only_windows_terminal_keeps_the_hold_on_failure() {
        for terminal in ProfileTerminal::ALL {
            let wanted = if terminal == ProfileTerminal::WindowsTerminal {
                HELD_ARGUMENTS
            } else {
                ARGUMENTS
            };
            assert_eq!(options_of(terminal), wanted, "{terminal:?}");
        }
        assert_eq!(ARGUMENTS, ["new", "--attach", "--or-shell"]);
        assert_eq!(HELD_ARGUMENTS, ["new", "--attach", "--hold-on-failure"]);
    }

    /// A profile that an earlier release wrote for every application keeps its command shown whole
    /// until it is written again, and a command of another kind is shown as one.
    #[test]
    fn a_command_this_or_an_earlier_release_wrote_is_shown_whole() {
        for written in [ARGUMENTS, HELD_ARGUMENTS] {
            let command: Vec<String> = std::iter::once("/opt/kr/kr")
                .chain(written)
                .map(str::to_owned)
                .collect();
            assert_eq!(
                command_shown(&command).as_str(),
                format!("/opt/kr/kr {}", written.join(" "))
            );
            assert_eq!(command_words(&command).len(), 4);
            assert_eq!(written_arguments(&command[1..]), Some(written));
        }
        let other: Vec<String> = ["/opt/kr/kr", "new", "--attach"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(command_shown(&other).as_str(), "a command of another kind");
        assert!(command_words(&other).is_empty());
        assert_eq!(command_shown(&[]).as_str(), "a command of another kind");
    }

    // An edited default stays in place even after the user chooses another default.
    #[test]
    fn removing_a_default_suggests_a_retry_without_promising_removal() {
        let report = RemovalReport::Did(Removed::Default, Vec::new());
        for terminal in ProfileTerminal::ALL {
            assert_eq!(
                report.say(terminal).as_str(),
                format!(
                    "{}: left the profile, which is the application's default. Choose another \
                     default, then run this command again.",
                    terminal.name()
                )
            );
        }
        let result = report.json(Document::new()).json();
        assert_eq!(result, serde_json::json!({"result": "left_default"}));
    }

    /// An install reports the default as made where the key names the profile, as waiting where the
    /// program runs, and as not made with the gate's own word where a gate holds it back; a dry run
    /// reports none of them.
    #[test]
    fn an_install_reports_the_default_as_made_waiting_or_held_back() {
        assert_eq!(
            Made::of(Defaulting::Made),
            Made {
                default: true,
                ..Made::default()
            }
        );
        assert_eq!(Made::of(Defaulting::Already), Made::of(Defaulting::Made));
        assert_eq!(
            Made::of(Defaulting::Waits),
            Made {
                pending: true,
                ..Made::default()
            }
        );
        for gate in NoDefault::ALL {
            let made = Made::of(Defaulting::Not(gate));
            assert!(!made.default && !made.pending, "{gate:?}");
            assert_eq!(made.no_default, Some(gate));
        }
        assert_eq!(
            Made::default(),
            Made {
                default: false,
                pending: false,
                profile_waits: false,
                no_default: None,
            }
        );
    }

    /// Where a removal waits for a program and no host runs to make it, the command refuses and
    /// names the ways: start the host, which needs no place to type once the program has quit, or
    /// quit the program and apply from another terminal application or an SSH login. Anything else
    /// is no refusal.
    #[test]
    fn a_removal_that_waits_with_no_host_is_refused_and_names_the_way() {
        for terminal in ProfileTerminal::ALL {
            let refusal = refusal_without_host(&Removed::Waiting, Watcher::NoHost, terminal)
                .expect("a refusal where no host runs");
            let said = refusal.machine_message();
            assert!(
                said.as_str().contains(&format!(
                    "Run kr host restart, and the host makes it when {} quits",
                    terminal.name()
                )),
                "the first way needs no place to type: {said}"
            );
            assert!(
                said.as_str()
                    .contains("in another terminal application or an SSH login"),
                "the second way says where to type it: {said}"
            );
            assert!(
                said.as_str().contains("kr host terminal-profile apply"),
                "{said}"
            );
            assert!(
                refusal_without_host(&Removed::Waiting, Watcher::Makes, terminal).is_none(),
                "a host runs and makes it"
            );
            for removed in [
                Removed::NotRecorded,
                Removed::Removed,
                Removed::AlreadyGone,
                Removed::Default,
            ] {
                for watcher in [
                    Watcher::NoHost,
                    Watcher::NoHostOnSetRoots,
                    Watcher::OwnRoots,
                ] {
                    assert!(
                        refusal_without_host(&removed, watcher, terminal).is_none(),
                        "{removed:?} waits for nothing"
                    );
                }
            }
        }
    }

    /// Where a host runs on roots of its own, its watch makes no change that waits: the removal is
    /// refused as recorded, and the words do not promise that the host makes it. They name `apply`,
    /// and no restart, which would run the host on the same roots again.
    #[test]
    fn a_removal_that_waits_where_the_host_has_roots_of_its_own_is_not_promised_to_the_host() {
        for terminal in ProfileTerminal::ALL {
            let refusal = refusal_without_host(&Removed::Waiting, Watcher::OwnRoots, terminal)
                .expect("a refusal where the host's watch makes nothing");
            let said = refusal.machine_message();
            assert!(
                said.as_str().contains("roots of its own"),
                "the words give the reason: {said}"
            );
            assert!(
                said.as_str().contains("kr host terminal-profile apply"),
                "the way is the command: {said}"
            );
            assert!(
                !said.as_str().contains("the host makes it") && !said.as_str().contains("restart"),
                "no promise of the host: {said}"
            );
        }
    }

    /// Where no host runs and the roots are set, a host that runs with them makes no change either:
    /// the removal is refused as recorded, and the words do not promise that a restart makes it.
    /// They name `apply` with the same roots.
    #[test]
    fn a_removal_that_waits_with_no_host_on_set_roots_is_not_promised_to_a_restart() {
        for terminal in ProfileTerminal::ALL {
            let refusal =
                refusal_without_host(&Removed::Waiting, Watcher::NoHostOnSetRoots, terminal)
                    .expect("a refusal where nothing makes the removal");
            let said = refusal.machine_message();
            assert!(
                said.as_str().contains("no KalaReach host runs")
                    && said.as_str().contains("a host that runs with these roots"),
                "the words give the reason: {said}"
            );
            assert!(
                said.as_str().contains("kr host terminal-profile apply")
                    && said.as_str().contains("with the same roots"),
                "the way is the command, with the same roots: {said}"
            );
            assert!(
                !said.as_str().contains("the host makes it") && !said.as_str().contains("restart"),
                "no promise of a restart: {said}"
            );
        }
    }

    /// What a change that waits can count on from the host, by whether a host runs and whether the
    /// roots the command runs with are the account's own: the host's watch makes the change only on
    /// those roots, and where no host runs nothing makes it now, so that a host started makes it
    /// only on those roots.
    #[test]
    fn a_change_that_waits_counts_on_the_host_only_where_one_runs_on_the_accounts_own_roots() {
        assert_eq!(watcher_of(true, true), Watcher::Makes);
        assert_eq!(watcher_of(true, false), Watcher::OwnRoots);
        assert_eq!(watcher_of(false, true), Watcher::NoHost);
        assert_eq!(watcher_of(false, false), Watcher::NoHostOnSetRoots);
    }

    /// Every state a change that waits can find the host in.
    const STATES: [Watcher; 4] = [
        Watcher::Makes,
        Watcher::NoHost,
        Watcher::NoHostOnSetRoots,
        Watcher::OwnRoots,
    ];

    /// Checks that a line about a change that waits carries the words of `watcher`'s state and none
    /// of another state's: `makes` is what the line says where the host makes the change.
    fn says_only_what_the_state_of_the_host_says(watcher: Watcher, makes: &str, said: &str) {
        let (own, others): (&[&str], &[&str]) = match watcher {
            Watcher::Makes => (
                &[makes],
                &[
                    "roots of its own",
                    "no KalaReach host runs",
                    "kr host restart",
                    "with these roots",
                ],
            ),
            Watcher::OwnRoots => (
                &["roots of its own", "kr host terminal-profile apply"],
                &[
                    "no KalaReach host runs",
                    "kr host restart",
                    "with these roots",
                    makes,
                ],
            ),
            Watcher::NoHost => (
                &[
                    "no KalaReach host runs",
                    "kr host restart",
                    "kr host terminal-profile apply",
                ],
                &["roots of its own", "with these roots", makes],
            ),
            Watcher::NoHostOnSetRoots => (
                &[
                    "no KalaReach host runs",
                    "with these roots",
                    "kr host terminal-profile apply",
                ],
                &["roots of its own", "kr host restart", makes],
            ),
        };
        for words in own {
            assert!(said.contains(words), "{watcher:?} says {words:?}: {said}");
        }
        for words in others {
            assert!(
                !said.contains(words),
                "{watcher:?} does not say {words:?}: {said}"
            );
        }
    }

    /// The line `status` gives under a profile whose install or removal waits for its program says,
    /// in each of the four states of the host, what the host does about it and no other state's
    /// words. A host on the account's own roots makes the change; a host on roots of its own does
    /// not, and `apply` is the way; with no host, `kr host restart` is the first way and `apply` the
    /// second, and where the roots are set a restart is no way, and `apply` is the only one.
    #[test]
    fn the_pending_line_of_status_says_what_the_host_does_in_each_of_its_four_states() {
        for terminal in ProfileTerminal::ALL {
            let name = terminal.name();
            for what in ["install", "removal"] {
                for watcher in STATES {
                    let line = pending_line(watcher, terminal, Shown::said(what));
                    let said = line.as_str();
                    assert!(
                        said.starts_with("  pending: ") && said.contains(name),
                        "{watcher:?}: {said}"
                    );
                    assert!(said.contains(&format!("({what})")), "{watcher:?}: {said}");
                    says_only_what_the_state_of_the_host_says(
                        watcher,
                        "applies when you quit",
                        said,
                    );
                }
                assert_eq!(
                    pending_line(Watcher::Makes, terminal, Shown::said(what)).as_str(),
                    format!("  pending: applies when you quit {name} ({what})")
                );
            }
        }
    }

    /// The line an install gives under a default that waits for its program says the same, state by
    /// state; and the state of the host says nothing where no default waits.
    #[test]
    fn the_install_line_of_a_default_that_waits_says_what_the_host_does_in_each_of_its_four_states()
    {
        let waits = Made::of(Defaulting::Waits);
        for terminal in ProfileTerminal::ALL {
            let name = terminal.name();
            for watcher in STATES {
                let line = waits
                    .line(terminal, || watcher)
                    .expect("a line where the default waits");
                let said = line.as_str();
                assert!(
                    said.starts_with(&format!("  default: {name} is running")),
                    "{watcher:?}: {said}"
                );
                says_only_what_the_state_of_the_host_says(watcher, "is made when it quits", said);
            }

            let alike = |made: Made| -> Vec<Option<String>> {
                STATES
                    .iter()
                    .map(|watcher| {
                        made.line(terminal, || *watcher)
                            .map(|line| line.as_str().to_owned())
                    })
                    .collect()
            };
            let made = alike(Made::of(Defaulting::Made));
            assert!(made.windows(2).all(|pair| pair[0] == pair[1]), "{made:?}");
            assert!(
                made[0]
                    .as_deref()
                    .is_some_and(|said| said.contains("opens the KalaReach profile")),
                "{made:?}"
            );
            for gate in NoDefault::ALL {
                let refused = alike(Made::of(Defaulting::Not(gate)));
                assert!(
                    refused.windows(2).all(|pair| pair[0] == pair[1]),
                    "{gate:?}: {refused:?}"
                );
                assert!(
                    refused[0]
                        .as_deref()
                        .is_some_and(|said| said.starts_with("  default: not made: ")),
                    "{gate:?}: {refused:?}"
                );
            }
            assert_eq!(alike(Made::default()), vec![None; STATES.len()]);

            // The host is read only where a default waits.
            let unread = || -> Watcher { panic!("the host is read where no default waits") };
            assert!(Made::of(Defaulting::Made).line(terminal, unread).is_some());
            assert!(Made::default().line(terminal, unread).is_none());
            for gate in NoDefault::ALL {
                assert!(
                    Made::of(Defaulting::Not(gate))
                        .line(terminal, unread)
                        .is_some(),
                    "{gate:?}"
                );
            }
        }
    }

    /// `kr host stop` and `kr host restart` name each program that has a change pending, in the
    /// order the programs are listed in, and say nothing where none has.
    #[test]
    fn the_stop_names_each_program_with_a_change_pending_and_no_other() {
        let waiting = |terminal, pending| RecordedProfile {
            pending,
            ..entry(terminal)
        };
        assert!(pending_words(&[]).is_none(), "no entry");
        assert!(
            pending_words(&[entry(ProfileTerminal::Konsole)]).is_none(),
            "an entry with no change waiting"
        );
        let one = pending_words(&[
            entry(ProfileTerminal::Iterm2),
            waiting(ProfileTerminal::Konsole, Some(Pending::Remove)),
        ])
        .expect("a change waits");
        assert_eq!(
            one.as_str(),
            "a terminal profile change is pending for Konsole; do not remove kr until kr host \
             terminal-profile status shows none"
        );
        let two = pending_words(&[
            waiting(ProfileTerminal::Konsole, Some(Pending::Install)),
            waiting(ProfileTerminal::Iterm2, Some(Pending::Remove)),
        ])
        .expect("two changes wait");
        assert!(
            two.as_str()
                .contains("pending for iTerm2, Konsole; do not remove kr"),
            "{two}"
        );
    }

    /// Each distinct end of a key is said once, in the order they came, and the script's list holds
    /// the same words; a removal that put no key back says none.
    #[test]
    fn the_ends_of_the_keys_are_said_once_each() {
        let report = RemovalReport::Did(
            Removed::Removed,
            vec![
                KeyEnd::Restored,
                KeyEnd::Restored,
                KeyEnd::TheirsKept,
                KeyEnd::EarlierGone(None),
                KeyEnd::EarlierGone(Some("another".to_owned())),
            ],
        );
        let said = report.ends_said(ProfileTerminal::AppleTerminal);
        assert_eq!(said.len(), 3, "{said:?}");
        assert_eq!(
            said[0].as_str(),
            "  default: the earlier default of Terminal is back"
        );
        assert_eq!(
            said[1].as_str(),
            "  default: the default of Terminal was changed since, so your choice stays"
        );
        let document = report.json(Document::new()).json();
        assert_eq!(
            document,
            serde_json::json!({
                "result": "removed",
                "defaults": ["restored", "theirs_kept", "earlier_gone"]
            })
        );
        let none = RemovalReport::Did(Removed::Removed, Vec::new());
        assert!(none.ends_said(ProfileTerminal::Konsole).is_empty());
        assert_eq!(
            none.json(Document::new()).json(),
            serde_json::json!({"result": "removed"}),
            "no key was put back: no `defaults` member"
        );
    }
}
