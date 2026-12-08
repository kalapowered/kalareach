//! The steps of `kr setup` and the seam they work through.
//!
//! A step reads what is already done, says in one line what it is about to do, asks where it
//! changes something, and does it through the [`Surface`]: the one place that talks to the person
//! and runs this program's own commands. A later part adds a step by adding a [`Step`], a [`Call`]
//! for each command it runs and an arm of `run_step`; nothing here changes shape.

use std::path::{Path, PathBuf};

use kr_client::services::account::{ACCOUNT_ORIGIN, RELAY_LEASE_SCOPE};
use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::hostinfo::configuration::{ControllerStartup, DocumentState};
use kr_shell_integration::host::startup::HomeLayout;
use serde::Deserialize;
use serde::de::DeserializeOwned;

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

/// The identifier of a terminal program, as `kr host terminal-profile status` names it, after a
/// check of its characters.
#[derive(Clone, PartialEq, Eq)]
pub struct TerminalId(String);

kr_client::debug_as_name!(TerminalId);

impl TerminalId {
    /// The identifier, where it is one to 32 lower case letters, digits, dashes and underscores
    /// that start with a letter or a digit.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut characters = text.chars();
        let first = characters.next()?;
        let fits = (first.is_ascii_lowercase() || first.is_ascii_digit())
            && text.len() <= 32
            && characters.all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '_')
            });
        fits.then(|| Self(text.to_owned()))
    }

    /// The identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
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
    /// `kr host terminal-profile status --json`.
    ProfileStatus,
    /// `kr host terminal-profile install` for one terminal program.
    ProfileInstall(TerminalId),
    /// `kr pair` with no word: the guided pairing, which the person answers at the keyboard.
    Pair,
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
    /// `kr host power --set battery_too`.
    PowerBattery,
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
            Self::ProfileStatus => vec!["host", "terminal-profile", "status", "--json"],
            Self::ProfileInstall(terminal) => {
                vec!["host", "terminal-profile", "install", terminal.as_str()]
            }
            Self::Pair => vec!["pair"],
            Self::AccountShow => vec!["account", "show", "--json"],
            Self::AccountSignIn => vec!["account", "sign-in"],
            Self::Restart => vec!["host", "restart"],
            Self::PowerShow => vec!["host", "power", "--json"],
            Self::PowerMains => vec!["host", "power", "--set", "mains_only"],
            Self::PowerBattery => vec!["host", "power", "--set", "battery_too"],
            Self::LoginItemStatus => vec!["host", "login-item", "status", "--json"],
            Self::LoginItemInstall => vec!["host", "login-item", "install"],
            Self::StartupBoot => vec!["host", "startup", "--set", "service", "--boot"],
            Self::LingerStatus => vec!["host", "linger", "--json"],
            Self::LingerEnable => vec!["host", "linger", "--enable", "--json"],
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
            Self::ProfileStatus => "kr host terminal-profile status",
            Self::ProfileInstall(_) => "kr host terminal-profile install <terminal>",
            Self::Pair => "kr pair",
            Self::AccountShow | Self::AccountSignIn => "kr account sign-in",
            Self::Restart => "kr host restart",
            Self::PowerShow => "kr host power",
            Self::PowerMains => "kr host power --set mains_only",
            Self::PowerBattery => "kr host power --set battery_too",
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
    /// What it wrote on its standard output, up to the bound of the runner.
    pub output: Vec<u8>,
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
    /// Asks a yes or no question, and gives the answer. `default_yes` is the answer a bare return
    /// gives.
    fn confirm(&self, question: &Shown, default_yes: bool) -> bool;
    /// Runs one command of this program that only reads, and waits for it, within the bound that
    /// every command has. The command's input is closed, its output is captured and its errors are
    /// dropped.
    fn invoke(&self, call: &Call) -> Ran;
    /// Runs one command of this program that changes something, and waits for it, within a bound.
    /// Its own summary lines go to the terminal as the command writes them. Says whether it ended
    /// with success.
    fn act(&self, call: &Call) -> bool;
    /// Says a prompt and waits until the person presses Enter. Says whether Enter came: the end of
    /// the input, a read error and an interrupt are not an answer.
    fn pause(&self, prompt: &Shown) -> bool;
    /// Runs one command of this program as ONE child that holds the terminal's own input, output
    /// and errors, and gives the code it exited with, or nothing where it did not end on its own
    /// within its bound. Nothing is piped, and nothing it shows or reads is captured: a command
    /// that the person answers at the keyboard runs this way.
    fn attach(&self, call: &Call) -> Option<i32>;
}

/// Whether this installation has an environment identity yet. Reading it creates nothing, and a
/// command that would create it is not run before the person says yes.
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
    /// What setup reads of the computer to choose which questions to ask.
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

/// Whether two directories are the same one, by their real paths.
fn same_directory(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (std::fs::canonicalize(left), std::fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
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

/// The `terminal-profile status` answer.
#[derive(Deserialize)]
struct ProfileDocument {
    terminals: Vec<ProfileOne>,
}

#[derive(Deserialize)]
struct ProfileOne {
    terminal: String,
    installed: bool,
    profile: String,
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

/// The outcome of a step whose state could not be read: it does nothing, and says what to run.
fn unread(call: &Call) -> Outcome {
    Outcome::Pending(shown!(
        "could not read what is already done; nothing was changed. Run `{}` when you can",
        call.retry()
    ))
}

/// The terminal programs that are installed and have no profile yet.
fn terminals_without_profile(document: ProfileDocument) -> Vec<TerminalId> {
    document
        .terminals
        .iter()
        .filter(|one| one.installed && one.profile == "none")
        .filter_map(|one| TerminalId::parse(&one.terminal))
        .collect()
}

/// The words that close a step: its outcome, and what it adds.
fn closing(outcome: &Outcome) -> Shown {
    match outcome.detail() {
        Some(detail) => shown!("{}: {}", outcome.word(), detail.clone()),
        None => Shown::said(outcome.word()),
    }
}

/// Whether the step goes ahead: its question has the answer yes. Under `--yes` the answer is the
/// default of the step's question and nobody is asked.
pub(super) fn goes_ahead(step: Step, plan: &Plan, surface: &dyn Surface, question: &Shown) -> bool {
    if plan.yes() {
        step.default_yes()
    } else {
        surface.confirm(question, step.default_yes())
    }
}

/// Runs one command and turns a failure into the outcome that says what to run by hand.
pub(super) fn act(surface: &dyn Surface, call: &Call) -> Outcome {
    if surface.act(call) {
        Outcome::Done
    } else {
        Outcome::Failed(shown!(
            "`{}` did not finish: run it yourself to see why",
            call.retry()
        ))
    }
}

/// Runs every step the person did not skip, in order, and says each one before it acts. Setup
/// refuses to start, and changes nothing, as root and on a system that has no host.
pub fn execute(
    host: &Host,
    plan: &Plan,
    surface: &dyn Surface,
    record: &mut Record,
) -> Vec<(Step, Outcome)> {
    if let Some(reason) = host.refusal() {
        surface.say(&reason);
        surface.say(&Shown::said("Nothing was changed."));
        return Step::ALL
            .into_iter()
            .map(|step| (step, Outcome::Refused(reason.clone())))
            .collect();
    }
    // A person learns of the daily read before the first one: where it goes, what it tells the
    // site, and both ways to stop it. The words are the notice's own, and only a build that holds
    // the address of the pointer has any: a build without one reads nothing.
    let told = host
        .telling
        .as_deref()
        .is_some_and(|words| surface.told(words));
    let mut results = Vec::new();
    // Whether the account step started a sign-in: the sign-in finishes in the browser while the
    // steps after it run, and one read after them says where it stands.
    let mut sign_in_started = false;
    for (index, step) in Step::ALL.into_iter().enumerate() {
        surface.say(&shown!("{}. {}", index + 1, step.title()));
        surface.say(&shown!("   {}", step.does()));
        let outcome = if plan.skips(step) {
            Outcome::Skipped
        } else {
            run_step(
                step,
                host,
                plan,
                surface,
                record,
                &results,
                &mut sign_in_started,
            )
        };
        surface.say(&shown!("   {}", closing(&outcome)));
        record.note(step, &outcome);
        results.push((step, outcome));
    }
    if sign_in_started
        && let Some(index) = results.iter().position(|(step, _)| *step == Step::Account)
    {
        surface.say(&shown!(
            "{}. {} (read again)",
            index + 1,
            Step::Account.title()
        ));
        let outcome = read_the_sign_in(host, surface, &results);
        surface.say(&shown!("   {}", closing(&outcome)));
        record.note(Step::Account, &outcome);
        results[index].1 = outcome;
    }
    // The notice reads nothing until the mark stands, and setup writes nothing before a yes: the
    // mark goes down where its words were shown and a step ran.
    if told && super::plan::acted(&results) && update_notice::mark_told(&host.state_root).is_err() {
        surface.say(&Shown::said(
            "   could not record that you were told about the daily read, so it stays off until \
             setup runs again",
        ));
    }
    results
}

/// Runs one step. `results` are what the steps before it came to in this run, and
/// `sign_in_started` is set by the account step where it started a sign-in.
fn run_step(
    step: Step,
    host: &Host,
    plan: &Plan,
    surface: &dyn Surface,
    record: &mut Record,
    results: &[(Step, Outcome)],
    sign_in_started: &mut bool,
) -> Outcome {
    match step {
        Step::Check => check(host, surface),
        Step::Path => put_on_path(host, plan, surface, record),
        Step::Shell => shell_entry(plan, surface),
        Step::Startup => choose_start(host, plan, surface),
        Step::Network => join_network(plan, surface, record),
        Step::Agents => connect_agents(host, plan, surface),
        Step::Terminal => add_profile(host, plan, surface),
        Step::Account => account(host, plan, surface, results, sign_in_started),
        Step::Pair => pair(host, plan, surface),
        Step::Start => start::start_daemon(host, plan, surface),
        Step::Login => login::login_item(host, plan, surface),
        // The boot start is read from the host's start, which makes the host's identity where none
        // is recorded: that read is not made before a yes, and nothing has started yet.
        Step::Boot if nothing_started(host, results) => {
            surface.say(&Shown::said(
                "   the host has not started yet, so there is no boot start to set up; run `kr setup` again after it has",
            ));
            Outcome::NotNeeded
        }
        Step::Linger if nothing_started(host, results) => {
            surface.say(&Shown::said(
                "   lingering matters only with the boot start, which is not chosen and enabled",
            ));
            Outcome::NotNeeded
        }
        Step::Boot => login::boot_start(host, plan, surface),
        Step::Linger => login::lingering(host, plan, surface),
        Step::Power => login::keep_awake(host, plan, surface),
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

fn check(host: &Host, surface: &dyn Surface) -> Outcome {
    let system = if host.macos { "macOS" } else { "Linux" };
    surface.say(&shown!("   system: {}", system));
    surface.say(&shown!(
        "   kr: {}",
        Shown::root(&host.kr_directory.join("kr"))
    ));
    if !host.in_store {
        surface.say(&Shown::said(
            "   this kr is not part of a store, so the search path block names its own directory, which no update keeps",
        ));
    }
    let git = if host.on_path("git").is_some() {
        "Git: found"
    } else if host.macos {
        "Git: not found. Projects need it: run `xcode-select --install`"
    } else {
        "Git: not found. Projects need it: install your system's git package"
    };
    surface.say(&shown!("   {}", git));
    surface.say(&Shown::said(
        "   setup changes nothing as root, and runs as your own user",
    ));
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

/// One clause on whether the terminal that setup runs in finds this `kr`. It is no evidence for a
/// new terminal: this terminal's search path can be set for this one shell.
fn this_terminal(host: &Host) -> Shown {
    match host
        .on_path("kr")
        .and_then(|found| found.parent().map(Path::to_path_buf))
    {
        Some(directory) if same_directory(&directory, &host.kr_directory) => {
            Shown::said("this terminal already finds this kr, and a new terminal needs the block")
        }
        Some(directory) => shown!(
            "this terminal finds a kr in {}, not this one",
            Shown::root(&directory)
        ),
        None => Shown::said("this terminal does not find this kr yet"),
    }
}

fn put_on_path(host: &Host, plan: &Plan, surface: &dyn Surface, record: &mut Record) -> Outcome {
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
    let named = |profiles: &[&path::Profile]| {
        Shown::joined(
            profiles.iter().map(|profile| Shown::root(&profile.file)),
            " and ",
        )
    };
    let here: Vec<PathBuf> = files.iter().map(|profile| profile.file.clone()).collect();
    if missing.is_empty() {
        surface.say(&shown!(
            "   {} already hold the block",
            named(&files.iter().collect::<Vec<_>>())
        ));
        record.path_files = here;
        return Outcome::AlreadyDone;
    }
    let question = shown!(
        "   Add kr to your search path in {}? ({})",
        named(&missing),
        this_terminal(host)
    );
    if !goes_ahead(Step::Path, plan, surface, &question) {
        return Outcome::Declined;
    }
    for profile in missing {
        match path::add(profile, &host.home, &host.kr_directory) {
            Ok(path::Added::Written) => {
                surface.say(&shown!(
                    "   added the block to {}; open a new terminal to use it",
                    Shown::root(&profile.file)
                ));
            }
            Ok(path::Added::Already) => {}
            Err(reason) => {
                surface.say(&shown!(
                    "   to do it yourself, put {} on your search path",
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

fn shell_entry(plan: &Plan, surface: &dyn Surface) -> Outcome {
    let Some(document) = read::<ShellDocument>(&surface.invoke(&Call::ShellStatus)) else {
        return unread(&Call::ShellStatus);
    };
    if entries_in_place(&document) {
        surface.say(&Shown::said("   the shell entry is already in place"));
        return Outcome::AlreadyDone;
    }
    let question = Shown::said("   Add the shell entry?");
    if !goes_ahead(Step::Shell, plan, surface, &question) {
        return Outcome::Declined;
    }
    act(surface, &Call::ShellInstall)
}

fn choose_start(host: &Host, plan: &Plan, surface: &dyn Surface) -> Outcome {
    // The command that shows the start finds this installation's environment, and makes it where
    // it is not there: it is not run before the person says yes, and where no identity is
    // recorded there is nothing chosen to read.
    let chosen = match &host.environment {
        Environment::Absent => None,
        Environment::Unreadable(reason) => {
            return Outcome::Pending(shown!(
                "could not tell whether a start is chosen ({}); nothing was changed. Run `{}` when you can",
                reason.clone(),
                Call::StartupStandalone.retry()
            ));
        }
        Environment::Recorded => {
            let Some(document) = read::<StartupDocument>(&surface.invoke(&Call::StartupShow))
            else {
                return unread(&Call::StartupShow);
            };
            // A document that the host cannot use chooses nothing, and says why: that is no
            // "nothing chosen".
            if !document.startup.usable() {
                return unread(&Call::StartupShow);
            }
            document.startup.controller
        }
    };
    match chosen.as_deref().and_then(ControllerStartup::from_wire) {
        Some(ControllerStartup::Standalone) => {
            surface.say(&Shown::said("   the host already starts as standalone"));
            return Outcome::AlreadyDone;
        }
        Some(ControllerStartup::Service) => {
            surface.say(&Shown::said(
                "   you already chose a service start; setup leaves it",
            ));
            return Outcome::AlreadyDone;
        }
        None => {}
    }
    let question = Shown::said("   Have `kr new` start the host's daemon itself?");
    if !goes_ahead(Step::Startup, plan, surface, &question) {
        return Outcome::Declined;
    }
    act(surface, &Call::StartupStandalone)
}

fn join_network(plan: &Plan, surface: &dyn Surface, record: &Record) -> Outcome {
    if record.holds(Step::Network) {
        surface.say(&Shown::said(
            "   an earlier setup already joined the network",
        ));
        return Outcome::AlreadyDone;
    }
    let question = Shown::said("   Join the network now?");
    if !goes_ahead(Step::Network, plan, surface, &question) {
        return Outcome::Declined;
    }
    if surface.act(&Call::NetworkJoin) {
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
    Unread,
}

fn connect_agents(host: &Host, plan: &Plan, surface: &dyn Surface) -> Outcome {
    let (mut found, mut connected, mut already, mut declined) = (0_u32, 0_u32, 0_u32, 0_u32);
    let mut failed = None;
    let mut unread_call = None;
    for agent in Agent::ALL {
        if host.on_path(agent.program()).is_none() {
            surface.say(&shown!(
                "   {}: `{}` is not on your search path",
                agent.label(),
                agent.program()
            ));
            continue;
        }
        found += 1;
        // The status command finds this installation's environment and makes it where it is not
        // there, so with no identity recorded the agent is not connected and nothing is run.
        let status = match &host.environment {
            Environment::Absent => Connected::No,
            Environment::Unreadable(_) => Connected::Unread,
            Environment::Recorded => {
                match read::<SkillDocument>(&surface.invoke(&Call::SkillStatus(agent))) {
                    // Connected means whole: installed, nothing drifted, every file intact. An
                    // agent that is not installed or has gaps is offered the install (again); only
                    // an answer that cannot be read, or lacks a needed field, is unread.
                    Some(document) if document.connected() => Connected::Yes,
                    Some(_) => Connected::No,
                    None => Connected::Unread,
                }
            }
        };
        match status {
            Connected::Yes => {
                surface.say(&shown!("   {}: already connected", agent.label()));
                already += 1;
                continue;
            }
            Connected::Unread => {
                surface.say(&shown!(
                    "   {}: could not read whether it is connected",
                    agent.label()
                ));
                unread_call.get_or_insert(Call::SkillStatus(agent));
                continue;
            }
            Connected::No => {}
        }
        let question = shown!("   Connect {} to KalaReach?", agent.label());
        if !goes_ahead(Step::Agents, plan, surface, &question) {
            declined += 1;
            continue;
        }
        match act(surface, &Call::SkillInstall(agent)) {
            Outcome::Failed(reason) => failed = Some(reason),
            _ => {
                surface.say(&shown!("   {}: connected", agent.label()));
                connected += 1;
            }
        }
    }
    if let Some(reason) = failed {
        Outcome::Failed(reason)
    } else if let Some(call) = unread_call {
        unread(&call)
    } else if connected > 0 {
        Outcome::Done
    } else if declined > 0 {
        Outcome::Declined
    } else if already > 0 {
        Outcome::AlreadyDone
    } else if found == 0 {
        Outcome::NotNeeded
    } else {
        Outcome::AlreadyDone
    }
}

/// Reads which terminal programs need the profile. The outcome comes back where there is nothing
/// to do or the status could not be read.
fn terminals_to_do(surface: &dyn Surface) -> Result<Vec<TerminalId>, Outcome> {
    let Some(document) = read::<ProfileDocument>(&surface.invoke(&Call::ProfileStatus)) else {
        return Err(unread(&Call::ProfileStatus));
    };
    let terminals = terminals_without_profile(document);
    if terminals.is_empty() {
        surface.say(&Shown::said(
            "   no supported terminal program needs the profile",
        ));
        return Err(Outcome::NotNeeded);
    }
    Ok(terminals)
}

fn add_profile(host: &Host, plan: &Plan, surface: &dyn Surface) -> Outcome {
    // The status command finds this installation's environment, and makes it where it is not
    // there: with no identity recorded it is not run before the person says yes.
    let terminals = match &host.environment {
        Environment::Unreadable(reason) => {
            return Outcome::Pending(shown!(
                "could not tell which terminal programs need the profile ({}); nothing was changed. Run `{}` when you can",
                reason.clone(),
                Call::ProfileStatus.retry()
            ));
        }
        Environment::Absent => {
            surface.say(&Shown::said(
                "   no host has started on this account yet, so setup has not looked at your terminal programs",
            ));
            let question = Shown::said(
                "   Make each new window or tab of your supported terminal programs a session of its own?",
            );
            if !goes_ahead(Step::Terminal, plan, surface, &question) {
                return Outcome::Declined;
            }
            match terminals_to_do(surface) {
                Ok(terminals) => terminals,
                Err(outcome) => return outcome,
            }
        }
        Environment::Recorded => {
            let terminals = match terminals_to_do(surface) {
                Ok(terminals) => terminals,
                Err(outcome) => return outcome,
            };
            let question = shown!(
                "   Make each new window or tab of {} terminal program(s) a session of its own?",
                terminals.len()
            );
            if !goes_ahead(Step::Terminal, plan, surface, &question) {
                return Outcome::Declined;
            }
            terminals
        }
    };
    for terminal in terminals {
        if let Outcome::Failed(reason) = act(surface, &Call::ProfileInstall(terminal)) {
            return Outcome::Failed(reason);
        }
    }
    Outcome::Done
}

/// The page that says how to get the phone app.
const PHONE_PAGE: &str = "https://reach.kala.to/tester";

fn pair(host: &Host, plan: &Plan, surface: &dyn Surface) -> Outcome {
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
    surface.say(&shown!(
        "   Install the KalaReach app on your phone: open {} on the phone.",
        PHONE_PAGE
    ));
    // Only an Enter starts the pairing: the end of the input, a read error and an interrupt do not.
    if !surface.pause(&Shown::said(
        "   Press Enter when the app is on your phone, and `kr pair` starts.",
    )) {
        return later();
    }
    // The one step that runs its command attached to the terminal: the person types the word and
    // the phone's value in the child, and setup reads only the code it exited with, from the one
    // place that names the codes (`CliError`).
    let code = surface.attach(&Call::Pair);
    let is = |known: u8| code == Some(i32::from(known));
    if code == Some(0) {
        Outcome::Done
    } else if is(CliError::PAIRING_CANCELLED) || is(CliError::PAIRING_NOT_RENEWED) {
        // Nothing was paired, by the person's own choice or because the invitation ended.
        later()
    } else if is(CliError::PAIRING_NOT_KNOWN) {
        Outcome::Failed(shown!(
            "`{}` could not tell whether your phone was paired, so it may be: run `kr pair status` \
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
    results.iter().any(|(step, outcome)| {
        *step == Step::Start && matches!(outcome, Outcome::Done | Outcome::DoneThen(_))
    })
}

/// What to say of a computer that is signed in and holds no right to the relay. The daemon asks for
/// that right only where the host's configuration names the account service as its relay, so what
/// the person does depends on what the configuration names. `after_this_sign_in` is whether the
/// read follows a sign-in that this run started.
fn without_the_relay_right(
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    after_this_sign_in: bool,
) -> Outcome {
    match relay_of(&surface.invoke(&Call::NetworkShow)) {
        // The host asked with the configuration as it stands, so the right is the service's to
        // give, and a restart would change nothing.
        Relay::Account if after_this_sign_in && started_here(results) => fewer_rights(),
        Relay::Account => no_relay_right(),
        Relay::Nothing => names_no_relay(),
        Relay::Another => {
            surface.say(&Shown::said(
                "   this computer is signed in, and this host's relay is another service, which \
                 does not need the account",
            ));
            Outcome::AlreadyDone
        }
        Relay::Unread => network_unread(),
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

/// Signs this computer in to a KalaReach account, so that the relay serves it. It starts a sign-in
/// only after a yes from a person who can answer, and never for a computer that is signed in. It
/// does not wait for the sign-in: it sets `sign_in_started` where it started one, and the read
/// after the last step says where the sign-in stands.
fn account(
    host: &Host,
    plan: &Plan,
    surface: &dyn Surface,
    results: &[(Step, Outcome)],
    sign_in_started: &mut bool,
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
        Standing::SignedIn => {
            surface.say(&Shown::said(
                "   this computer is signed in already; `kr account show` names the account",
            ));
            return Outcome::AlreadyDone;
        }
        Standing::NoRelayRight => return without_the_relay_right(surface, results, false),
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
        // A sign-in that waits or finishes is no account yet: the question is asked as before.
        Standing::SignedOut | Standing::Waiting | Standing::Finishing | Standing::Ended => {}
    }
    if host.in_session {
        surface.say(&Shown::said(
            "   setup runs inside a KalaReach session, and the sign-in needs a terminal outside every session",
        ));
        return later();
    }
    if plan.yes() {
        surface.say(&Shown::said(
            "   --yes and --json stop before the sign-in: it needs you at the keyboard",
        ));
        return later();
    }
    for line in [
        "   From another network the phone reaches this computer through the KalaReach relay.",
        "   The relay serves a computer that is signed in.",
        "   The sign-in opens a browser, or prints the address to open, and there you type an email address and the code that the mail brings.",
    ] {
        surface.say(&Shown::said(line));
    }
    // A Mac reached over a remote shell has a desktop, and the browser would open on its own
    // screen: the person's terminal is what counts.
    if !host.machine.desktop || host.machine.remote {
        surface.say(&shown!("   {}", no_display_sentence()));
    }
    let question = Shown::said("   Sign this computer in to a KalaReach account now?");
    if !goes_ahead(Step::Account, plan, surface, &question) {
        return Outcome::Declined;
    }
    surface.say(&Shown::said(if plan.skips(Step::Pair) {
        "   The sign-in finishes in the browser. Setup reads where it stands when this run ends."
    } else {
        "   The sign-in finishes in the browser. Come back to this terminal for your phone: setup \
         reads where the sign-in stands after the pairing."
    }));
    // The command asks the host's daemon, opens the browser detached, prints where to open the
    // page and ends. It reads nothing from the terminal, so it runs as any command that changes
    // something does: its input closed, its lines on the terminal, and the bound of a command. The
    // daemon holds the sign-in open, and setup waits for nothing: whether the command ended with
    // success or not, where the sign-in stands is read once after the pairing.
    *sign_in_started = true;
    if surface.act(&Call::AccountSignIn) {
        Outcome::Pending(Shown::said(
            "the sign-in was started and finishes in the browser",
        ))
    } else {
        Outcome::Pending(shown!(
            "`{}` did not finish; a sign-in may be open anyway",
            Call::AccountSignIn.retry()
        ))
    }
}

/// Reads where the sign-in stands, once, after the steps that follow the account step: the sign-in
/// finishes in the browser while they run, and nothing waits for it. What the read says is the
/// step's outcome, and its words say what the person does next. The read is behind the same guard
/// as the first one.
fn read_the_sign_in(host: &Host, surface: &dyn Surface, results: &[(Step, Outcome)]) -> Outcome {
    if no_identity(host, results) {
        return no_host_yet();
    }
    match standing(&surface.invoke(&Call::AccountShow)) {
        Standing::SignedIn => {
            surface.say(&Shown::said(
                "   signed in; `kr account show` names the account",
            ));
            Outcome::Done
        }
        Standing::NoRelayRight => without_the_relay_right(surface, results, true),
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
        ACCOUNT_ORIGIN, PathBuf, ProfileDocument, Ran, Relay, ShellDocument, SkillDocument,
        Standing, StartupDocument, entries_in_place, read, relay_of, standing,
        terminals_without_profile,
    };
    use crate::output::Document;
    use crate::shell::{EntryReport, ShellReport, document};
    use crate::{account, skill};

    /// What a status command wrote, as the reader gets it.
    fn said(document: &Document) -> Ran {
        Ran {
            ok: true,
            output: serde_json::to_vec(&document.json()).expect("a document"),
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

    /// The document of `kr host terminal-profile status --json`. The command's builder of one
    /// terminal's entry is private to its file, so the case writes the entry in the same form: the
    /// terminal's id, its name, whether it is installed and the state word of its profile.
    #[test]
    fn the_reader_takes_the_terminals_the_command_writes() {
        let entry = |installed: bool, profile: &'static str| {
            Document::new()
                .with("terminal", "terminal")
                .with("name", "Terminal")
                .with("installed", installed)
                .with("profile", profile)
        };
        // Only an installed terminal with no profile needs one.
        for (installed, profile, needs) in [
            (true, "none", true),
            (true, "matches", false),
            (true, "foreign", false),
            (false, "none", false),
        ] {
            let written = Document::new()
                .with("ok", true)
                .with("terminals", vec![entry(installed, profile)])
                .with("no_profile_to_add_to", Vec::<Document>::new());
            let read = read::<ProfileDocument>(&said(&written)).expect("a document");
            assert_eq!(
                terminals_without_profile(read).len(),
                usize::from(needs),
                "{installed} {profile}"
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
            };
            assert_eq!(relay_of(&ran), Relay::Unread, "{text}");
        }
    }
}
