//! The steps of `kr setup` and the seam they work through.
//!
//! A step reads what is already done and does what is left through the [`Surface`]: the one place
//! that talks to the person and runs this program's own commands. The run asks once, before the
//! first step ([`opening`]); no step asks. A later part adds a step by adding a [`Step`], a [`Call`]
//! for each command it runs and an arm of `run_step`; nothing here changes shape.

use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_client::services::account::{ACCOUNT_ORIGIN, RELAY_LEASE_SCOPE};
use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::hostinfo::configuration::{ControllerStartup, DocumentState};
use kr_shell_integration::host::startup::HomeLayout;
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};

use super::course::{Course, Devices, Go};
use super::plan::{Outcome, Plan, Record, Step};
use super::start::Machine;
use super::{login, path, start};
use crate::account::no_display_sentence;
use crate::error::CliError;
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
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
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
}

kr_client::debug_as_name!(Call);

impl Call {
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
                vec!["skill", "install", "--agent", agent.id(), "--scope", "user"]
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
        }
    }

    /// Whether the command prints a JSON document that the run reads. Such a command's output is
    /// never summary lines for the person: every run holds it, and a step reads it.
    #[must_use]
    pub fn prints_a_document(&self) -> bool {
        self.arguments().contains(&"--json")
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
    /// [`run_action`] shows both only where the command did not end with success. A run under
    /// `--yes` lets the command write its own summary lines to the terminal as it goes, and gives
    /// none back.
    fn act(&self, call: &Call) -> Ran;
    /// Shows what a command printed, line by line, as the command wrote it.
    fn show(&self, printed: &[u8]);
    /// Throws away what the person typed before now and has not been read, says a prompt, and reads
    /// one line from the person's own terminal, never from standard input. Gives the line without
    /// its line ending, or nothing where the input ended, the read failed or no terminal could be
    /// opened. An interrupt is not an answer: it ends the run.
    fn ask(&self, prompt: &Shown) -> Option<String>;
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
    /// Whether this installation's environment identity is recorded.
    pub environment: Environment,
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
    status: SkillOne,
}

impl SkillDocument {
    /// Whether the agent is connected whole. Every other answer of this form is "not connected".
    fn connected(&self) -> bool {
        self.ok && self.status.is_connected()
    }
}

#[derive(Deserialize)]
struct SkillOne {
    installed: bool,
    /// What no longer matches the record: a hook element that is missing, or an older skill. An
    /// agent that was connected before the hook elements existed has gaps here.
    drift: Vec<String>,
}

impl SkillOne {
    /// Whether the agent is connected whole: installed, with nothing that no longer matches.
    fn is_connected(&self) -> bool {
        self.installed && self.drift.is_empty()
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

    pub(super) fn show(&self, surface: &dyn Surface) {
        surface.show(&self.0);
    }
}

/// The outcome of a step whose state could not be read: it does nothing, and says what to run.
pub(super) fn unread(call: &Call) -> Outcome {
    Outcome::Pending(shown!(
        "could not read what is already done; nothing was changed. Run `{}` when you can",
        call.retry()
    ))
}

/// The one short line of a step that changed something. A step that found its work done, or had
/// none, says nothing. The boot start, with lingering that it needs, is one line: it is said where
/// the lingering step ends, and not before.
fn done_line(step: Step, outcome: &Outcome, results: &[(Step, Outcome)]) -> Option<&'static str> {
    let boot_made = results
        .iter()
        .any(|(one, came)| *one == Step::Boot && matches!(came, Outcome::Done));
    match (step, outcome) {
        (Step::Path, Outcome::Done) => {
            Some("kr is on your search path. Open a new terminal to use it.")
        }
        (Step::Shell, Outcome::Done) => Some("Your shell has the KalaReach entry."),
        (Step::Start, Outcome::Done) => Some("KalaReach is running."),
        (Step::Login, Outcome::Done) => Some("It starts each time you sign in."),
        (Step::Linger, Outcome::Done) => Some("It starts each time this computer starts."),
        (Step::Linger, Outcome::AlreadyDone) if boot_made => {
            Some("It starts each time this computer starts.")
        }
        (Step::Power, Outcome::Done) => {
            Some("This computer stays awake while an agent works, on mains power only.")
        }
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
) {
    // A sign-in that did not finish is said once, by the line that ends the run.
    if step == Step::Account && matches!(outcome, Outcome::Pending(_) | Outcome::Blocked(_)) {
        return;
    }
    if let Some(line) = done_line(step, outcome, results) {
        surface.say(&Shown::said(line));
    } else if let Some(detail) = outcome.detail() {
        surface.say(&shown!(
            "{}: {}: {}",
            step.title(),
            outcome.word(),
            detail.clone()
        ));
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
        match serde_json::from_slice::<FailureDocument>(&ran.output) {
            Ok(failure) if !failure.ok => surface.show(failure.message.as_bytes()),
            _ => surface.show(&ran.output),
        }
        surface.show(&ran.errors);
    }
    ran
}

/// What a step ends as where its own read finds work that the run's course did not take: it changes
/// nothing, and says that the opening did not name it. The words name the step's own command, which
/// the person runs to do it: another run of setup with the same choices would decide the same.
pub(super) fn not_in_the_course(command: &'static str) -> Outcome {
    Outcome::Pending(shown!(
        "this run did not list it, so nothing was changed; run `{}` to do it",
        command
    ))
}

/// Runs one command and turns a failure into the outcome that says what to run by hand.
pub(super) fn act(surface: &dyn Surface, call: &Call, go: Go) -> Outcome {
    if run_action(surface, call, go).ok {
        Outcome::Done
    } else {
        Outcome::Failed(shown!(
            "`{}` did not finish: run it yourself to see why",
            call.retry()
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
    let mut results = Vec::new();
    for step in Step::ALL {
        if step == Step::Account {
            keep(record, super::plan::acted(&results));
        }
        let outcome = if plan.skips(step) {
            Outcome::Skipped
        } else if !plan.takes(step) {
            Outcome::Declined
        } else if course.left_off(step) {
            Outcome::Skipped
        } else {
            run_step(step, host, plan, course, surface, record, &results)
        };
        say_the_end_of(surface, step, &outcome, &results);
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

/// Runs one step. `results` are what the steps before it came to in this run. The step gets the
/// right to change something only where the `course` took it.
fn run_step(
    step: Step,
    host: &Host,
    plan: &Plan,
    course: &Course,
    surface: &dyn Surface,
    record: &mut Record,
    results: &[(Step, Outcome)],
) -> Outcome {
    let go = course.go(step);
    match step {
        Step::Check => check(host, surface),
        Step::Path => put_on_path(host, surface, record, go),
        Step::Shell => shell_entry(surface, go),
        Step::Startup => choose_start(host, surface, go),
        Step::Network => join_network(surface, record, go),
        Step::Agents => connect_agents(host, surface, course, go),
        Step::Account => account(host, plan, surface, results, go),
        Step::Pair => pair(host, plan, course, surface, go),
        Step::Start => start::start_daemon(host, surface, go),
        Step::Login => login::login_item(host, surface, go),
        // The boot start is read from the host's start, which makes the host's identity where none
        // is recorded: where none is, neither the course nor this step reads it until a start in
        // this run has made one, and nothing has started yet.
        Step::Boot if nothing_started(host, results) => {
            surface.say(&Shown::said(
                "the host has not started yet, so there is no boot start to set up; run `kr setup` again after it has",
            ));
            Outcome::NotNeeded
        }
        Step::Linger if nothing_started(host, results) => Outcome::NotNeeded,
        Step::Boot => login::boot_start(host, surface, go),
        Step::Linger => login::lingering(host, surface, go),
        Step::Power => login::keep_awake(host, surface, no_identity(host, results), go),
    }
}

/// Whether no identity is recorded and the start step of THIS run has not made one: what an earlier
/// run recorded of the start says nothing about the identity that stands now. The commands that
/// read the host's state make the identity where there is none.
fn no_identity(host: &Host, results: &[(Step, Outcome)]) -> bool {
    let started_here = results
        .iter()
        .any(|(step, outcome)| *step == Step::Start && outcome.holds());
    matches!(host.environment, Environment::Absent) && !started_here
}

/// Whether no identity is recorded and the start step of this run has not made one: on Linux, where
/// the boot start is offered. The commands that read the boot start would make the identity.
fn nothing_started(host: &Host, results: &[(Step, Outcome)]) -> bool {
    !host.macos && no_identity(host, results)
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

/// Whether the files that decide hold no block for this `kr` yet: the path step has a file to write.
pub(super) fn path_has_work(host: &Host) -> bool {
    let path::Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos)
    else {
        return false;
    };
    files.iter().any(|profile| {
        matches!(
            path::held(profile, &host.home, &host.kr_directory),
            Ok(path::Held::No)
        )
    })
}

fn put_on_path(host: &Host, surface: &dyn Surface, record: &mut Record, go: Option<Go>) -> Outcome {
    let path::Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos)
    else {
        return Outcome::Pending(by_hand(&host.kr_directory, host.shell.as_deref()));
    };
    // The files decide, and never the search path of this terminal: it can be set for this one
    // shell, and a new terminal reads the files.
    let mut missing = Vec::new();
    for profile in &files {
        match path::held(profile, &host.home, &host.kr_directory) {
            Ok(path::Held::Yes) => {}
            Ok(path::Held::No) => missing.push(profile),
            Ok(path::Held::Another(words)) => return Outcome::Pending(words),
            Err(reason) => return Outcome::Failed(reason),
        }
    }
    let here: Vec<PathBuf> = files.iter().map(|profile| profile.file.clone()).collect();
    if missing.is_empty() {
        record.path_files = here;
        return Outcome::AlreadyDone;
    }
    // The path has no command of its own: setup writes the block.
    let Some(go) = go else {
        return not_in_the_course("kr setup");
    };
    for profile in missing {
        match path::add(profile, &host.home, &host.kr_directory, go) {
            Ok(path::Added::Written | path::Added::Already) => {}
            Err(reason) => {
                surface.say(&shown!(
                    "to do it yourself, put {} on your search path",
                    Shown::root(&host.kr_directory)
                ));
                return Outcome::Failed(reason);
            }
        }
    }
    record.path_files = here;
    Outcome::Done
}

/// Whether every shell that `kr shell status` lists has each file of its entry in place.
fn entries_in_place(document: &ShellDocument) -> bool {
    !document.shells.is_empty()
        && document.shells.iter().all(|shell| {
            !shell.entries.is_empty() && shell.entries.iter().all(|entry| entry.installed)
        })
}

/// Whether `kr shell status` says that an entry is still to write. A status that cannot be read
/// says nothing, and the step then names what to run.
pub(super) fn shell_has_work(surface: &dyn Surface) -> bool {
    read::<ShellDocument>(&surface.invoke(&Call::ShellStatus))
        .is_some_and(|document| !entries_in_place(&document))
}

fn shell_entry(surface: &dyn Surface, go: Option<Go>) -> Outcome {
    let ran = surface.invoke(&Call::ShellStatus);
    let Some(document) = read::<ShellDocument>(&ran) else {
        Unread::of(&ran).show(surface);
        return unread(&Call::ShellStatus);
    };
    if entries_in_place(&document) {
        return Outcome::AlreadyDone;
    }
    let Some(go) = go else {
        return not_in_the_course(Call::ShellInstall.retry());
    };
    act(surface, &Call::ShellInstall, go)
}

/// Whether a start is chosen: nothing chosen is work (`Ok(true)`), a start that stands is none
/// (`Ok(false)`), and where the answer cannot be used the outcome says what to run, with what the
/// read wrote on its errors, which the step shows before it.
fn start_is_to_choose(host: &Host, surface: &dyn Surface) -> Result<bool, (Outcome, Unread)> {
    // The command that shows the start finds this installation's environment, and makes it where
    // it is not there: it is not run only to read, and where no identity is recorded there is
    // nothing chosen to read.
    let chosen = match &host.environment {
        Environment::Absent => None,
        Environment::Unreadable(reason) => {
            return Err((
                Outcome::Pending(shown!(
                    "could not tell whether a start is chosen ({}); nothing was changed. Run `{}` when you can",
                    reason.clone(),
                    Call::StartupStandalone.retry()
                )),
                Unread::default(),
            ));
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
            document.startup.controller
        }
    };
    // A start that is chosen already stands: a service start is the person's own, and setup leaves
    // it.
    Ok(chosen
        .as_deref()
        .and_then(ControllerStartup::from_wire)
        .is_none())
}

/// Whether the step that chooses how the host starts has work: no start is chosen yet.
pub(super) fn startup_has_work(host: &Host, surface: &dyn Surface) -> bool {
    matches!(start_is_to_choose(host, surface), Ok(true))
}

fn choose_start(host: &Host, surface: &dyn Surface, go: Option<Go>) -> Outcome {
    match start_is_to_choose(host, surface) {
        Err((outcome, why)) => {
            why.show(surface);
            return outcome;
        }
        Ok(false) => return Outcome::AlreadyDone,
        Ok(true) => {}
    }
    let Some(go) = go else {
        return not_in_the_course(Call::StartupStandalone.retry());
    };
    act(surface, &Call::StartupStandalone, go)
}

fn join_network(surface: &dyn Surface, record: &Record, go: Option<Go>) -> Outcome {
    if record.holds(Step::Network) {
        return Outcome::AlreadyDone;
    }
    let Some(go) = go else {
        return not_in_the_course(Call::NetworkJoin.retry());
    };
    if run_action(surface, &Call::NetworkJoin, go).ok {
        Outcome::Done
    } else {
        Outcome::Pending(shown!(
            "not joined: `{}` did not finish; run it when you can",
            Call::NetworkJoin.retry()
        ))
    }
}

/// What the status of one agent said.
enum Connected {
    Yes,
    No,
    Unread(Unread),
}

/// What the status of `agent` says. The status command finds this installation's environment and
/// makes it where it is not there, so with no identity recorded the agent is not connected and
/// nothing is run.
fn agent_status(host: &Host, surface: &dyn Surface, agent: Agent) -> Connected {
    match &host.environment {
        Environment::Absent => Connected::No,
        Environment::Unreadable(_) => Connected::Unread(Unread::default()),
        Environment::Recorded => {
            let ran = surface.invoke(&Call::SkillStatus(agent));
            match read::<SkillDocument>(&ran) {
                // Connected means whole: installed, nothing drifted, every file intact. An agent
                // that is not installed or has gaps gets the install (again); only an answer that
                // cannot be read, or lacks a needed field, is unread.
                Some(document) if document.connected() => Connected::Yes,
                Some(_) => Connected::No,
                None => Connected::Unread(Unread::of(&ran)),
            }
        }
    }
}

/// The agents on the search path that the step would connect: those that are not connected whole.
pub(super) fn agents_to_connect(host: &Host, surface: &dyn Surface) -> Vec<Agent> {
    Agent::ALL
        .into_iter()
        .filter(|agent| host.on_path(agent.program()).is_some())
        .filter(|agent| matches!(agent_status(host, surface, *agent), Connected::No))
        .collect()
}

/// Connects the agents that the course lists. A read now can only do less than the course named: an
/// agent that shows work only at this read is left as it is, and the step says that the opening did
/// not list it.
fn connect_agents(host: &Host, surface: &dyn Surface, course: &Course, go: Option<Go>) -> Outcome {
    let (mut found, mut connected, mut already) = (0_u32, 0_u32, 0_u32);
    let mut failed = None;
    let mut unread_call = None;
    let mut unlisted = None;
    for agent in Agent::ALL {
        if host.on_path(agent.program()).is_none() {
            continue;
        }
        found += 1;
        match agent_status(host, surface, agent) {
            Connected::Yes => {
                already += 1;
                continue;
            }
            Connected::Unread(why) => {
                unread_call.get_or_insert((Call::SkillStatus(agent), why));
                continue;
            }
            Connected::No => {}
        }
        let Some(go) = go.filter(|_| course.agents().contains(&agent)) else {
            unlisted.get_or_insert(agent);
            continue;
        };
        match act(surface, &Call::SkillInstall(agent), go) {
            Outcome::Failed(reason) => failed = Some(reason),
            _ => {
                // Codex runs the hooks only after the person has opened it once and trusted them.
                surface.say(&Shown::said(match agent {
                    Agent::ClaudeCode => "Claude Code is connected.",
                    Agent::Codex => "Codex is connected. Open Codex once and trust its hooks.",
                }));
                connected += 1;
            }
        }
    }
    if let Some(reason) = failed {
        Outcome::Failed(reason)
    } else if let Some((call, why)) = unread_call {
        why.show(surface);
        unread(&call)
    } else if connected > 0 {
        // The agents that were connected say so above; one that is left as it is says so too.
        if let Some(agent) = unlisted
            && let Some(words) = not_in_the_course(Call::SkillInstall(agent).retry()).detail()
        {
            surface.say(words);
        }
        Outcome::Done
    } else if let Some(agent) = unlisted {
        not_in_the_course(Call::SkillInstall(agent).retry())
    } else if already > 0 {
        Outcome::AlreadyDone
    } else if found == 0 {
        Outcome::NotNeeded
    } else {
        Outcome::AlreadyDone
    }
}

/// The page that says how to get the phone app.
const PHONE_PAGE: &str = "https://reach.kala.to/tester";

/// Whether a device is paired with this host, as the command line's own list says: what the read
/// wrote on its errors where the list could not be read, that is, where the command failed or its
/// text is not the successful list. The list is a JSON object whose `ok` is true and whose `devices`
/// is a sequence of objects that each say whether the device is `revoked`; no member has a default,
/// and a sequence in place of the object, or an entry that is not an object, is not the list.
pub(super) fn devices_paired(surface: &dyn Surface) -> Result<bool, Unread> {
    let ran = surface.invoke(&Call::DeviceList);
    let Some(Object(document)) = read::<Object<DeviceList>>(&ran) else {
        return Err(Unread::of(&ran));
    };
    if !document.ok {
        return Err(Unread::of(&ran));
    }
    Ok(document
        .devices
        .iter()
        .any(|Object(device)| !device.revoked))
}

/// The `device list` answer. Every member is needed, and it is an object: a sequence in place of it,
/// or an entry that is not an object, is no list.
#[derive(Deserialize)]
struct DeviceList {
    ok: bool,
    devices: Vec<Object<DeviceOne>>,
}

#[derive(Deserialize)]
struct DeviceOne {
    revoked: bool,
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

fn pair(
    host: &Host,
    plan: &Plan,
    course: &Course,
    surface: &dyn Surface,
    go: Option<Go>,
) -> Outcome {
    let later = || {
        Outcome::Pending(shown!(
            "run `{}` when you are ready to pair your phone",
            Call::Pair.retry()
        ))
    };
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
    // A second run does not ask for a new owner: more devices are paired by `kr pair`. The list
    // that the run's course read decides; it is read here only where no daemon answered when the
    // course was made and this run has started it.
    let paired = match course.devices() {
        // The opening showed why a list that the course read could not be read.
        Devices::Read(paired) => paired.clone(),
        Devices::AfterStart => {
            let paired = devices_paired(surface);
            if let Err(why) = &paired {
                why.show(surface);
            }
            paired
        }
        // No daemon answers and this run started none: setup read nothing, which is not a read that
        // failed.
        Devices::NotRead => {
            return Outcome::Pending(shown!(
                "no daemon runs, so setup read no list of devices and started no pairing. Run `{}` \
                 to pair your phone",
                Call::Pair.retry()
            ));
        }
    };
    match paired {
        Ok(true) => return Outcome::AlreadyDone,
        Ok(false) => {}
        Err(_) => {
            // The first owner's invitation never starts on a list that was not read.
            return Outcome::Pending(shown!(
                "could not read which devices are paired, so no pairing was started. Run `{}` to \
                 pair your phone",
                Call::Pair.retry()
            ));
        }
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
        Outcome::Failed(shown!(
            "`{}` could not tell whether your phone was paired, so it may be: run `kr device list` \
             to look, and `{}` to pair again",
            Call::Pair.retry(),
            Call::Pair.retry()
        ))
    } else {
        Outcome::Failed(shown!(
            "`{}` did not finish: run it yourself to pair",
            Call::Pair.retry()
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
    Outcome::Blocked(shown!(
        "this computer is signed in, but it presents no account while its configuration is as it \
         is; `kr account show` says why"
    ))
}

/// The words of a step that found the account signed in, without the right to ask the relay for a
/// lease, where the host may have asked before its configuration named the account service: the
/// host reads its configuration when it starts, so it restarts first, and then signs in again. The
/// last sentence is for a person who did both already, so that the remedy does not go round.
fn no_relay_right() -> Outcome {
    Outcome::Blocked(shown!(
        "this computer is signed in, but the relay will not serve it: the account does not hold the \
         relay's right. Run `{}` so that the host reads its configuration again, then `{}` to sign \
         in again; `kr account show` says more. If you did both since this host's network \
         settings last changed, the service did not grant this account a relay: `kr account show` \
         says what it granted",
        Call::Restart.retry(),
        Call::AccountSignIn.retry()
    ))
}

/// The words of a step that found the account signed in without the relay's right, after a host
/// that this run started asked for it with the configuration as it stands: the service gave
/// fewer rights than the host asked for.
fn fewer_rights() -> Outcome {
    Outcome::Blocked(Shown::said(
        "this computer is signed in, but the service granted fewer rights than this host asked \
         for; `kr account show` says which it granted",
    ))
}

/// The words of a step that found the account signed in, on a host whose configuration names no
/// relay: the daemon asks for the relay's right only for the account service, so the join comes
/// first, and a join never replaces a setting that the configuration holds.
fn names_no_relay() -> Outcome {
    Outcome::Blocked(shown!(
        "this computer is signed in, but this host's configuration names no relay, so the account \
         holds no right to one. `{}` reads the KalaReach service's description and writes its \
         network settings into the configuration, and replaces none that the configuration \
         already holds; then run `{}` so that the host reads it, and `{}` to sign in again",
        Call::NetworkJoin.retry(),
        Call::Restart.retry(),
        Call::AccountSignIn.retry()
    ))
}

/// The words of a step that found the account signed in without the relay's right, and could not
/// read the host's network configuration to say why. The computer is signed in first.
fn network_unread() -> Outcome {
    Outcome::Blocked(shown!(
        "this computer is signed in; setup could not read this host's network configuration, so \
         it cannot say why the relay will not serve it. `{}` shows the configuration, and `kr \
         account show` says which rights the account holds",
        Call::NetworkShow.retry()
    ))
}

/// The words of a step that found the host's configuration letting it sign in nowhere: the
/// configuration comes first, and a sign-in fails until it is put right.
fn unavailable() -> Outcome {
    Outcome::Blocked(shown!(
        "this host's configuration lets it sign in nowhere; `kr account show` says why. If the \
         configuration was changed after the host started, run `{}` so that the host reads it \
         again. Run `{}` when that is put right",
        Call::Restart.retry(),
        Call::AccountSignIn.retry()
    ))
}

/// The words of a sign-in that ended without an account. The sign-in is the next act, and the
/// closing sentence of the run names it. What the phone can still do without an account is said in
/// words that hold for every configuration of the host.
fn not_finished() -> Outcome {
    Outcome::Pending(Shown::said(
        "the sign-in ended with no account; `kr account show` says how it ended. Without an \
         account your phone reaches this computer only over a direct connection, when both are on \
         the same network",
    ))
}

/// The words of a sign-in that still waits for the browser: the browser is the next act.
fn waiting_for_the_browser() -> Outcome {
    Outcome::Blocked(shown!(
        "the sign-in still waits for the browser: finish it there. `kr account show` says where it \
         stands, and `{}` starts it again",
        Call::AccountSignIn.retry()
    ))
}

/// The words of a sign-in that the host is finishing: the next act is to look again.
fn finishing() -> Outcome {
    Outcome::Blocked(Shown::said(
        "the host is finishing the sign-in now; `kr account show` says when it is done",
    ))
}

/// The words of a read that no daemon answered, after a sign-in was started: where the sign-in
/// stands is not known, and the daemon comes first.
fn no_answer() -> Outcome {
    Outcome::Blocked(shown!(
        "the host's daemon did not answer, so setup cannot tell where the sign-in stands. Run \
         `{}`, then `kr account show`",
        Call::Restart.retry()
    ))
}

/// The words of a read whose answer is not the command's document, after a sign-in was started.
fn not_readable() -> Outcome {
    Outcome::Pending(Shown::said(
        "setup could not read where the sign-in stands; `kr account show` says where it stands",
    ))
}

/// The words of a step that found no identity and no start in this run: the host comes first.
fn no_host_yet() -> Outcome {
    Outcome::Blocked(shown!(
        "the host has not started on this computer yet, and a sign-in needs a running host. Run \
         `{}` to start it, then `{}`",
        Call::Restart.retry(),
        Call::AccountSignIn.retry()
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
fn no_address() -> Shown {
    shown!(
        "A sign-in is open, but setup has no address for it. Run `{}` for a new one, then `kr setup` \
         again.",
        Call::AccountSignIn.retry()
    )
}

/// What setup says once the sign-in is started and a browser page opened.
const SIGN_IN_WAIT: &str =
    "Sign in on the browser page that opened. Setup goes on when you are signed in.";

/// What setup says where no browser page opened, after the address that the person opens.
const SIGN_IN_GOES_ON: &str = "Setup goes on when you are signed in.";

/// Signs this computer in to a KalaReach account, so that the relay serves it. It starts a sign-in
/// only for a person who can answer, and never for a computer that is signed in. It waits for the
/// sign-in: it reads where the sign-in stands until it stands, until it has ended without a
/// sign-in, or until [`SIGN_IN_BOUND`]. A sign-in that is stopped or does not finish ends the step
/// as not done yet, never as a failure: the run goes on, and the pairing's code is never shown
/// while a sign-in that setup waits for is open.
fn account(
    host: &Host,
    plan: &Plan,
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    go: Option<Go>,
) -> Outcome {
    let later = || {
        Outcome::Pending(shown!(
            "run `{}` when you want your phone to reach this computer from another network",
            Call::AccountSignIn.retry()
        ))
    };
    // The command that shows the account finds this installation's environment, and makes it
    // where it is not there: with no identity recorded it is not run, and nothing is written.
    if no_identity(host, results) {
        return no_host_yet();
    }
    match standing(&surface.invoke(&Call::AccountShow)) {
        Standing::SignedIn => return Outcome::AlreadyDone,
        Standing::NoRelayRight => return without_the_relay_right(surface, results, None),
        Standing::Withheld => return withheld(),
        Standing::Unavailable => return unavailable(),
        Standing::Silent => {
            return Outcome::Blocked(shown!(
                "the host's daemon does not answer, so nothing was started. Run `{}` to start it, \
                 then `{}`",
                Call::Restart.retry(),
                Call::AccountSignIn.retry()
            ));
        }
        Standing::Unread => return unread(&Call::AccountShow),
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

/// Whether the sign-in step starts a sign-in in this run, by the conditions that [`account`] checks
/// in the same order: none inside a session, none where this computer is signed in or cannot sign
/// in, and, where the host's daemon does not answer, one only if this run starts the daemon. The
/// opening's list and the step both go by it. `daemon` says whether the daemon answers now, and
/// `starting` whether this run starts it. Where the daemon answers and the account cannot be read,
/// the result holds what the read wrote on its errors: that is neither work nor no work, and the
/// course says that it could not read it.
pub(super) fn sign_in_has_work(
    host: &Host,
    surface: &dyn Surface,
    daemon: bool,
    starting: bool,
) -> Result<bool, Unread> {
    if host.in_session {
        return Ok(false);
    }
    if !daemon {
        return Ok(starting);
    }
    let ran = surface.invoke(&Call::AccountShow);
    match standing(&ran) {
        Standing::SignedOut | Standing::Waiting | Standing::Finishing | Standing::Ended => Ok(true),
        Standing::Silent | Standing::Unread => Err(Unread::of(&ran)),
        Standing::SignedIn
        | Standing::NoRelayRight
        | Standing::Withheld
        | Standing::Unavailable => Ok(false),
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
    let mut reading = standing(&surface.invoke_within(&Call::AccountShow, left()));
    loop {
        // A sign-in that waits for the browser, with no address that setup can give, is never waited
        // for: nobody can finish it, so the one way on is said at once.
        if !reachable && reading == Standing::Waiting {
            let words = no_address();
            surface.say(&words);
            return Outcome::Pending(words);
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
            let read = read::<SkillDocument>(&said(&written)).expect("a document of this form");
            assert_eq!(read.ok, connected, "{installed} {drift:?} {file_intact}");
            assert_eq!(
                read.connected(),
                connected,
                "{installed} {drift:?} {file_intact}"
            );
        }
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
