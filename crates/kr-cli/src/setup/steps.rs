//! The steps of `kr setup` and the seam they work through.
//!
//! A step reads what is already done and does what is left through the [`Surface`]: the one place
//! that talks to the person and runs this program's own commands. The run asks once, before the
//! first step (`opening`); no step asks. A later part adds a step by adding a [`Step`], a [`Call`]
//! for each command it runs and an arm of `run_step`; nothing here changes shape.

use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_client::services::account::{ACCOUNT_ORIGIN, RELAY_LEASE_SCOPE};
use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::configuration::{ControllerStartup, DocumentState};
use kr_protocol::skill::{AgentTarget, UnfinishedInstallation};
use kr_shell_integration::host::startup::HomeLayout;
use kr_shell_integration::host::terminal_profile::ProfileTerminal;
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};

use super::course::{Course, Go};
use super::plan::{Outcome, Plan, Record, Step, Words};
use super::start::Machine;
use super::{login, path, start, terminals};
use crate::account::no_display_sentence;
use crate::error::CliError;
use crate::service_manager::State;
use crate::update_notice;

/// An agent that setup offers to connect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    /// Claude Code, the program `claude`.
    ClaudeCode,
    /// Codex, the program `codex`.
    Codex,
}

impl Agent {
    /// Every agent setup offers to connect.
    pub const ALL: [Self; 2] = [Self::ClaudeCode, Self::Codex];

    /// The name `kr skill` takes for the agent.
    #[must_use]
    pub const fn id(self) -> &'static str {
        self.skill_target().as_str()
    }

    const fn skill_target(self) -> AgentTarget {
        match self {
            Self::ClaudeCode => AgentTarget::ClaudeCode,
            Self::Codex => AgentTarget::Codex,
        }
    }

    /// The program that shows the agent is installed.
    #[must_use]
    pub const fn program(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
        }
    }

    /// What the agent is called to the person.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// One command of this program that a step runs. Each step runs the fixed argument list of its
/// own call, and no argument comes from anywhere that was not checked.
#[derive(Clone, PartialEq, Eq)]
pub enum Call {
    /// `kr shell status --json`.
    ShellStatus,
    /// `kr shell install`.
    ShellInstall,
    /// `kr host startup --json`.
    StartupShow,
    /// `kr host startup --set standalone`.
    StartupStandalone,
    /// `kr host network --join`.
    NetworkJoin,
    /// `kr host network --json`.
    NetworkShow,
    /// `kr skill status` for an agent, at user scope.
    SkillStatus(Agent),
    /// `kr skill install` for an agent, at user scope.
    SkillInstall(Agent),
    /// `kr pair`: the guided pairing, which the person answers at the keyboard.
    Pair,
    /// `kr device list --json`: the devices paired with this host.
    DeviceList,
    /// `kr account show --json`.
    AccountShow,
    /// `kr account sign-in`: prints the address that the person opens in a browser, and opens it.
    AccountSignIn,
    /// `kr host restart`.
    Restart,
    /// `kr host power --json`.
    PowerShow,
    /// `kr host power --set mains_only`.
    PowerMains,
    /// `kr host login-item status --json`.
    LoginItemStatus,
    /// `kr host login-item install`.
    LoginItemInstall,
    /// `kr host startup --set service --boot`.
    StartupBoot,
    /// `kr host linger --json`.
    LingerStatus,
    /// `kr host linger --enable --json`.
    LingerEnable,
    /// `kr host terminal-profile status --json`.
    TerminalProfileStatus,
    /// `kr host terminal-profile install <terminal> --json`, for one terminal program.
    TerminalProfileInstall(ProfileTerminal),
}

kr_client::debug_as_name!(Call);

/// The command that installs the profile of `terminal`, as a person types it.
const fn install_command(terminal: ProfileTerminal) -> &'static str {
    match terminal {
        ProfileTerminal::Iterm2 => "kr host terminal-profile install iterm2",
        ProfileTerminal::AppleTerminal => "kr host terminal-profile install apple-terminal",
        ProfileTerminal::GnomeTerminal => "kr host terminal-profile install gnome-terminal",
        ProfileTerminal::Ptyxis => "kr host terminal-profile install ptyxis",
        ProfileTerminal::Konsole => "kr host terminal-profile install konsole",
        ProfileTerminal::WindowsTerminal => "kr host terminal-profile install windows-terminal",
    }
}

impl Call {
    /// How long setup lets the command run before it ends it: the install of a terminal profile
    /// has room for its trial session, every other command the one bound of a command.
    #[must_use]
    pub const fn bound(&self) -> Duration {
        match self {
            Self::TerminalProfileInstall(_) => super::TERMINAL_INSTALL_BOUND,
            _ => super::COMMAND_BOUND,
        }
    }

    /// The arguments of the command, after the program's own name.
    #[must_use]
    pub fn arguments(&self) -> Vec<&str> {
        match self {
            Self::ShellStatus => vec!["shell", "status", "--json"],
            Self::ShellInstall => vec!["shell", "install"],
            Self::StartupShow => vec!["host", "startup", "--json"],
            Self::StartupStandalone => vec!["host", "startup", "--set", "standalone"],
            Self::NetworkJoin => vec!["host", "network", "--join"],
            Self::NetworkShow => vec!["host", "network", "--json"],
            Self::SkillStatus(agent) => {
                vec![
                    "skill",
                    "status",
                    "--agent",
                    agent.id(),
                    "--scope",
                    "user",
                    "--json",
                ]
            }
            Self::SkillInstall(agent) => {
                vec![
                    "skill",
                    "install",
                    "--from-setup",
                    "--agent",
                    agent.id(),
                    "--scope",
                    "user",
                    "--json",
                ]
            }
            Self::Pair => vec!["pair"],
            Self::DeviceList => vec!["device", "list", "--json"],
            Self::AccountShow => vec!["account", "show", "--json"],
            Self::AccountSignIn => vec!["account", "sign-in", "--json"],
            Self::Restart => vec!["host", "restart"],
            Self::PowerShow => vec!["host", "power", "--json"],
            Self::PowerMains => vec!["host", "power", "--set", "mains_only"],
            Self::LoginItemStatus => vec!["host", "login-item", "status", "--json"],
            Self::LoginItemInstall => vec!["host", "login-item", "install"],
            Self::StartupBoot => vec!["host", "startup", "--set", "service", "--boot"],
            Self::LingerStatus => vec!["host", "linger", "--json"],
            Self::LingerEnable => vec!["host", "linger", "--enable", "--json"],
            Self::TerminalProfileStatus => vec!["host", "terminal-profile", "status", "--json"],
            Self::TerminalProfileInstall(terminal) => {
                vec![
                    "host",
                    "terminal-profile",
                    "install",
                    terminal.id(),
                    "--json",
                ]
            }
        }
    }

    /// Whether the command prints a JSON document that the run reads. Such a command's output is
    /// never summary lines for the person: every run holds it, and a step reads it.
    #[must_use]
    pub fn prints_a_document(&self) -> bool {
        self.arguments().contains(&"--json")
    }

    /// The command that shows the state that this call reads, or, for a call that changes
    /// something, the command that does it: what a step names where it could not read.
    #[must_use]
    pub const fn shows(&self) -> &'static str {
        match self {
            Self::ShellStatus => "kr shell status",
            Self::StartupShow => "kr host startup",
            Self::NetworkShow => "kr host network",
            Self::SkillStatus(Agent::ClaudeCode) => {
                "kr skill status --agent claude-code --scope user"
            }
            Self::SkillStatus(Agent::Codex) => "kr skill status --agent codex --scope user",
            Self::DeviceList => "kr device list",
            Self::AccountShow => "kr account show",
            Self::PowerShow => "kr host power",
            Self::LoginItemStatus => "kr host login-item status",
            Self::LingerStatus => "kr host linger",
            Self::TerminalProfileStatus => "kr host terminal-profile status",
            other => other.retry(),
        }
    }

    /// The command the person runs to do again what this call did, as the run prints it.
    #[must_use]
    pub const fn retry(&self) -> &'static str {
        match self {
            Self::ShellStatus | Self::ShellInstall => "kr shell install",
            Self::StartupShow | Self::StartupStandalone => "kr host startup --set standalone",
            Self::NetworkJoin => "kr host network --join",
            Self::NetworkShow => "kr host network",
            Self::SkillStatus(Agent::ClaudeCode) | Self::SkillInstall(Agent::ClaudeCode) => {
                "kr skill install --agent claude-code --scope user"
            }
            Self::SkillStatus(Agent::Codex) | Self::SkillInstall(Agent::Codex) => {
                "kr skill install --agent codex --scope user"
            }
            Self::Pair => "kr pair",
            Self::DeviceList => "kr device list",
            Self::AccountShow | Self::AccountSignIn => "kr account sign-in",
            Self::Restart => "kr host restart",
            Self::PowerShow => "kr host power",
            Self::PowerMains => "kr host power --set mains_only",
            Self::LoginItemStatus | Self::LoginItemInstall => "kr host login-item install",
            Self::StartupBoot => "kr host startup --set service --boot",
            Self::LingerStatus | Self::LingerEnable => "kr host linger --enable",
            Self::TerminalProfileStatus => "kr host terminal-profile status",
            Self::TerminalProfileInstall(terminal) => install_command(*terminal),
        }
    }
}

/// What a command of this program came to.
#[derive(Clone, Default)]
pub struct Ran {
    /// Whether the command ended with success within its bound.
    pub ok: bool,
    /// What it wrote on its standard output alone, up to the bound of the runner: the document of
    /// a command that is run for its JSON stands here and nowhere else.
    pub output: Vec<u8>,
    /// What it wrote on its standard error, up to the same bound. A held command
    /// ([`Surface::act`]) keeps all of it; a read keeps the first line of it, only where it failed.
    pub errors: Vec<u8>,
}

kr_client::debug_as_name!(Ran);

/// The one place a step talks to the person and runs a command.
pub trait Surface {
    /// Says one line.
    fn say(&self, line: &Shown);
    /// Says these lines, and tells whether the person was shown them: false where this surface
    /// says nothing or the write failed.
    fn told(&self, lines: &[Shown]) -> bool {
        for line in lines {
            self.say(line);
        }
        true
    }
    /// Runs one command of this program that only reads, and waits for it, within the bound that
    /// every command has. The command's input is closed, its output is captured and its errors are
    /// dropped.
    fn invoke(&self, call: &Call) -> Ran;
    /// Runs one command like [`Surface::invoke`], within `within` where that is shorter than the
    /// bound that every command has: a read that is part of a wait never runs past the time that
    /// is left of it.
    fn invoke_within(&self, call: &Call, within: Duration) -> Ran;
    /// Runs one command of this program that changes something, and waits for it, within a bound.
    /// In a run at a terminal what the command prints is held back and given in `output` (what it
    /// wrote on its standard output) and `errors` (what it wrote on its standard error), apart;
    /// `run_action` shows failures. A run under `--yes` lets a command write its summary lines
    /// to the terminal. A command that writes JSON always returns it to the step.
    fn act(&self, call: &Call) -> Ran;
    /// Shows what a command printed, line by line, as the command wrote it.
    fn show(&self, printed: &[u8]);
    /// Throws away what the person typed before now and has not been read, says a prompt, and reads
    /// one line from the person's own terminal, never from standard input. Gives the line without
    /// its line ending, or nothing where the input ended, the read failed or no terminal could be
    /// opened. An interrupt is not an answer: it ends the run.
    fn ask(&self, prompt: &Shown) -> Option<String>;
    /// Whether this installation has an environment identity, read from its file now: a file read
    /// that runs no command and creates nothing. A step that needs the identity reads it here at
    /// its own time, never from what an earlier read saw.
    fn identity(&self) -> Environment;
    /// The time now, on the clock that bounds a wait.
    fn now(&self) -> Instant;
    /// Waits this long before the next look.
    fn wait(&self, time: Duration);
    /// Runs one command of this program as ONE child that holds the terminal's own input, output
    /// and errors, and gives the code it exited with, or nothing where it did not end on its own
    /// within its bound. Nothing is piped, and nothing it shows or reads is captured: a command
    /// that the person answers at the keyboard runs this way. It changes something, so it takes the
    /// right that the course gave the step.
    fn attach(&self, call: &Call, go: Go) -> Option<i32>;
}

/// Whether this installation has an environment identity yet. Reading it creates nothing, and a
/// command that would create it is not run only to read what stands.
#[derive(Clone)]
pub enum Environment {
    /// The identity is recorded.
    Recorded,
    /// None is recorded: this host has not started anything yet.
    Absent,
    /// The record could not be read, and why.
    Unreadable(Shown),
}

kr_client::debug_as_name!(Environment);

/// What setup reads of this machine and this person's account.
#[derive(Clone)]
pub struct Host {
    /// The person's home folder.
    pub home: PathBuf,
    /// The file name of the person's shell, where `$SHELL` names one.
    pub shell: Option<String>,
    /// The home folder as the shell-entry code reads it: with `ZDOTDIR` and `XDG_CONFIG_HOME`.
    pub layout: HomeLayout,
    /// The directories of the search path, in order.
    pub search_path: Vec<PathBuf>,
    /// The directory that holds the `kr` that setup puts on the search path.
    pub kr_directory: PathBuf,
    /// Whether this `kr` is a release of a store, so that an update keeps its directory.
    pub in_store: bool,
    /// The host's state directory, where `setup.json` is kept.
    pub state_root: PathBuf,
    /// Whether this process runs as root.
    pub root: bool,
    /// Whether this is macOS.
    pub macos: bool,
    /// Whether this is macOS or Linux, the two systems of a host.
    pub supported: bool,
    /// Whether this process runs inside a KalaReach session.
    pub in_session: bool,
    /// What setup reads of the computer to choose which steps have work.
    pub machine: Machine,
    /// What the notice says of the daily read, where this build holds the address of the pointer.
    pub telling: Option<Vec<Shown>>,
}

kr_client::debug_as_name!(Host);

/// What setup says where it is started as root, and what a refusal before the program's own
/// admission says.
pub const ROOT_REFUSAL: &str = "kr setup changes your own account's files, so it does not run \
                                as root. Run it again as your own user.";

impl Host {
    /// The first file on the search path that is named `program` and can be run.
    #[must_use]
    pub fn on_path(&self, program: &str) -> Option<PathBuf> {
        self.search_path
            .iter()
            .map(|directory| directory.join(program))
            .find(|candidate| is_program(candidate))
    }

    /// Why setup refuses to run at all, where it does.
    #[must_use]
    pub fn refusal(&self) -> Option<Shown> {
        if self.root {
            Some(Shown::said(ROOT_REFUSAL))
        } else if !self.supported {
            Some(Shown::said(
                "There is no host for this system in this build: the host runs on macOS and \
                 on Linux.",
            ))
        } else {
            None
        }
    }
}

/// Whether `path` is a regular file that its owner, group or others can run.
#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Whether `path` is a regular file.
#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}

/// A field that has to be there, and may say nothing: a missing field is an error where a null is
/// not. A status answer that lacks a field which a step needs is not an answer of "nothing
/// chosen".
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// The `shell status` answer: every shell, and each file of its entry. Every field is needed.
#[derive(Deserialize)]
struct ShellDocument {
    shells: Vec<ShellOne>,
}

#[derive(Deserialize)]
struct ShellOne {
    entries: Vec<EntryOne>,
}

#[derive(Deserialize)]
struct EntryOne {
    installed: bool,
}

/// The `host startup` answer: which start is chosen, and what state the document is in.
#[derive(Deserialize)]
struct StartupDocument {
    startup: StartupOne,
}

#[derive(Deserialize)]
struct StartupOne {
    #[serde(deserialize_with = "nullable")]
    controller: Option<String>,
    document_state: String,
}

impl StartupOne {
    /// Whether the host can use the configuration document: it is absent or loaded. A document in
    /// any other state chooses nothing, and says why.
    fn usable(&self) -> bool {
        [DocumentState::Absent, DocumentState::Loaded]
            .iter()
            .any(|state| state.as_str() == self.document_state)
    }
}

/// The `skill status` answer. `ok` says that the installation is whole (installed, nothing drifted,
/// every file as it was written), so it is `false` where the skill is not installed at all: that is
/// an answer of "not connected", and never one that could not be read.
#[derive(Deserialize)]
struct SkillDocument {
    ok: bool,
    status: Object<SkillOne>,
}

#[derive(Deserialize)]
struct SkillOne {
    agent: String,
    scope: String,
    installed: bool,
    drift: Vec<String>,
    files: Vec<Object<SkillFile>>,
}

#[derive(Deserialize)]
struct SkillFile {
    intact: bool,
}

impl SkillDocument {
    fn connected(&self, agent: Agent) -> Option<bool> {
        let status = &self.status.0;
        let whole = status.installed
            && status.drift.is_empty()
            && status.files.iter().all(|file| file.0.intact);
        (status.agent == agent.id() && status.scope == "user" && self.ok == whole).then_some(whole)
    }
}

/// Only a deliberate skip can produce this answer.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeftOffDocument {
    ok: bool,
    left_off: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnfinishedDocument {
    ok: bool,
    unfinished: String,
    #[serde(deserialize_with = "change_name")]
    change: UnfinishedInstallation,
}

// Accept only the wire string, never an object that encodes a unit variant.
fn change_name<'de, D: serde::Deserializer<'de>>(
    reader: D,
) -> Result<UnfinishedInstallation, D::Error> {
    use serde::de::IntoDeserializer as _;
    UnfinishedInstallation::deserialize(String::deserialize(reader)?.into_deserializer())
}

/// The install command can succeed even when it leaves a hook unwritten.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallDocument {
    ok: bool,
    install: Object<SkillInstall>,
}

#[derive(Deserialize)]
struct SkillInstall {
    agent: String,
    scope: String,
    finished: bool,
    unresolved: Vec<String>,
    next_steps: Vec<String>,
}

/// The failure that this program writes for a failed skill command.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallFailure {
    ok: bool,
    code: String,
    message: String,
    exit_code: u8,
}

enum Installation {
    LeftOff,
    Unfinished(UnfinishedInstallation),
    Finished { trust_hooks: bool },
    Unresolved(Vec<String>),
    Unread,
    Refused(ErrorCode, String),
    Failed,
}

fn installation(ran: &Ran, agent: Agent) -> Installation {
    if !ran.ok {
        if let Ok(Object(failure)) = serde_json::from_slice::<Object<InstallFailure>>(&ran.output)
            && !failure.ok
            && failure.exit_code != 0
            && let Some(code) = ErrorCode::from_wire(&failure.code)
        {
            return Installation::Refused(code, failure.message);
        }
        return Installation::Failed;
    }
    let Some(Object(document)) = read::<Object<InstallDocument>>(ran) else {
        if let Some(Object(doc)) = read::<Object<UnfinishedDocument>>(ran)
            && !doc.ok
            && doc.unfinished == agent.id()
        {
            return Installation::Unfinished(doc.change);
        }
        return match read::<Object<LeftOffDocument>>(ran) {
            Some(Object(doc)) if doc.ok && doc.left_off == agent.id() => Installation::LeftOff,
            _ => Installation::Unread,
        };
    };
    let install = document.install.0;
    if !document.ok
        || install.agent != agent.id()
        || install.scope != "user"
        || install.finished != install.unresolved.is_empty()
    {
        return Installation::Unread;
    }
    if !install.finished {
        return Installation::Unresolved(install.unresolved);
    }
    // Codex asks the person to trust the hooks after the installation finishes.
    Installation::Finished {
        trust_hooks: agent == Agent::Codex && !install.next_steps.is_empty(),
    }
}

/// What a status command said, where it ended with success and said a document of the form that
/// was asked for. Nothing else is an answer.
fn read<T: DeserializeOwned>(ran: &Ran) -> Option<T> {
    if ran.ok {
        serde_json::from_slice(&ran.output).ok()
    } else {
        None
    }
}

/// What a read that gave no answer wrote on its errors: the first line, where it wrote one, and the
/// reason that the command could not start or be read. A run that says that it could not read shows
/// it above those words, so that the person sees why.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Unread(Vec<u8>);

kr_client::debug_as_name!(Unread);

impl Unread {
    pub(super) fn of(ran: &Ran) -> Self {
        Self(ran.errors.clone())
    }

    /// A read whose reason a document gave, in place of the errors of a command.
    pub(super) fn saying(reason: &str) -> Self {
        Self(reason.as_bytes().to_vec())
    }

    pub(super) fn show(&self, surface: &dyn Surface) {
        surface.show(&self.0);
    }
}

/// The outcome of a step whose state could not be read: it does nothing, and names the command that
/// shows the state, never the command that would change it.
pub(super) fn unread(call: &Call) -> Outcome {
    Outcome::CouldNotRead(Words::naming(
        shown!("nothing was changed. Run `{}` to see why", call.shows()),
        [call.shows()],
    ))
}

/// The outcome of a step whose state could not be read, after `why` showed what the read wrote on
/// its errors: the first line stands above the step's own line.
pub(super) fn unread_because(call: &Call, why: &Unread, surface: &dyn Surface) -> Outcome {
    why.show(surface);
    unread(call)
}

/// Like [`unread_because`], for a read that failed after another part of the same step's work was
/// changed in this run: the words say that nothing FURTHER was changed.
pub(super) fn unread_further(call: &Call, why: &Unread, surface: &dyn Surface) -> Outcome {
    why.show(surface);
    Outcome::CouldNotRead(Words::naming(
        shown!(
            "nothing further was changed. Run `{}` to see why",
            call.shows()
        ),
        [call.shows()],
    ))
}

/// The one short line of a step that changed something. A step that found its work done, or had
/// none, says nothing. The boot start, with lingering that it needs, is one line: it is said where
/// the lingering step ends, and not before.
fn done_line(
    step: Step,
    outcome: &Outcome,
    results: &[(Step, Outcome)],
    battery: bool,
) -> Option<&'static str> {
    let boot_made = results
        .iter()
        .any(|(one, came)| *one == Step::Boot && matches!(came, Outcome::Done));
    match (step, outcome) {
        (Step::Shell, Outcome::Done) => Some("Your shell has the KalaReach entry."),
        (Step::Start, Outcome::Done) => Some("KalaReach is running."),
        (Step::Login, Outcome::Done) => Some("Login item installed."),
        (Step::Linger, Outcome::Done) => Some("It starts each time this computer starts."),
        (Step::Linger, Outcome::AlreadyDone) if boot_made => {
            Some("It starts each time this computer starts.")
        }
        // The opening's own two forms: a success line says what setup did.
        (Step::Power, Outcome::Done) if battery => {
            Some("Set to stay awake while an agent works (mains power only).")
        }
        (Step::Power, Outcome::Done) => Some("Set to stay awake while an agent works."),
        (Step::Terminals, Outcome::Done) => Some(super::opening::TERMINALS_DONE),
        (Step::Account, Outcome::Done) => Some("This computer is signed in."),
        _ => None,
    }
}

/// Says what a step came to: one short line where it changed something, and, where it did not
/// finish, its name and the words that say what to run. A step that found its work done, or that
/// had none, says nothing.
fn say_the_end_of(
    surface: &dyn Surface,
    step: Step,
    outcome: &Outcome,
    results: &[(Step, Outcome)],
    battery: bool,
) {
    // The boot start and lingering are one decision: where it left them off, the boot step said so.
    let boot_left_off = results
        .iter()
        .any(|(one, came)| *one == Step::Boot && matches!(came, Outcome::LeftOff(_)));
    if step == Step::Linger && matches!(outcome, Outcome::LeftOff(_)) && boot_left_off {
        return;
    }
    if let Some(line) = done_line(step, outcome, results, battery) {
        surface.say(&Shown::said(line));
    } else if let Some(detail) = outcome.detail() {
        surface.say(&shown!(
            "{}: {}: {}",
            step.title(),
            outcome.word(),
            detail.clone()
        ));
    } else if outcome.words().is_some() {
        // A step whose own lines said it all: its name and its word.
        surface.say(&shown!("{}: {}", step.title(), outcome.word()));
    }
}

/// What a command that is run for its JSON writes on its standard output where it fails: the
/// sentence of the failure is in `message`.
#[derive(Deserialize)]
struct FailureDocument {
    ok: bool,
    message: String,
}

/// Runs one command that changes something, with the right that the run's course gave the step.
/// What it printed, on both of its streams, is shown only where it did not end with success, so that
/// the person sees why; where it did, setup's own short line says what was done. A failure document
/// is shown as the sentence that it carries, never as its raw text.
pub(super) fn run_action(surface: &dyn Surface, call: &Call, _go: Go) -> Ran {
    let ran = surface.act(call);
    if !ran.ok {
        // A failed installation can print an entire file manifest.
        // Its caller checks the failure code before displaying any message.
        if !matches!(call, Call::SkillInstall(_)) {
            match serde_json::from_slice::<FailureDocument>(&ran.output) {
                Ok(failure) if !failure.ok => surface.show(failure.message.as_bytes()),
                _ => surface.show(&ran.output),
            }
        }
        surface.show(&ran.errors);
    }
    ran
}

/// Runs one command and turns a failure into the outcome that says what to run by hand.
pub(super) fn act(surface: &dyn Surface, call: &Call, go: Go) -> Outcome {
    if run_action(surface, call, go).ok {
        Outcome::Done
    } else {
        Outcome::Failed(Words::naming(
            shown!(
                "`{}` did not finish: run it yourself to see why",
                call.retry()
            ),
            [call.retry()],
        ))
    }
}

/// Tells the person of the daily read, where this build has words for it, and gives whether the
/// person was shown them. A person learns of the read before the first one: where it goes, what it
/// tells the site, and both ways to stop it. The words are the notice's own, and only a build that
/// holds the address of the pointer has any: a build without one reads nothing.
pub(super) fn tell_of_the_daily_read(host: &Host, surface: &dyn Surface) -> bool {
    host.telling
        .as_deref()
        .is_some_and(|words| surface.told(words))
}

/// Runs every step of the `course`, in order. A step changes something only where the course took
/// it: the steps that the opening named are the steps that change anything. Setup refuses to start,
/// and changes nothing, as root and on a system that has no host. `told` is whether the person was
/// shown the notice of the daily read already, above the opening's prompt: where it is not, it is
/// said before the first step. `keep` is called with the record so far, and whether a step has
/// changed something, before the sign-in: a stop in the wait for the browser or at the pairing's
/// code then leaves the record of every step before it.
pub fn execute(
    host: &Host,
    plan: &Plan,
    course: &Course,
    surface: &dyn Surface,
    record: &mut Record,
    told: bool,
    keep: &mut dyn FnMut(&Record, bool),
) -> Vec<(Step, Outcome)> {
    if let Some(reason) = host.refusal() {
        surface.say(&reason);
        surface.say(&Shown::said("Nothing was changed."));
        return Step::ALL
            .into_iter()
            .map(|step| (step, Outcome::Refused(reason.clone())))
            .collect();
    }
    let told = told || tell_of_the_daily_read(host, surface);
    // The record as it stood before this run, read once after the person's Enter. A step decides
    // from it whether an earlier setup did its work; what this run notes into `record` is never
    // evidence.
    let before = record.clone();
    let mut results = Vec::new();
    for step in Step::ALL {
        if step == Step::Account {
            keep(record, super::plan::acted(&results));
        }
        let outcome = if skipped(plan, step) {
            Outcome::Skipped
        } else if !plan.takes(step) {
            Outcome::Declined
        } else {
            let at = Setting {
                host,
                plan,
                surface,
                before: &before,
                results: &results,
            };
            run_step(step, &at, course.go(step), record)
        };
        say_the_end_of(surface, step, &outcome, &results, host.machine.battery);
        record.note(step, &outcome);
        results.push((step, outcome));
    }
    // The notice reads nothing until the mark stands, and setup writes nothing before the person's
    // Enter: the mark goes down where its words were shown and a step ran.
    if told && super::plan::acted(&results) && update_notice::mark_told(&host.state_root).is_err() {
        surface.say(&Shown::said(
            "could not record that you were told about the daily read, so it stays off until \
             setup runs again",
        ));
    }
    results
}

/// Whether the person skipped `step`. The boot start and lingering are one pair, and skipping
/// either skips both.
fn skipped(plan: &Plan, step: Step) -> bool {
    plan.skips(step)
        || (matches!(step, Step::Boot | Step::Linger)
            && (plan.skips(Step::Boot) || plan.skips(Step::Linger)))
}

/// What a step may use when it runs: the facts of the host, the person's options, the surface, the
/// record as it stood before this run, and what the steps before it came to in this run.
pub(super) struct Setting<'a> {
    pub(super) host: &'a Host,
    pub(super) plan: &'a Plan,
    pub(super) surface: &'a dyn Surface,
    pub(super) before: &'a Record,
    pub(super) results: &'a [(Step, Outcome)],
}

/// Runs one step. It gets the right to change something only where the course took it, and a step
/// that the course did not take, and that needs no words of its own, does not apply on this
/// computer or in this run.
fn run_step(step: Step, at: &Setting<'_>, go: Option<Go>, record: &mut Record) -> Outcome {
    match (step, go) {
        (Step::Check, _) => check(at.host, at.surface),
        // The sign-in and the pairing say their own words where the run does not take them.
        (Step::Account, _) => account(at, go),
        (Step::Pair, _) => pair(at, go),
        (_, None) => Outcome::NotNeeded,
        (Step::Path, Some(go)) => put_on_path(at, record, go),
        (Step::Shell, Some(go)) => shell_entry(at, go),
        (Step::Startup, Some(go)) => choose_start(at, go),
        (Step::Network, Some(go)) => join_network(at, go),
        (Step::Agents, Some(go)) => connect_agents(at, go),
        (Step::Start, Some(go)) => start::start_daemon(at.host, at.surface, go),
        (Step::Login, Some(go)) => login::login_item(at, go),
        (Step::Boot, Some(go)) => login::boot_start(at, go),
        (Step::Linger, Some(go)) => login::lingering(at, go),
        (Step::Power, Some(go)) => login::keep_awake(at, go),
        (Step::Terminals, Some(go)) => terminals::open_as_sessions(at, go),
    }
}

/// Whether the host runs, for a step that needs it, from the start step of THIS run and nothing
/// that discovery saw before it.
enum Hosting {
    /// The start step held in this run, or it did not run and an identity is recorded: the step
    /// reads what it needs at its own time.
    Runs,
    /// No start in this run left the host running.
    NotStarted,
    /// The record of the host's identity could not be read.
    Unknown,
}

fn hosting(surface: &dyn Surface, results: &[(Step, Outcome)]) -> Hosting {
    let start = results
        .iter()
        .find(|(step, _)| *step == Step::Start)
        .map(|(_, outcome)| outcome);
    match start {
        Some(outcome) if outcome.holds() => Hosting::Runs,
        Some(Outcome::Skipped | Outcome::Declined) | None => match &surface.identity() {
            Environment::Recorded => Hosting::Runs,
            Environment::Absent => Hosting::NotStarted,
            Environment::Unreadable(_) => Hosting::Unknown,
        },
        Some(_) => Hosting::NotStarted,
    }
}

/// The one short line of a step that needs the running host and has none. It is the same after a
/// failed start (it is not known whether a daemon runs), after a skipped start with no identity, and
/// where the host's state is not known: the closing gives the command once.
pub(super) const NEEDS_A_HOST: &str = "it needs a running host";

/// What a step that needs the running host ends as where the host does not run: it changes nothing
/// and says so in one short line. None where the host runs.
pub(super) fn without_the_host(at: &Setting<'_>) -> Option<Outcome> {
    match hosting(at.surface, at.results) {
        Hosting::Runs => None,
        Hosting::NotStarted | Hosting::Unknown => Some(Outcome::Blocked(Words::host_waiting())),
    }
}

/// The words of a step that finds work that the record shows as set up before, absent now: it leaves
/// it off, and names the command that sets it up again. No sentence says who made the work or who
/// turned it off.
pub(super) fn left_off(command: &'static str) -> Outcome {
    Outcome::LeftOff(Words::naming(
        shown!(
            "it was set up before and is off now. Run `{}` to set it up again",
            command
        ),
        [command],
    ))
}

/// The words of a pair that was set up before and is off in both halves now: each half's command, in
/// the order that sets the pair up again. The boot command alone does not turn lingering on.
pub(super) fn left_off_both(first: &'static str, second: &'static str) -> Outcome {
    Outcome::LeftOff(Words::naming(
        shown!(
            "it was set up before and is off now. Run `{}`, then `{}`, to set it up again",
            first,
            second
        ),
        [first, second],
    ))
}

/// Reads the system, the program store and whether Git is there. It changes nothing and says only
/// what the person has to put right.
fn check(host: &Host, surface: &dyn Surface) -> Outcome {
    if !host.in_store {
        surface.say(&Shown::said(
            "this kr is not part of a store, so the search path block names its own directory, which no update keeps",
        ));
    }
    if host.on_path("git").is_none() {
        surface.say(&Shown::said(if host.macos {
            "Git is not found. Projects need it: run `xcode-select --install`"
        } else {
            "Git is not found. Projects need it: install your system's git package"
        }));
    }
    Outcome::Done
}

/// The shells whose startup files take `export PATH=...`. `$SHELL` can hold any file name, and a
/// shell that is not one of these (tcsh, csh, nu, xonsh, a name that setup does not know, or no
/// name at all) gets the folder alone: that line is wrong in their languages.
const EXPORT_SHELLS: [&str; 9] = [
    "sh", "bash", "zsh", "dash", "ash", "ksh", "ksh93", "mksh", "pdksh",
];

/// What to do by hand where the shell reads no startup file that setup writes: the one line to add
/// where setup knows it for this shell, and the folder alone where it does not.
fn by_hand(directory: &Path, shell: Option<&str>) -> Shown {
    if !shell.is_some_and(|name| EXPORT_SHELLS.contains(&name)) {
        return shown!(
            "your shell reads no startup file that setup writes, and setup knows no line to add for it; put {} first on your search path yourself",
            Shown::root(directory)
        );
    }
    if path::line(path::Syntax::Posix, directory).is_some() {
        shown!(
            "your shell reads no startup file that setup writes; add this line to the startup file that your shell reads: export PATH=\"{}:$PATH\"",
            Shown::root(directory)
        )
    } else {
        shown!(
            "your shell reads no startup file that setup writes; put {} first on your search path yourself",
            Shown::root(directory)
        )
    }
}

fn put_on_path(at: &Setting<'_>, record: &mut Record, go: Go) -> Outcome {
    let (host, surface) = (at.host, at.surface);
    let path::Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos)
    else {
        // Setup can never see this fix: its line says the act, and no command stands for it.
        return Outcome::ByHand(Words::plain(by_hand(
            &host.kr_directory,
            host.shell.as_deref(),
        )));
    };
    if files
        .iter()
        .any(|profile| path::block(profile.syntax, &host.kr_directory).is_none())
    {
        surface.say(&shown!(
            "to do it yourself, put {} on your search path",
            Shown::root(&host.kr_directory)
        ));
        return Outcome::ByHand(Words::plain(path::unholdable()));
    }
    // The files decide, and never the search path of this terminal: it can be set for this one
    // shell, and a new terminal reads the files.
    let mut missing = Vec::new();
    for profile in &files {
        match path::held(profile, &host.home, &host.kr_directory) {
            Ok(path::Held::Yes) => {}
            Ok(path::Held::No) => missing.push(profile),
            Ok(path::Held::Another(words)) => {
                return Outcome::Pending(Words::then_setup(words));
            }
            Err(reason) => return Outcome::Failed(Words::then_setup(reason)),
        }
    }
    let here: Vec<PathBuf> = files.iter().map(|profile| profile.file.clone()).collect();
    // The record keeps the files of other shells: a block that the person removed there is not made
    // again by a run that is in this shell.
    let others: Vec<PathBuf> = at
        .before
        .path_files
        .iter()
        .filter(|file| !here.contains(file))
        .cloned()
        .collect();
    if missing.is_empty() {
        record.path_files = others.into_iter().chain(here).collect();
        return Outcome::AlreadyDone;
    }
    // The files of this shell that hold the block now.
    let holding: Vec<PathBuf> = here
        .iter()
        .filter(|file| !missing.iter().any(|profile| profile.file == **file))
        .cloned()
        .collect();
    // A file that the record names and that holds no block now was made by an earlier setup and
    // taken out since: it stays off. A file that the record does not name (the file of a shell that
    // the person changed to) is new work.
    let (named, missing): (Vec<_>, Vec<_>) = missing.into_iter().partition(|profile| {
        at.before.holds(Step::Path) && at.before.path_files.contains(&profile.file)
    });
    let left: Vec<PathBuf> = named.iter().map(|profile| profile.file.clone()).collect();
    // Each file has its own result, and the record is brought up to date after each write: the files
    // of other shells, the files that hold the block, the files written so far, and the files that
    // the record names and that stay off (so that the next run leaves them off too).
    let mut written: Vec<PathBuf> = Vec::new();
    // The files that this run wrote: a file that was right already was not.
    let mut wrote = 0_u32;
    let keep = |record: &mut Record, written: &[PathBuf]| {
        record.path_files = others
            .iter()
            .chain(&holding)
            .chain(written)
            .chain(&left)
            .cloned()
            .collect();
    };
    for profile in missing {
        match path::add(profile, &host.home, &host.kr_directory, go) {
            Ok(done @ (path::Added::Written | path::Added::Already)) => {
                written.push(profile.file.clone());
                keep(record, &written);
                if done == path::Added::Written {
                    wrote += 1;
                    surface.say(&shown!(
                        "kr is on your search path in {}.",
                        Shown::root(&profile.file)
                    ));
                }
            }
            Err(reason) => {
                keep(record, &written);
                surface.say(&shown!(
                    "to do it yourself, put {} on your search path",
                    Shown::root(&host.kr_directory)
                ));
                let words = Words::then_setup(reason);
                // A file that this run wrote stands, whatever the next one came to.
                let words = if wrote == 0 {
                    words
                } else {
                    words.after_a_change()
                };
                return Outcome::Failed(words);
            }
        }
    }
    // A profile that stays off can be the one the next terminal reads.
    if !left.is_empty() {
        let words = Words::plain(shown!(
            "it was set up before and is off now in {}. Put {} first on your search path yourself to set it up again",
            Shown::joined(left.iter().map(|file| Shown::root(file)), ", "),
            Shown::root(&host.kr_directory)
        ));
        return Outcome::LeftOff(if wrote == 0 {
            words
        } else {
            words.after_a_change()
        });
    }
    if wrote == 0 {
        return Outcome::AlreadyDone;
    }
    surface.say(&Shown::said("Open a new terminal to use it."));
    Outcome::Done
}

/// Whether every shell that `kr shell status` lists has each file of its entry in place.
fn entries_in_place(document: &ShellDocument) -> bool {
    !document.shells.is_empty()
        && document.shells.iter().all(|shell| {
            !shell.entries.is_empty() && shell.entries.iter().all(|entry| entry.installed)
        })
}

fn shell_entry(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    let ran = surface.invoke(&Call::ShellStatus);
    let Some(document) = read::<ShellDocument>(&ran) else {
        return unread_because(&Call::ShellStatus, &Unread::of(&ran), surface);
    };
    if entries_in_place(&document) {
        return Outcome::AlreadyDone;
    }
    // An entry that an earlier setup made and that is absent now, read by a successful status, was
    // taken out by the person. A package that a later release adds reads this way too: `kr shell
    // install` makes it.
    if at.before.holds(Step::Shell) {
        return left_off(Call::ShellInstall.retry());
    }
    act(surface, &Call::ShellInstall, go)
}

/// What the start document says of the start that is chosen.
enum Chosen {
    /// Nothing is chosen: that is the step's work.
    Nothing,
    /// A start that is not a service start is chosen, and it stands.
    Stands,
    /// A service start is chosen: the writer's word for its definition (none where the document has
    /// no definition), and the start document that said it. Only the word `matches` is a start that
    /// stands.
    Service { word: Option<State>, ran: Ran },
}

/// What is chosen: nothing chosen is work, and where the answer cannot be used the outcome says
/// what to run, with what the read wrote on its errors, which the step shows before it.
fn start_is_to_choose(surface: &dyn Surface) -> Result<Chosen, (Outcome, Unread)> {
    // The command that shows the start finds this installation's environment, and makes it where
    // it is not there: it is not run only to read, and where no identity is recorded there is
    // nothing chosen to read. The identity is read here, at this step's own time: a choice that
    // the person made meanwhile stands.
    let (controller, ran) = match &surface.identity() {
        Environment::Absent => return Ok(Chosen::Nothing),
        Environment::Unreadable(reason) => {
            return Err((unread(&Call::StartupShow), Unread::saying(reason.as_str())));
        }
        Environment::Recorded => {
            let ran = surface.invoke(&Call::StartupShow);
            let Some(document) = read::<StartupDocument>(&ran) else {
                return Err((unread(&Call::StartupShow), Unread::of(&ran)));
            };
            // A document that the host cannot use chooses nothing, and says why: that is no
            // "nothing chosen".
            if !document.startup.usable() {
                return Err((unread(&Call::StartupShow), Unread::default()));
            }
            (document.startup.controller, ran)
        }
    };
    // A start that is chosen already stands, a service start only where its definition's word is
    // `matches`: the service start is the person's own, and setup leaves it as it is.
    Ok(
        match controller.as_deref().and_then(ControllerStartup::from_wire) {
            None => Chosen::Nothing,
            // The definition's word, by the one reader that the boot step reads it with, and only
            // for a service start: a word that this kr does not know is not read.
            Some(ControllerStartup::Service) => match login::definition_word(&ran) {
                Ok(word) => Chosen::Service { word, ran },
                Err(why) => return Err((unread(&Call::StartupShow), why)),
            },
            Some(_) => Chosen::Stands,
        },
    )
}

/// What the start choice ends as where a service start is chosen and its definition's word is not
/// `matches`: it makes no install of its own. It leaves the word to the boot step of this run
/// (`login::boot_takes_the_word`); in every other state it is not done yet and names the one
/// command whose own output says the remedy.
fn service_definition_is_not_right(at: &Setting<'_>, startup: &Ran) -> Outcome {
    let boot_runs = Course::of(at.host, at.plan).go(Step::Boot).is_some();
    if boot_runs && login::boot_takes_the_word(at, startup) {
        Outcome::LeftToBoot
    } else {
        Outcome::Pending(Words::naming(
            shown!(
                "the service definition needs a fix. Run `{}` to see why",
                Call::StartupShow.shows()
            ),
            [Call::StartupShow.shows()],
        ))
    }
}

fn choose_start(at: &Setting<'_>, go: Go) -> Outcome {
    match start_is_to_choose(at.surface) {
        Err((outcome, why)) => {
            why.show(at.surface);
            outcome
        }
        Ok(
            Chosen::Stands
            | Chosen::Service {
                word: Some(State::Matches),
                ..
            },
        ) => Outcome::AlreadyDone,
        Ok(Chosen::Service { ran, .. }) => service_definition_is_not_right(at, &ran),
        Ok(Chosen::Nothing) => act(at.surface, &Call::StartupStandalone, go),
    }
}

/// Joins the network once: the record of an earlier run is the one rule, and says nothing of the
/// network's present state.
fn join_network(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    if at.before.holds(Step::Network) {
        return Outcome::AlreadyDone;
    }
    if run_action(surface, &Call::NetworkJoin, go).ok {
        Outcome::Done
    } else {
        Outcome::Pending(Words::naming(
            shown!(
                "network join did not finish. Run `{}`",
                Call::NetworkJoin.retry()
            ),
            [Call::NetworkJoin.retry()],
        ))
    }
}

/// What the status of one agent said.
enum Connected {
    Yes,
    No,
    Unread(Unread),
}

/// What the status of `agent` says, at the step's own time: the host runs, so the read makes no
/// identity.
fn agent_status(surface: &dyn Surface, agent: Agent) -> Connected {
    let ran = surface.invoke(&Call::SkillStatus(agent));
    match read::<Object<SkillDocument>>(&ran).and_then(|Object(doc)| doc.connected(agent)) {
        Some(true) => Connected::Yes,
        Some(false) => Connected::No,
        None => Connected::Unread(Unread::of(&ran)),
    }
}

/// Connects the agents that are installed and not connected whole, each at its own read. Each agent
/// keeps its own result: one that is connected says so, one that could not be read shows why, and
/// one that failed shows what the install printed.
fn connect_agents(at: &Setting<'_>, go: Go) -> Outcome {
    let (host, surface) = (at.host, at.surface);
    // Where no agent is installed the step does not apply, whatever the host does.
    if Agent::ALL
        .into_iter()
        .all(|agent| host.on_path(agent.program()).is_none())
    {
        return Outcome::NotNeeded;
    }
    if let Some(outcome) = without_the_host(at) {
        return outcome;
    }
    let mut connected = 0_u32;
    let mut left_off = Vec::new();
    // The agents whose install failed, in the agents' order.
    let mut failures = Vec::new();
    let mut not_read = false;
    // What each agent's own line told the person to run, in the agents' order.
    let mut next: Vec<Shown> = Vec::new();
    for agent in Agent::ALL {
        if host.on_path(agent.program()).is_none() {
            continue;
        }
        match agent_status(surface, agent) {
            Connected::Yes => continue,
            Connected::Unread(why) => {
                // Each agent has its own result: a read that failed shows what it wrote on its
                // errors and says its own line.
                why.show(surface);
                // The line and the command come from the one constructor: the command stands in
                // the step's list because the line says to run it.
                let words = Words::naming(
                    shown!(
                        "{}: could not read. Run `{}` to see why",
                        agent.label(),
                        Call::SkillStatus(agent).shows()
                    ),
                    [Call::SkillStatus(agent).shows()],
                );
                if let Some(text) = words.text() {
                    surface.say(text);
                }
                next.extend(words.next().iter().cloned());
                not_read = true;
                continue;
            }
            Connected::No => {}
        }
        let call = Call::SkillInstall(agent);
        let status = Call::SkillStatus(agent).shows();
        let (problem, command, code) = match installation(&run_action(surface, &call, go), agent) {
            Installation::LeftOff => {
                left_off.push(shown!(
                    "Setup left {} unchanged. Hooks may still be active. To reconnect, run `{}`.",
                    agent.label(),
                    call.retry()
                ));
                continue;
            }
            Installation::Unfinished(change) => {
                let recovery = crate::skill::recovery(agent.skill_target(), change);
                let message = shown!("{}: {}", agent.label(), recovery.message);
                surface.say(&message);
                next.push(recovery.command);
                failures.push(message);
                continue;
            }
            Installation::Finished { trust_hooks } => {
                surface.say(&Shown::said(match agent {
                    Agent::ClaudeCode => "Claude Code is connected.",
                    Agent::Codex if trust_hooks => {
                        "Codex is connected. Open Codex once and trust its hooks."
                    }
                    Agent::Codex => "Codex is connected.",
                }));
                connected += 1;
                continue;
            }
            Installation::Unresolved(notes) => {
                for note in notes {
                    surface.show(note.as_bytes());
                }
                ("installation incomplete", call.retry(), None)
            }
            Installation::Unread | Installation::Failed => {
                ("could not read the installation result", status, None)
            }
            Installation::Refused(code, message) => {
                let (problem, command) = match code {
                    ErrorCode::OutcomeUnknown => (
                        "the installation outcome is unknown. Hooks may still be active",
                        status,
                    ),
                    ErrorCode::UnsupportedCapability => (
                        "restart or update the host before you retry setup",
                        Call::Restart.shows(),
                    ),
                    _ => {
                        surface.show(message.as_bytes());
                        ("installation failed", status)
                    }
                };
                (problem, command, Some(code))
            }
        };
        let reason = shown!("{}: {}. Run `{}`", agent.label(), problem, command);
        surface.say(&reason);
        next.push(Shown::said(command));
        failures.push(match code {
            Some(code) => shown!("{} ({})", reason, code.as_str()),
            None => reason,
        });
    }
    // Each agent said its own result above, with its own command; the step line repeats neither.
    // An agent that was connected counts as an act, whatever the others came to (the record and
    // the notice follow it). An install that failed fails the run, whatever word the step has, and
    // the run's document says which agent failed.
    let failed = !failures.is_empty();
    if failed || not_read {
        for line in left_off {
            surface.say(&line);
        }
        let words = |text| {
            let words = Words::of_lines(text, next);
            if failed {
                words.after_a_failure(Shown::joined(failures, ". "))
            } else {
                words
            }
        };
        if connected > 0 {
            Outcome::PartlyDone(words(None))
        } else if failed {
            Outcome::Failed(words(None))
        } else {
            Outcome::CouldNotRead(words(Some(Shown::said("nothing was changed"))))
        }
    } else if !left_off.is_empty() {
        let words = Words::plain(Shown::joined(left_off, " "));
        Outcome::LeftOff(if connected > 0 {
            words.after_a_change()
        } else {
            words
        })
    } else if connected > 0 {
        Outcome::Done
    } else {
        Outcome::AlreadyDone
    }
}

/// The page that says how to get the phone app.
const PHONE_PAGE: &str = "https://reach.kala.to/tester";

/// Whether a phone is paired with this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paired {
    /// A device is paired and its access has not ended.
    Yes,
    /// A device is paired and its access has ended: it is not paired as far as the phone goes.
    Ended,
    /// No device is paired.
    No,
}

/// Which devices are paired with this host, as the command line's own list says: what the read
/// wrote on its errors where the list could not be read, that is, where the command failed or its
/// text is not the successful list. The list is a JSON object whose `ok` is true and whose `devices`
/// is a sequence of objects that each say whether the device is `revoked`; a sequence in place of
/// the object, or an entry that is not an object, is not the list. A device whose access has ended
/// (`grant_expired`) is not paired.
fn devices_paired(surface: &dyn Surface) -> Result<Paired, Unread> {
    let ran = surface.invoke(&Call::DeviceList);
    let Some(Object(document)) = read::<Object<DeviceList>>(&ran) else {
        return Err(Unread::of(&ran));
    };
    if !document.ok {
        return Err(Unread::of(&ran));
    }
    let standing: Vec<&DeviceOne> = document
        .devices
        .iter()
        .map(|Object(device)| device)
        .filter(|device| !device.revoked)
        .collect();
    Ok(if standing.iter().any(|device| !device.grant_expired) {
        Paired::Yes
    } else if standing.is_empty() {
        Paired::No
    } else {
        Paired::Ended
    })
}

/// The `device list` answer. Every member is needed, and it is an object: a sequence in place of it,
/// or an entry that is not an object, is no list.
#[derive(Deserialize)]
struct DeviceList {
    ok: bool,
    devices: Vec<Object<DeviceOne>>,
}

/// Named limit: the list's own `feed_removed` member (a member of the list, not of a device) is not
/// read.
#[derive(Deserialize)]
struct DeviceOne {
    revoked: bool,
    /// The device's access has ended. The list always says so, and an entry that does not makes the
    /// list unreadable: a list that omits it is no evidence that the access stands.
    grant_expired: bool,
}

/// A JSON object and nothing else. A derived reader also takes a sequence for a struct, member by
/// member in the order of its fields, which a command that writes an object never writes.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyAnObject<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyAnObject<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(OnlyAnObject(PhantomData))
    }
}

fn pair(at: &Setting<'_>, go: Option<Go>) -> Outcome {
    let (host, plan, surface) = (at.host, at.plan, at.surface);
    let later = || {
        Outcome::Pending(Words::naming(
            shown!(
                "run `{}` when you are ready to pair your phone",
                Call::Pair.retry()
            ),
            [Call::Pair.retry()],
        ))
    };
    // The host must run: the list of devices is the host's, read at this step's own time.
    if let Some(outcome) = without_the_host(at) {
        return outcome;
    }
    // The list is read before any stop: a host that has a paired phone is done whatever way the run
    // goes, and a second run does not ask for a new owner. More devices are paired by `kr pair`.
    match devices_paired(surface) {
        Ok(Paired::Yes) => return Outcome::AlreadyDone,
        Ok(Paired::Ended) => {
            // A phone whose access has ended starts no pairing by itself: the person decides.
            return Outcome::Pending(Words::naming(
                shown!(
                    "a paired phone's access has ended. Run `{}`",
                    Call::Pair.retry()
                ),
                [Call::Pair.retry()],
            ));
        }
        Ok(Paired::No) => {}
        Err(why) => {
            // The first owner's invitation never starts on a list that was not read, and the line
            // names the command that shows why, never the pairing.
            why.show(surface);
            return Outcome::CouldNotRead(Words::naming(
                shown!(
                    "no pairing was started. Run `{}` to see why",
                    Call::DeviceList.shows()
                ),
                [Call::DeviceList.shows()],
            ));
        }
    }
    // A run that cannot ask the person stops here, and says why.
    if host.in_session {
        surface.say(&Shown::said(
            "   setup runs inside a KalaReach session, and pairing needs a terminal outside every session",
        ));
        return later();
    }
    if plan.yes() {
        surface.say(&Shown::said(
            "   --yes and --json stop before pairing: it needs you at the keyboard",
        ));
        return later();
    }
    let Some(go) = go else {
        return later();
    };
    surface.say(&shown!(
        "Get the app on your phone: {}",
        PHONE_PAGE.strip_prefix("https://").unwrap_or(PHONE_PAGE)
    ));
    // The pairing starts at once and waits for nothing but the person's own answers in it.
    // The one step that runs its command attached to the terminal: the person types the phone's
    // value in the child, and setup reads only the code it exited with, from the one
    // place that names the codes (`CliError`).
    let code = surface.attach(&Call::Pair, go);
    let is = |known: u8| code == Some(i32::from(known));
    if code == Some(0) {
        Outcome::Done
    } else if is(CliError::PAIRING_CANCELLED) || is(CliError::PAIRING_NOT_RENEWED) {
        // Nothing was paired, by the person's own choice or because the invitation ended.
        later()
    } else if is(CliError::PAIRING_NOT_KNOWN) {
        // The first command is the pairing that ran: it stays out of the list, which holds the
        // two acts still to do, the look first.
        Outcome::Failed(Words::naming(
            shown!(
                "`{}` could not tell whether your phone was paired, so it may be: run `{}` to look, \
                 and `{}` to pair again",
                Call::Pair.retry(),
                Call::DeviceList.shows(),
                Call::Pair.retry()
            ),
            [Call::DeviceList.shows(), Call::Pair.retry()],
        ))
    } else {
        Outcome::Failed(Words::naming(
            shown!(
                "`{}` did not finish: run it yourself to pair",
                Call::Pair.retry()
            ),
            [Call::Pair.retry()],
        ))
    }
}

/// What setup reads of the `account show` answer: that it says what the command always says, how
/// the sign-in stands, whether the host signs in nowhere, and whether the account's scopes hold the
/// relay's right. The account's own address and the scopes themselves are neither kept nor said.
#[derive(Deserialize)]
struct AccountDocument {
    ok: bool,
    state: String,
    #[serde(default)]
    unavailable: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

/// Where this computer's sign-in stands, from what `kr account show --json` said. Every state of
/// the command's document has an arm of its own, and an answer that is not that document is never
/// a sign-in that stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// An account is signed in, the host presents it, and the account holds the right to ask the
    /// relay for a lease.
    SignedIn,
    /// An account is signed in and the host presents it, without the right to ask the relay for a
    /// lease: the host asks for that right only where its configuration names the account service
    /// for the relay, as it read the configuration when it started.
    NoRelayRight,
    /// An account is signed in, and the host presents none while its configuration is as it is.
    Withheld,
    /// No account is signed in.
    SignedOut,
    /// A sign-in waits for the browser.
    Waiting,
    /// The browser's answer came back, and the daemon is finishing the sign-in.
    Finishing,
    /// The service ended the sign-in.
    Ended,
    /// The host's configuration lets it sign in nowhere, and no account stands.
    Unavailable,
    /// The command failed: no daemon answers.
    Silent,
    /// The command ended with success and said something that is not its document.
    Unread,
}

/// How the sign-in stands, from one run of `kr account show --json`.
fn standing(ran: &Ran) -> Standing {
    if !ran.ok {
        return Standing::Silent;
    }
    let Ok(document) = serde_json::from_slice::<AccountDocument>(&ran.output) else {
        return Standing::Unread;
    };
    if !document.ok {
        return Standing::Unread;
    }
    match (document.state.as_str(), document.unavailable.is_some()) {
        ("signed_in", false)
            if document
                .scopes
                .iter()
                .any(|scope| scope == RELAY_LEASE_SCOPE) =>
        {
            Standing::SignedIn
        }
        ("signed_in", false) => Standing::NoRelayRight,
        ("signed_in", true) => Standing::Withheld,
        ("signed_out" | "waiting_for_browser" | "finishing" | "ended", true) => {
            Standing::Unavailable
        }
        ("signed_out", false) => Standing::SignedOut,
        ("waiting_for_browser", false) => Standing::Waiting,
        ("finishing", false) => Standing::Finishing,
        ("ended", false) => Standing::Ended,
        _ => Standing::Unread,
    }
}

/// What setup reads of the `host network --json` answer: the one setting that says which service
/// is the host's relay. The key has to be there, and says nothing where the configuration selects
/// no relay.
#[derive(Deserialize)]
struct NetworkDocument {
    ok: bool,
    network: NetworkOne,
}

#[derive(Deserialize)]
struct NetworkOne {
    #[serde(rename = "relay.origin", deserialize_with = "nullable")]
    relay_origin: Option<String>,
}

/// Which service the host's configuration names as its relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Relay {
    /// The account service: the daemon asks for the relay's right when it signs in.
    Account,
    /// Another service, which asks nothing of this account.
    Another,
    /// None.
    Nothing,
    /// The command failed or said something that is not its document.
    Unread,
}

/// Which service the host's configuration names as its relay, from one run of
/// `kr host network --json`.
fn relay_of(ran: &Ran) -> Relay {
    let Some(document) = read::<NetworkDocument>(ran).filter(|document| document.ok) else {
        return Relay::Unread;
    };
    match document.network.relay_origin.as_deref() {
        Some(origin) if origin == ACCOUNT_ORIGIN => Relay::Account,
        Some(_) => Relay::Another,
        None => Relay::Nothing,
    }
}

/// Whether the start step of THIS run started the host: the host then read the configuration as it
/// stands now.
fn started_here(results: &[(Step, Outcome)]) -> bool {
    results
        .iter()
        .any(|(step, outcome)| *step == Step::Start && matches!(outcome, Outcome::Done))
}

/// What to say of a computer that is signed in and holds no right to the relay. The daemon asks for
/// that right only where the host's configuration names the account service as its relay, so what
/// the person does depends on what the configuration names. `after_this_sign_in` is whether the
/// read follows a sign-in that this run started: `Some` is the time that is left of the wait for
/// it, and the network read keeps to that time, and is not made where less than
/// [`SIGN_IN_LEAST_READ`] is left. `None` is the read of a computer that was signed in before.
fn without_the_relay_right(
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    after_this_sign_in: Option<Duration>,
) -> Outcome {
    let read = match after_this_sign_in {
        None => surface.invoke(&Call::NetworkShow),
        Some(left) if left >= SIGN_IN_LEAST_READ => surface.invoke_within(&Call::NetworkShow, left),
        Some(_) => return network_unread(),
    };
    match relay_of(&read) {
        // The host asked with the configuration as it stands, so the right is the service's to
        // give, and a restart would change nothing.
        Relay::Account if after_this_sign_in.is_some() && started_here(results) => fewer_rights(),
        Relay::Account => no_relay_right(),
        Relay::Nothing => names_no_relay(),
        // A host whose relay is another service needs no account: the step has nothing to do and
        // says nothing.
        Relay::Another => Outcome::AlreadyDone,
        Relay::Unread => {
            Unread::of(&read).show(surface);
            network_unread()
        }
    }
}

/// The words of a step that found the account signed in and presented nowhere. The sign-in is no
/// next act: the configuration comes first.
fn withheld() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this computer is signed in, but it presents no account while its configuration is as it \
             is; `{}` says why",
            Call::AccountShow.shows()
        ),
        [Call::AccountShow.shows()],
    ))
}

/// The words of a step that found the account signed in, without the right to ask the relay for a
/// lease, where the host may have asked before its configuration named the account service: the
/// host reads its configuration when it starts, so it restarts first, and then signs in again. The
/// last sentence is for a person who did both already, so that the remedy does not go round.
fn no_relay_right() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this computer is signed in, but the account lacks the relay's right. Run `{}`, then `{}`. \
             If that does not help, `{}` says what was granted",
            Call::Restart.retry(),
            Call::AccountSignIn.retry(),
            Call::AccountShow.shows()
        ),
        [
            Call::Restart.retry(),
            Call::AccountSignIn.retry(),
            Call::AccountShow.shows(),
        ],
    ))
}

/// The words of a step that found the account signed in without the relay's right, after a host
/// that this run started asked for it with the configuration as it stands: the service gave
/// fewer rights than the host asked for.
fn fewer_rights() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this computer is signed in, but the service granted fewer rights than this host asked \
             for; `{}` says which it granted",
            Call::AccountShow.shows()
        ),
        [Call::AccountShow.shows()],
    ))
}

/// The words of a step that found the account signed in, on a host whose configuration names no
/// relay: the daemon asks for the relay's right only for the account service, so the join comes
/// first, and a join never replaces a setting that the configuration holds.
fn names_no_relay() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this computer is signed in, but this host names no relay. Run `{}`, `{}`, then `{}`",
            Call::NetworkJoin.retry(),
            Call::Restart.retry(),
            Call::AccountSignIn.retry()
        ),
        [
            Call::NetworkJoin.retry(),
            Call::Restart.retry(),
            Call::AccountSignIn.retry(),
        ],
    ))
}

/// The words of a step that found the account signed in without the relay's right, and could not
/// read the host's network configuration to say why. The computer is signed in first.
fn network_unread() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this computer is signed in, but setup could not read the network configuration. `{}` \
             shows it, and `{}` shows the account's rights",
            Call::NetworkShow.retry(),
            Call::AccountShow.shows()
        ),
        [Call::NetworkShow.retry(), Call::AccountShow.shows()],
    ))
}

/// The words of a step that found the host's configuration letting it sign in nowhere: the
/// configuration comes first, and a sign-in fails until it is put right.
fn unavailable() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "this host's configuration lets it sign in nowhere; `{}` says why. If the \
             configuration was changed after the host started, run `{}` so that the host reads it \
             again. Run `{}` when that is put right",
            Call::AccountShow.shows(),
            Call::Restart.retry(),
            Call::AccountSignIn.retry()
        ),
        [
            Call::AccountShow.shows(),
            Call::Restart.retry(),
            Call::AccountSignIn.retry(),
        ],
    ))
}

/// The words of a sign-in that ended without an account. The sign-in is the next act, and the
/// closing sentence of the run names it. What the phone can still do without an account is said in
/// words that hold for every configuration of the host.
fn not_finished() -> Outcome {
    Outcome::Pending(Words::naming(
        shown!(
            "the sign-in ended with no account; `{}` says how it ended. Run `{}` to sign in again. \
             Without an account your phone reaches this computer only over a direct connection, when \
             both are on the same network",
            Call::AccountShow.shows(),
            Call::AccountSignIn.retry()
        ),
        [Call::AccountShow.shows(), Call::AccountSignIn.retry()],
    ))
}

/// The words of a sign-in that still waits for the browser: the browser is the next act.
fn waiting_for_the_browser() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "the sign-in still waits for the browser: finish it there. `{}` says where it stands, and \
             `{}` starts it again",
            Call::AccountShow.shows(),
            Call::AccountSignIn.retry()
        ),
        [Call::AccountShow.shows(), Call::AccountSignIn.retry()],
    ))
}

/// The words of a sign-in that the host is finishing: the next act is to look again.
fn finishing() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "the host is finishing the sign-in now; `{}` says when it is done",
            Call::AccountShow.shows()
        ),
        [Call::AccountShow.shows()],
    ))
}

/// The words of a read that no daemon answered, after a sign-in was started: where the sign-in
/// stands is not known, and the daemon comes first.
fn no_answer() -> Outcome {
    Outcome::Blocked(Words::naming(
        shown!(
            "the host's daemon did not answer, so setup cannot tell where the sign-in stands. Run \
             `{}`, then `{}`",
            Call::Restart.retry(),
            Call::AccountShow.shows()
        ),
        [Call::Restart.retry(), Call::AccountShow.shows()],
    ))
}

/// The words of a read whose answer is not the command's document, after a sign-in was started.
fn not_readable() -> Outcome {
    Outcome::Pending(Words::naming(
        shown!(
            "setup could not read where the sign-in stands; `{}` says where it stands",
            Call::AccountShow.shows()
        ),
        [Call::AccountShow.shows()],
    ))
}

/// How long setup waits for a sign-in that is open, and how often it looks while it waits.
const SIGN_IN_BOUND: Duration = Duration::from_secs(10 * 60);
const SIGN_IN_LOOK: Duration = Duration::from_secs(2);

/// The least time of the wait that a read of it is given: no read starts with less of the wait
/// left, so that a read never ends at its bound before it can answer.
const SIGN_IN_LEAST_READ: Duration = Duration::from_secs(1);

/// What setup says of a sign-in that is open while it has no address for it: the sign-in command
/// failed, was ended at its limit, or said something that is not its document. Nobody can reach
/// that sign-in, so setup does not wait for it. The one way on is a sign-in that starts afresh and
/// prints its own address, and then setup again.
fn no_address() -> Words {
    Words::naming(
        shown!(
            "a sign-in is open, but setup has no address for it. Run `{}` for a new one, then `{}` \
             again",
            Call::AccountSignIn.retry(),
            "kr setup"
        ),
        [Call::AccountSignIn.retry(), "kr setup"],
    )
}

/// What setup says once the sign-in is started and a browser page opened.
const SIGN_IN_WAIT: &str =
    "Sign in on the browser page that opened. Setup waits up to ten minutes.";

/// What setup says where no browser page opened, after the address that the person opens. Setup also
/// goes on at its time limit.
const SIGN_IN_GOES_ON: &str = "Setup waits up to ten minutes.";

/// Signs this computer in to a KalaReach account, so that the relay serves it. It starts a sign-in
/// only for a person who can answer, and never for a computer that is signed in. It waits for the
/// sign-in: it reads where the sign-in stands until it stands, until it has ended without a
/// sign-in, or until [`SIGN_IN_BOUND`]. A sign-in that is stopped or does not finish ends the step
/// as not done yet, never as a failure: the run goes on, and the pairing's code is never shown
/// while a sign-in that setup waits for is open.
fn account(at: &Setting<'_>, go: Option<Go>) -> Outcome {
    let (host, plan, surface, results) = (at.host, at.plan, at.surface, at.results);
    let later = || {
        Outcome::Pending(Words::naming(
            shown!(
                "run `{}` when you want your phone to reach this computer from another network",
                Call::AccountSignIn.retry()
            ),
            [Call::AccountSignIn.retry()],
        ))
    };
    // The command that shows the account finds this installation's environment, and makes it
    // where it is not there: where the host has not started it is not run, and nothing is written.
    if let Some(outcome) = without_the_host(at) {
        return outcome;
    }
    let shown_account = surface.invoke(&Call::AccountShow);
    match standing(&shown_account) {
        Standing::SignedIn => return Outcome::AlreadyDone,
        Standing::NoRelayRight => return without_the_relay_right(surface, results, None),
        Standing::Withheld => return withheld(),
        Standing::Unavailable => return unavailable(),
        // A command that failed or said something that is not its document: the step says that it
        // could not read, with the first line of what the command wrote, and starts nothing.
        Standing::Silent | Standing::Unread => {
            return unread_because(&Call::AccountShow, &Unread::of(&shown_account), surface);
        }
        // A sign-in that waits or finishes is no account yet: the step goes on to its sign-in.
        Standing::SignedOut | Standing::Waiting | Standing::Finishing | Standing::Ended => {}
    }
    if host.in_session {
        surface.say(&Shown::said(
            "setup runs inside a KalaReach session, and the sign-in needs a terminal outside every session",
        ));
        return later();
    }
    if plan.yes() {
        surface.say(&Shown::said(
            "--yes and --json stop before the sign-in: it needs you at the keyboard",
        ));
        return later();
    }
    // A sign-in that the run's course did not take is not started.
    let Some(go) = go else {
        return later();
    };
    surface.say(&Shown::said(
        "Signing in also lists this computer in your account.",
    ));
    // A Mac reached over a remote shell has a desktop, and the browser would open on its own
    // screen: the person's terminal is what counts. Where the person cannot see a page open, the
    // sign-in line gives the address, whatever the launcher answered.
    let seen = host.machine.desktop && !host.machine.remote;
    if !seen {
        surface.say(&no_display_sentence());
    }
    // The command asks the host's daemon, opens the browser detached, prints a document that says
    // whether the page opened and where it is, and ends. It reads nothing from the terminal, so it
    // runs as any command that changes something does: its input closed, its output held, and the
    // bound of a command. Setup says the one line that the person needs. The daemon holds the
    // sign-in open: where the command did not finish, a sign-in may be open anyway, so the state is
    // read either way.
    let ran = run_action(surface, &Call::AccountSignIn, go);
    wait_for_the_sign_in(surface, results, ran.ok.then(|| page_of(&ran, seen)))
}

/// What the sign-in command says of the page that the person signs in on.
#[derive(Deserialize)]
struct SignInDocument {
    opened: bool,
    authorise_url: String,
}

/// What the person does to sign in.
enum Page {
    /// A browser page opened where the person can see it.
    Opened,
    /// No page that the person can see opened: the person opens this address.
    Address(String),
    /// The command ended with success and said something that is not its document.
    Unknown,
}

/// What the sign-in command, which ended with success, said of the page. `seen` is whether the
/// person can see a page open on this computer: a launcher that says a page opened where the
/// person cannot see it (no display, a remote shell) opened none for them, and the address is given.
fn page_of(ran: &Ran, seen: bool) -> Page {
    match serde_json::from_slice::<SignInDocument>(&ran.output) {
        Ok(document) if document.opened && seen => Page::Opened,
        Ok(document) => Page::Address(document.authorise_url),
        Err(_) => Page::Unknown,
    }
}

/// Says what the person does to sign in, and that setup goes on after it. The page that opened is
/// named only where one opened and the person can see it; where none could open, or the person
/// cannot see it, the address that the command gives is.
fn say_how_to_sign_in(surface: &dyn Surface, page: &Page) {
    match page {
        Page::Opened => surface.say(&Shown::said(SIGN_IN_WAIT)),
        Page::Address(address) => {
            surface.show(
                format!("Open this address in a browser to sign this computer in: {address}")
                    .as_bytes(),
            );
            surface.say(&Shown::said(SIGN_IN_GOES_ON));
        }
        Page::Unknown => surface.say(&Shown::said(SIGN_IN_GOES_ON)),
    }
}

/// Whether a sign-in is open: it waits for the browser, or the browser's answer is being used.
const fn is_open(reading: Standing) -> bool {
    matches!(reading, Standing::Waiting | Standing::Finishing)
}

/// Reads where the sign-in stands until it stands, until it has ended without a sign-in, or until
/// [`SIGN_IN_BOUND`] has passed. Each read and each sleep is limited to the time that is left, so
/// the wait never runs past its bound, and no read starts with no time left. What the last read
/// says is the step's outcome, and its words say what the person does next. `page` is what the
/// sign-in command said, where it ended with success. The sentence that asks the person to sign in
/// is said before the first read of the wait where the command gave a page or an address. Where it
/// gave none (it failed, was ended at its limit, or its answer is not its document) a sign-in that
/// waits for the browser ends the step at once with the one way on, and a sign-in that is finishing
/// is waited for. No read starts with less than [`SIGN_IN_LEAST_READ`] of the wait left.
fn wait_for_the_sign_in(
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    page: Option<Page>,
) -> Outcome {
    let begun = surface.now();
    let left = || SIGN_IN_BOUND.saturating_sub(surface.now().saturating_duration_since(begun));
    // The person can reach the sign-in only where the command said a page that opened or an address.
    let reachable = matches!(page, Some(Page::Opened | Page::Address(_)));
    let mut said = false;
    if let Some(page) = page.filter(|_| reachable) {
        say_how_to_sign_in(surface, &page);
        said = true;
    }
    // The first read keeps to the time that is left, as every later one does: none starts with less
    // than the least read of the wait left.
    let mut reading = if left() >= SIGN_IN_LEAST_READ {
        standing(&surface.invoke_within(&Call::AccountShow, left()))
    } else {
        Standing::Unread
    };
    loop {
        // A sign-in that waits for the browser, with no address that setup can give, is never waited
        // for: nobody can finish it, so the one way on is said at once.
        if !reachable && reading == Standing::Waiting {
            return Outcome::Pending(no_address());
        }
        let open = is_open(reading);
        if open && !said {
            say_how_to_sign_in(surface, &Page::Unknown);
            said = true;
        }
        if !open || left() < SIGN_IN_LEAST_READ {
            return sign_in_outcome(reading, surface, results, left());
        }
        surface.wait(SIGN_IN_LOOK.min(left()));
        let time_left = left();
        if time_left < SIGN_IN_LEAST_READ {
            return sign_in_outcome(reading, surface, results, time_left);
        }
        reading = standing(&surface.invoke_within(&Call::AccountShow, time_left));
    }
}

/// What a read of the sign-in's state comes to as the step's outcome. `left` is what is left of the
/// wait: a read that the outcome needs keeps to it.
fn sign_in_outcome(
    reading: Standing,
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    left: Duration,
) -> Outcome {
    match reading {
        Standing::SignedIn => Outcome::Done,
        Standing::NoRelayRight => without_the_relay_right(surface, results, Some(left)),
        Standing::Withheld => withheld(),
        Standing::Unavailable => unavailable(),
        Standing::Waiting => waiting_for_the_browser(),
        Standing::Finishing => finishing(),
        Standing::SignedOut | Standing::Ended => not_finished(),
        Standing::Silent => no_answer(),
        Standing::Unread => not_readable(),
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::host_account::{
        AccountAttempt, AccountReport, AccountState, SignInUnavailable,
    };
    use kr_protocol::hostinfo::configuration::{ControllerStartup, DocumentState};
    use kr_protocol::scalars::{Digest256, Nullable, TimestampMs};
    use kr_protocol::skill::{AgentTarget, AgentToolsStatusResult, InstallScope, InstalledFile};
    use kr_shell_integration::contract::qualification::ShellKind;

    use super::{
        ACCOUNT_ORIGIN, PathBuf, Ran, Relay, ShellDocument, SkillDocument, Standing,
        StartupDocument, entries_in_place, read, relay_of, standing,
    };
    use crate::output::Document;
    use crate::shell::{EntryReport, ShellReport, document};
    use crate::{account, skill};

    /// What a status command wrote, as the reader gets it.
    fn said(document: &Document) -> Ran {
        Ran {
            ok: true,
            output: serde_json::to_vec(&document.json()).expect("a document"),
            ..Ran::default()
        }
    }

    /// What `kr shell status --json` writes for one shell, made by the command's own builder.
    fn written_by_the_command(installed: bool) -> Ran {
        let report = ShellReport {
            kind: ShellKind::Zsh,
            package: None,
            entries: vec![EntryReport {
                file: PathBuf::from("/home/someone/.zshrc"),
                path: "/home/someone/.zshrc".to_owned(),
                reason: "the interactive file this shell reads",
                installed,
                change: None,
            }],
        };
        Ran {
            ok: true,
            output: serde_json::to_vec(&document(&[report]).json()).expect("a document"),
            ..Ran::default()
        }
    }

    #[test]
    fn the_reader_takes_the_entries_the_command_writes() {
        let in_place = read::<ShellDocument>(&written_by_the_command(true)).expect("a document");
        assert!(entries_in_place(&in_place));
        let not_yet = read::<ShellDocument>(&written_by_the_command(false)).expect("a document");
        assert!(!entries_in_place(&not_yet));
    }

    /// What `agent_tools.status` answered for a Codex installation: the skill installed or not, the
    /// notes of what drifted, and whether the one installed file is as it was written.
    fn skill_status(installed: bool, drift: &[&str], file_intact: bool) -> AgentToolsStatusResult {
        let expected = Digest256::from_bytes([1; 32]);
        let on_disk = if file_intact {
            expected
        } else {
            Digest256::from_bytes([2; 32])
        };
        AgentToolsStatusResult {
            agent: AgentTarget::Codex,
            scope: InstallScope::User,
            root: "/home/someone/.codex".to_owned(),
            installed,
            skill_version: Nullable::null(),
            files: if installed {
                vec![InstalledFile {
                    path: "/home/someone/.codex/skills/kr/SKILL.md".to_owned(),
                    expected_digest: expected,
                    actual_digest: Nullable::some(on_disk),
                }]
            } else {
                Vec::new()
            },
            drift: drift.iter().map(|note| (*note).to_owned()).collect(),
            removal: Vec::new(),
        }
    }

    /// The document of `kr skill status --json`: the two calls of the command's own arm in the
    /// entry (`is_intact` for `ok`, `reported` for `status`). The arm sits in the binary, which a
    /// unit case cannot call, so the case makes the same two calls.
    #[test]
    fn the_reader_takes_the_skill_status_the_command_writes() {
        // (installed, drift, file intact, connected): only a whole installation is connected, and
        // every other state of this form is "not connected", never one that cannot be read.
        let states: [(bool, &[&str], bool, bool); 4] = [
            (false, &[], true, false),
            (
                true,
                &["the hook element for the end of a turn is missing"],
                true,
                false,
            ),
            (true, &[], false, false),
            (true, &[], true, true),
        ];
        for (installed, drift, file_intact, connected) in states {
            let result = skill_status(installed, drift, file_intact);
            let written = Document::new()
                .with("ok", skill::is_intact(&result))
                .with("status", skill::reported(&result));
            let super::Object(read) = read::<super::Object<SkillDocument>>(&said(&written))
                .expect("a document of this form");
            assert_eq!(read.ok, connected, "{installed} {drift:?} {file_intact}");
            assert_eq!(
                read.connected(super::Agent::Codex),
                Some(connected),
                "{installed} {drift:?} {file_intact}"
            );
        }
    }

    #[test]
    fn only_a_complete_failure_document_can_select_a_recovery_command() {
        use super::{Agent, ErrorCode, Installation, installation};

        let failure = serde_json::json!({
            "ok": false, "code": "OUTCOME_UNKNOWN", "message": "check status", "exit_code": 1
        });
        let read = |document: &serde_json::Value, ok| {
            installation(
                &Ran {
                    ok,
                    output: document.to_string().into_bytes(),
                    ..Ran::default()
                },
                Agent::Codex,
            )
        };
        assert!(matches!(
            read(&failure, false),
            Installation::Refused(ErrorCode::OutcomeUnknown, _)
        ));
        assert!(matches!(read(&failure, true), Installation::Unread));
        for (key, value) in [
            ("ok", serde_json::json!(true)),
            ("exit_code", serde_json::json!(0)),
            ("message", serde_json::Value::Null),
            ("code", serde_json::json!("OTHER")),
            ("code", serde_json::json!({"OUTCOME_UNKNOWN": null})),
            ("extra", serde_json::json!(true)),
        ] {
            let mut changed = failure.clone();
            changed[key] = value;
            assert!(
                matches!(read(&changed, false), Installation::Failed),
                "accepted malformed {key}"
            );
        }
        let array = serde_json::json!([false, "OUTCOME_UNKNOWN", "message", 1]);
        assert!(matches!(read(&array, false), Installation::Failed));
    }

    #[test]
    fn only_a_consistent_install_document_for_this_agent_can_finish() {
        use super::{Agent, Installation, installation};
        let complete = serde_json::json!({
            "ok": true, "install": {
                "agent": "codex", "scope": "user", "finished": true,
                "unresolved": [], "next_steps": []
            }
        });
        let result = |value: &serde_json::Value, ok| {
            installation(
                &Ran {
                    ok,
                    output: value.to_string().into_bytes(),
                    ..Ran::default()
                },
                Agent::Codex,
            )
        };
        assert!(matches!(
            result(&complete, true),
            Installation::Finished { trust_hooks: false }
        ));
        assert!(matches!(result(&complete, false), Installation::Failed));
        let skipped = serde_json::json!({"ok": true, "left_off": "codex"});
        assert!(matches!(result(&skipped, true), Installation::LeftOff));
        assert!(matches!(result(&skipped, false), Installation::Failed));
        let unfinished =
            serde_json::json!({"ok": false, "unfinished": "codex", "change": "removal"});
        assert!(matches!(
            result(&unfinished, true),
            Installation::Unfinished(super::UnfinishedInstallation::Removal)
        ));
        assert!(matches!(result(&unfinished, false), Installation::Failed));
        for invalid in [
            serde_json::json!({"ok": true, "unfinished": "codex", "change": "removal"}),
            serde_json::json!({"ok": false, "unfinished": "claude-code", "change": "removal"}),
            serde_json::json!({"ok": false, "unfinished": "codex", "change": "unknown"}),
            serde_json::json!({"ok": false, "unfinished": "codex", "change": {"removal": null}}),
            serde_json::json!({"ok": false, "unfinished": "codex"}),
            serde_json::json!({"ok": false, "unfinished": "codex", "change": "removal", "left_off":"codex"}),
            serde_json::json!({"ok": true, "left_off":"codex", "change":"removal"}),
            serde_json::json!([false, "codex", "removal"]),
            serde_json::json!({"ok": false, "left_off": "codex"}),
            serde_json::json!({"ok": true, "left_off": "claude-code"}),
            serde_json::json!({"ok": true, "left_off": "codex", "install": complete["install"]}),
        ] {
            assert!(matches!(result(&invalid, true), Installation::Unread));
        }
        let duplicate = Ran {
            ok: true,
            output:
                br#"{"ok":false,"unfinished":"codex","change":"removal","change":"unconfirmed"}"#
                    .to_vec(),
            ..Ran::default()
        };
        assert!(matches!(
            installation(&duplicate, Agent::Codex),
            Installation::Unread
        ));
        for (path, changed) in [
            ("/ok", serde_json::json!(false)),
            ("/install/agent", serde_json::json!("claude-code")),
            ("/install/scope", serde_json::json!("project")),
            ("/install/finished", serde_json::json!(false)),
            ("/install/unresolved", serde_json::json!(["pending"])),
            ("/install/next_steps", serde_json::Value::Null),
            (
                "/install",
                serde_json::json!(["codex", "user", true, [], []]),
            ),
            ("", serde_json::json!([true, complete["install"]])),
        ] {
            let mut answer = complete.clone();
            *answer.pointer_mut(path).expect("a field") = changed;
            assert!(
                matches!(result(&answer, true), Installation::Unread),
                "{path}"
            );
        }
        assert!(matches!(
            result(&serde_json::json!({}), true),
            Installation::Unread
        ));
    }

    /// The document of `kr host startup --json`. The command writes it inline from a live
    /// environment, so the case writes the fields the step reads in the command's own form, with
    /// the command's own words for each state of the configuration document and each start.
    #[test]
    fn the_reader_takes_the_start_the_command_writes() {
        let startup = |controller: Option<&'static str>, state: DocumentState| {
            let one = Document::new()
                .with("controller", controller)
                .with("source", "default")
                .with("document_state", state.as_str());
            said(
                &Document::new()
                    .with("ok", true)
                    .with("environment_id", "x")
                    .with("startup", one),
            )
        };
        for state in [
            DocumentState::Absent,
            DocumentState::Loaded,
            DocumentState::UnknownVersion,
            DocumentState::Unreadable,
            DocumentState::Invalid,
        ] {
            let read = read::<StartupDocument>(&startup(None, state)).expect("a document");
            assert_eq!(read.startup.controller, None);
            assert_eq!(read.startup.usable(), !state.is_a_problem(), "{state:?}");
        }
        for chosen in ControllerStartup::ALL {
            let read =
                read::<StartupDocument>(&startup(Some(chosen.as_str()), DocumentState::Loaded))
                    .expect("a document");
            assert_eq!(
                read.startup
                    .controller
                    .as_deref()
                    .and_then(ControllerStartup::from_wire),
                Some(chosen)
            );
        }
    }

    /// A report of where the host's sign-in stands, in `state`.
    fn account_report(state: AccountState) -> AccountReport {
        AccountReport {
            service: Nullable::some("https://account.example".to_owned()),
            unavailable: Nullable::null(),
            state,
            last_attempt: Nullable::null(),
        }
    }

    fn signed_in(email: Option<&str>) -> AccountState {
        AccountState::SignedIn {
            origin: "https://account.example".to_owned(),
            email: email.map_or_else(Nullable::null, |email| Nullable::some(email.to_owned())),
            scopes: vec!["relay.lease".to_owned()],
        }
    }

    fn waiting() -> AccountState {
        AccountState::WaitingForBrowser {
            authorise_url: "https://account.example/authorise".to_owned(),
            redirect_address: "127.0.0.1:8765".to_owned(),
            expires_at_ms: TimestampMs::new(1),
        }
    }

    /// What `kr account show --json` writes for `report`, made by the command's own function.
    fn account_written(report: &AccountReport) -> Ran {
        said(&account::document(report))
    }

    const UNAVAILABLE: [SignInUnavailable; 3] = [
        SignInUnavailable::NoManagedService,
        SignInUnavailable::BrokerIsAnotherService,
        SignInUnavailable::NotUsable,
    ];

    const ATTEMPTS: [AccountAttempt; 11] = [
        AccountAttempt::SignedIn,
        AccountAttempt::Refused,
        AccountAttempt::ServiceRefused,
        AccountAttempt::NotForThisAttempt,
        AccountAttempt::PortBusy,
        AccountAttempt::TimedOut,
        AccountAttempt::NotKept,
        AccountAttempt::Unreachable,
        AccountAttempt::Superseded,
        AccountAttempt::ListenerFailed,
        AccountAttempt::CallOpen,
    ];

    #[test]
    fn the_reader_takes_a_signed_in_document_the_command_writes() {
        for email in [Some("someone@example.com"), None] {
            let ran = account_written(&account_report(signed_in(email)));
            assert_eq!(standing(&ran), Standing::SignedIn, "{email:?}");
        }
    }

    #[test]
    fn the_reader_takes_a_signed_in_document_without_the_relays_right_as_not_served() {
        for scopes in [Vec::new(), vec!["backup.write".to_owned()]] {
            let state = AccountState::SignedIn {
                origin: "https://account.example".to_owned(),
                email: Nullable::null(),
                scopes,
            };
            let ran = account_written(&account_report(state));
            assert_eq!(standing(&ran), Standing::NoRelayRight);
        }
    }

    /// The documents that the integration cases give to the stand-in are fixture texts. Each is
    /// exactly what the command's own function writes for the report that is named beside it.
    #[test]
    fn the_fixture_documents_are_what_the_command_writes() {
        let without_service = |state: AccountState| {
            let mut report = account_report(state);
            report.service = Nullable::null();
            report.unavailable = Nullable::some(SignInUnavailable::NoManagedService);
            report
        };
        let signed_in_with = |scopes: Vec<String>| AccountState::SignedIn {
            origin: "https://account.example".to_owned(),
            email: Nullable::null(),
            scopes,
        };
        let fixtures = [
            (
                "signed_out",
                include_str!("../../tests/fixtures/account_show/signed_out.json"),
                account_report(AccountState::SignedOut),
            ),
            (
                "waiting_for_browser",
                include_str!("../../tests/fixtures/account_show/waiting_for_browser.json"),
                account_report(waiting()),
            ),
            (
                "finishing",
                include_str!("../../tests/fixtures/account_show/finishing.json"),
                account_report(AccountState::Finishing),
            ),
            (
                "ended",
                include_str!("../../tests/fixtures/account_show/ended.json"),
                account_report(AccountState::Ended),
            ),
            (
                "signed_in",
                include_str!("../../tests/fixtures/account_show/signed_in.json"),
                account_report(signed_in(None)),
            ),
            (
                "signed_in_without_the_right",
                include_str!("../../tests/fixtures/account_show/signed_in_without_the_right.json"),
                account_report(signed_in_with(Vec::new())),
            ),
            (
                "signed_in_withheld",
                include_str!("../../tests/fixtures/account_show/signed_in_withheld.json"),
                without_service(signed_in(None)),
            ),
            (
                "unavailable",
                include_str!("../../tests/fixtures/account_show/unavailable.json"),
                without_service(AccountState::SignedOut),
            ),
        ];
        for (name, fixture, report) in fixtures {
            let written = serde_json::to_string_pretty(&account::document(&report).json())
                .expect("a document");
            assert_eq!(written, fixture, "{name}");
        }
    }

    #[test]
    fn the_reader_takes_a_signed_in_document_of_a_host_that_presents_none_as_withheld() {
        for unavailable in UNAVAILABLE {
            let mut report = account_report(signed_in(None));
            report.unavailable = Nullable::some(unavailable);
            assert_eq!(
                standing(&account_written(&report)),
                Standing::Withheld,
                "{unavailable:?}"
            );
        }
    }

    #[test]
    fn the_reader_takes_a_signed_out_document_the_command_writes_as_signed_out() {
        // Whatever the last attempt was, even one that signed in: the state decides.
        let mut report = account_report(AccountState::SignedOut);
        assert_eq!(standing(&account_written(&report)), Standing::SignedOut);
        for attempt in ATTEMPTS {
            report.last_attempt = Nullable::some(attempt);
            assert_eq!(
                standing(&account_written(&report)),
                Standing::SignedOut,
                "{attempt:?}"
            );
        }
    }

    #[test]
    fn the_reader_takes_a_waiting_document_the_command_writes_as_waiting() {
        let ran = account_written(&account_report(waiting()));
        assert_eq!(standing(&ran), Standing::Waiting);
    }

    #[test]
    fn the_reader_takes_a_finishing_document_the_command_writes_as_finishing() {
        let ran = account_written(&account_report(AccountState::Finishing));
        assert_eq!(standing(&ran), Standing::Finishing);
    }

    #[test]
    fn the_reader_takes_an_ended_document_the_command_writes_as_ended() {
        let ran = account_written(&account_report(AccountState::Ended));
        assert_eq!(standing(&ran), Standing::Ended);
    }

    #[test]
    fn the_reader_takes_a_host_that_signs_in_nowhere_as_unavailable() {
        for unavailable in UNAVAILABLE {
            for state in [
                AccountState::SignedOut,
                waiting(),
                AccountState::Finishing,
                AccountState::Ended,
            ] {
                let mut report = account_report(state);
                report.unavailable = Nullable::some(unavailable);
                // A host with no service names none.
                report.service = Nullable::null();
                assert_eq!(
                    standing(&account_written(&report)),
                    Standing::Unavailable,
                    "{unavailable:?}"
                );
            }
        }
    }

    #[test]
    fn an_answer_that_is_not_the_document_is_never_a_sign_in_that_stands() {
        // No daemon answers: the command failed, even where it printed a document.
        assert_eq!(standing(&Ran::default()), Standing::Silent);
        let mut failed = account_written(&account_report(signed_in(None)));
        failed.ok = false;
        assert_eq!(standing(&failed), Standing::Silent);
        // The command ended with success and said something that is not its document.
        for text in [
            "",
            "not a document",
            "[]",
            "{}",
            r#"{"ok":true}"#,
            r#"{"state":"signed_in"}"#,
            r#"{"ok":false,"state":"signed_in"}"#,
            r#"{"ok":true,"state":"signed_in "}"#,
            r#"{"ok":true,"state":"from_a_newer_kr"}"#,
            r#"{"ok":true,"state":7}"#,
            r#"{"ok":true,"state":"signed_in","unavailable":7}"#,
        ] {
            let ran = Ran {
                ok: true,
                output: text.as_bytes().to_vec(),
                ..Ran::default()
            };
            assert_eq!(standing(&ran), Standing::Unread, "{text}");
        }
    }

    /// What `kr host network --json` writes for a relay setting, as the reader gets it: the
    /// command's `network` document names each of its eight settings, and the relay's is null
    /// where the configuration selects none.
    fn network_says(relay: Option<&str>) -> Ran {
        let network = serde_json::json!({
            "network.enabled": true,
            "network.relay_urls": [],
            "network.pkarr_publisher_url": null,
            "network.pkarr_resolver_url": null,
            "network.dns_origin": null,
            "authority.origin": null,
            "mailbox.origin": null,
            "relay.origin": relay,
        });
        Ran {
            ok: true,
            output: serde_json::to_vec(&serde_json::json!({ "ok": true, "network": network }))
                .expect("a document"),
            ..Ran::default()
        }
    }

    #[test]
    fn the_reader_names_the_service_that_the_configuration_selects_as_the_relay() {
        assert_eq!(
            relay_of(&network_says(Some(ACCOUNT_ORIGIN))),
            Relay::Account
        );
        assert_eq!(
            relay_of(&network_says(Some("https://relay.example"))),
            Relay::Another
        );
        // The account's own address with one more character is another service.
        let longer = format!("{ACCOUNT_ORIGIN}/");
        assert_eq!(relay_of(&network_says(Some(&longer))), Relay::Another);
        assert_eq!(relay_of(&network_says(None)), Relay::Nothing);
    }

    /// The documents that the integration cases give to the stand-in read as the relay that each
    /// is named for: the one that names the account service holds this build's own address.
    #[test]
    fn the_fixture_documents_of_the_network_read_as_the_relay_they_are_named_for() {
        let fixtures = [
            (
                include_str!("../../tests/fixtures/network_show/account_relay.json"),
                Relay::Account,
            ),
            (
                include_str!("../../tests/fixtures/network_show/no_relay.json"),
                Relay::Nothing,
            ),
            (
                include_str!("../../tests/fixtures/network_show/another_relay.json"),
                Relay::Another,
            ),
        ];
        for (text, relay) in fixtures {
            let ran = Ran {
                ok: true,
                output: text.as_bytes().to_vec(),
                ..Ran::default()
            };
            assert_eq!(relay_of(&ran), relay, "{text}");
        }
    }

    #[test]
    fn an_answer_that_is_not_the_network_document_names_no_relay() {
        let mut failed = network_says(Some(ACCOUNT_ORIGIN));
        failed.ok = false;
        assert_eq!(relay_of(&failed), Relay::Unread);
        assert_eq!(relay_of(&Ran::default()), Relay::Unread);
        for text in [
            "",
            "not a document",
            "{}",
            r#"{"ok":true}"#,
            r#"{"ok":true,"network":{}}"#,
            r#"{"ok":false,"network":{"relay.origin":null}}"#,
            r#"{"ok":true,"network":{"relay.origin":7}}"#,
            r#"{"ok":true,"network":{"relay.origin":["https://reach.kala.to"]}}"#,
        ] {
            let ran = Ran {
                ok: true,
                output: text.as_bytes().to_vec(),
                ..Ran::default()
            };
            assert_eq!(relay_of(&ran), Relay::Unread, "{text}");
        }
    }
}
