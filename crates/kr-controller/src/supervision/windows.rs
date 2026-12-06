//! The Windows supervisor's scheduled task.
//!
//! On Windows a worker is created by a starter the Task Scheduler runs, never by the daemon, so it
//! is never in a job the daemon runs in, however those jobs are nested ([`kr_ipc::starter`]). This
//! module holds the task that starter belongs to: the one definition this build registers for an
//! environment, what a registered task is read back as, whether it is this environment's own and
//! whether it is still the one this build expects, and the calls that register, remove and run it.
//!
//! # The task
//!
//! One task per environment, `KalaReach-<prefix>` in the root folder, with no trigger: it runs only
//! when it is asked to. Its principal is the user's own account and its description carries the
//! environment's full identity, and the two together say whose task it is. It runs
//! `kr-controller --starter --runtime-dir <root> --state-dir <root>` in the environment's state
//! directory; at normal priority, because the Task Scheduler's default is below normal and every
//! process a starter creates would inherit it; with its instances in parallel, so two launches
//! handed over at once run two starters; and with no time limit. Nothing in it is secret, and
//! nothing in it belongs to one launch.
//!
//! The setup step always registers it to log on as the user in a session where the user is signed
//! in ([`LogonType::InteractiveToken`]): the starter, and everything it starts, then end with that
//! session's sign-out, and the user's own credential store is there. A machine nobody is signed in
//! to has no such session, and a test host registers [`LogonType::S4U`] through the same definition.
//!
//! The definition and the reading of a registered one are text, and are checked on every platform.
//! Registering, reading back from the Task Scheduler, removing and running need Windows.

use std::path::{Path, PathBuf};

use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::ids::EnvironmentId;

/// How the environment's task logs on to run its starter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogonType {
    /// As the user, in a session where the user is signed in: what the setup step registers.
    InteractiveToken,
    /// As the user with no session of its own, in session 0: for a host nobody is signed in to.
    S4U,
}

impl LogonType {
    /// The Task Scheduler's own name for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InteractiveToken => "InteractiveToken",
            Self::S4U => "S4U",
        }
    }

    /// Reads the Task Scheduler's name for a logon type this host registers.
    fn parse(text: &str) -> Option<Self> {
        match text {
            "InteractiveToken" => Some(Self::InteractiveToken),
            "S4U" => Some(Self::S4U),
            _ => None,
        }
    }
}

/// Returns the name of the task that starts things for `environment_id`.
#[must_use]
pub fn task_name(environment_id: EnvironmentId) -> String {
    format!("KalaReach-{}", kr_ipc::paths::short_prefix(environment_id))
}

/// What a task's description says before the environment's identity.
const DESCRIPTION_PREFIX: &str = "KalaReach environment ";

/// The file in an environment's state directory that the daemon a starter starts writes to: the
/// log every start of the daemon writes to.
pub const DAEMON_LOG: &str = "controller.log";

/// The task this build registers for one environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDefinition {
    /// The task's name.
    pub name: String,
    /// The account it runs as, as a security identifier's text.
    pub user: String,
    /// The environment it starts things for.
    pub environment_id: EnvironmentId,
    /// How it logs on.
    pub logon: LogonType,
    /// The starter it runs: this installation's `kr-controller`.
    pub starter: PathBuf,
    /// The command line it gives the starter, quoted as a Windows program reads it.
    pub arguments: String,
    /// The directory the starter runs in: the environment's state directory.
    pub working_directory: PathBuf,
}

impl TaskDefinition {
    /// The definition for `environment`, running `starter` as `user` and logging on as `logon`.
    ///
    /// The starter is told the two roots rather than the environment's own directories, as a
    /// worker is: it derives the environment from them, and applying the prefix twice would name a
    /// directory that does not exist.
    #[must_use]
    pub fn new(
        user: impl Into<String>,
        environment: &EnvironmentPaths,
        starter: &Path,
        logon: LogonType,
    ) -> Self {
        let arguments = kr_worker::pty::command_line(&[
            "--starter".into(),
            "--runtime-dir".into(),
            environment.runtime_root().as_os_str().to_owned(),
            "--state-dir".into(),
            environment.state_root().as_os_str().to_owned(),
        ]);
        Self {
            name: task_name(environment.environment_id()),
            user: user.into(),
            environment_id: environment.environment_id(),
            logon,
            starter: starter.to_path_buf(),
            arguments,
            working_directory: environment.state_dir().to_path_buf(),
        }
    }

    /// The definition the setup step registers, which always logs on as the user in a session
    /// where the user is signed in.
    #[must_use]
    pub fn for_setup(
        user: impl Into<String>,
        environment: &EnvironmentPaths,
        starter: &Path,
    ) -> Self {
        Self::new(user, environment, starter, LogonType::InteractiveToken)
    }

    /// The task's description, which carries the environment's full identity.
    #[must_use]
    pub fn description(&self) -> String {
        format!("{DESCRIPTION_PREFIX}{}", self.environment_id)
    }

    /// The definition in the Task Scheduler's XML.
    #[must_use]
    pub fn xml(&self) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
             <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
             <RegistrationInfo><Description>{description}</Description></RegistrationInfo>\r\n\
             <Triggers />\r\n\
             <Principals><Principal id=\"Author\"><UserId>{user}</UserId>\
             <LogonType>{logon}</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\r\n\
             <Settings><MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\
             <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
             <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
             <AllowHardTerminate>true</AllowHardTerminate><StartWhenAvailable>false</StartWhenAvailable>\
             <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\
             <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>\
             <AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><Hidden>false</Hidden>\
             <RunOnlyIfIdle>false</RunOnlyIfIdle><WakeToRun>false</WakeToRun>\
             <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>5</Priority></Settings>\r\n\
             <Actions Context=\"Author\"><Exec><Command>{command}</Command>\
             <Arguments>{arguments}</Arguments><WorkingDirectory>{directory}</WorkingDirectory></Exec></Actions>\r\n\
             </Task>\r\n",
            description = escape(&self.description()),
            user = escape(&self.user),
            logon = self.logon.as_str(),
            command = escape(&self.starter.display().to_string()),
            arguments = escape(&self.arguments),
            directory = escape(&self.working_directory.display().to_string()),
        )
    }
}

/// A task as the Task Scheduler exports it: the fields this host reads, as they were written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisteredTask {
    /// The principal's account, as an identifier or a name.
    pub user: String,
    /// How it logs on, when it is a way this host registers.
    pub logon: Option<LogonType>,
    /// Its description.
    pub description: String,
    /// The program its one action runs.
    pub command: String,
    /// What that action is given.
    pub arguments: String,
    /// The directory that action runs in.
    pub working_directory: String,
    /// What a second run does while one is running.
    pub multiple_instances: String,
    /// How long a run may last.
    pub execution_time_limit: String,
    /// The priority its process runs at.
    pub priority: String,
    /// Whether it is enabled; absent is the default, enabled.
    pub enabled: bool,
    /// The privileges it runs with, as written; absent is the default, `LeastPrivilege`.
    pub run_level: String,
    /// Whether a run may not start on batteries; absent is the default, true.
    pub disallow_start_on_batteries: bool,
    /// Whether a run stops when the machine goes on batteries; absent is the default, true.
    pub stop_going_on_batteries: bool,
    /// Whether a run waits for the machine to be idle; absent is the default, false.
    pub run_only_if_idle: bool,
    /// Whether a run stops when the machine stops being idle; absent is the default, true.
    pub stop_on_idle_end: bool,
    /// Whether a run waits for a network; absent is the default, false.
    pub run_only_if_network: bool,
    /// Whether it may be run when asked; absent is the default, true.
    pub start_on_demand: bool,
    /// How many actions it has.
    pub actions: usize,
    /// Whether it has a trigger, which would run it without its being asked.
    pub triggered: bool,
}

impl RegisteredTask {
    /// Reads a task's exported XML.
    ///
    /// Only the fields this host decides on are read, each within the part of the definition it
    /// belongs to, so a trigger's own `Enabled` is never read as the task's. A setting the export
    /// leaves out is read as the Task Scheduler's documented default for it.
    #[must_use]
    pub fn parse(xml: &str) -> Self {
        let principals = element(xml, "Principals").unwrap_or_default();
        let settings = element(xml, "Settings").unwrap_or_default();
        let idle = element(settings, "IdleSettings").unwrap_or_default();
        let actions = element(xml, "Actions").unwrap_or_default();
        Self {
            user: text(principals, "UserId"),
            logon: element(principals, "LogonType")
                .and_then(|value| LogonType::parse(value.trim())),
            description: text(
                element(xml, "RegistrationInfo").unwrap_or_default(),
                "Description",
            ),
            command: text(actions, "Command"),
            arguments: text(actions, "Arguments"),
            working_directory: text(actions, "WorkingDirectory"),
            multiple_instances: text(settings, "MultipleInstancesPolicy"),
            execution_time_limit: text(settings, "ExecutionTimeLimit"),
            priority: text(settings, "Priority"),
            enabled: flag(settings, "Enabled", true),
            run_level: text(principals, "RunLevel"),
            disallow_start_on_batteries: flag(settings, "DisallowStartIfOnBatteries", true),
            stop_going_on_batteries: flag(settings, "StopIfGoingOnBatteries", true),
            run_only_if_idle: flag(settings, "RunOnlyIfIdle", false),
            stop_on_idle_end: flag(idle, "StopOnIdleEnd", true),
            run_only_if_network: flag(settings, "RunOnlyIfNetworkAvailable", false),
            start_on_demand: flag(settings, "AllowStartOnDemand", true),
            actions: ["Exec", "ComHandler", "SendEmail", "ShowMessage"]
                .into_iter()
                .map(|action| count(actions, action))
                .sum(),
            triggered: element(xml, "Triggers").is_some_and(|triggers| triggers.contains('<')),
        }
    }

    /// Why this is not `expected`'s environment's task, or `None` when it is: another account's
    /// task, or this account's task for another environment.
    ///
    /// `sid_of` resolves an account's name to its identifier, for an export that names the
    /// account rather than giving its identifier.
    #[must_use]
    pub fn whose(
        &self,
        expected: &TaskDefinition,
        sid_of: impl Fn(&str) -> Option<String>,
    ) -> Option<ForeignReason> {
        let user = self.user.trim();
        let same_user = if user.starts_with("S-1-") {
            user.eq_ignore_ascii_case(&expected.user)
        } else {
            sid_of(user).is_some_and(|sid| sid.eq_ignore_ascii_case(&expected.user))
        };
        if !same_user {
            return Some(ForeignReason::Account {
                user: user.to_owned(),
                description: self.description.trim().to_owned(),
            });
        }
        (self.description.trim() != expected.description()).then(|| ForeignReason::Environment {
            description: self.description.trim().to_owned(),
        })
    }

    /// What makes this task something other than the one `expected` registers, if anything: its
    /// program, what it gives it, the directory, the settings a starter depends on, a trigger, or
    /// a logon this host does not register. Empty when it is the task this build expects.
    #[must_use]
    pub fn differences(&self, expected: &TaskDefinition) -> Vec<Difference> {
        let mut differences = Vec::new();
        if !same_path(&self.command, &expected.starter) {
            differences.push(Difference::Program {
                found: self.command.clone(),
                expected: expected.starter.clone(),
            });
        }
        if self.arguments.trim() != expected.arguments {
            differences.push(Difference::Arguments {
                found: self.arguments.clone(),
                expected: expected.arguments.clone(),
            });
        }
        if !same_path(&self.working_directory, &expected.working_directory) {
            differences.push(Difference::WorkingDirectory {
                found: self.working_directory.clone(),
                expected: expected.working_directory.clone(),
            });
        }
        if self.actions != 1 {
            differences.push(Difference::Actions(self.actions));
        }
        if self.triggered {
            differences.push(Difference::Triggered);
        }
        if self.logon != Some(expected.logon) {
            differences.push(Difference::Logon {
                found: self.logon,
                expected: expected.logon,
            });
        }
        let run_level = self.run_level.trim();
        if !run_level.is_empty() && run_level != "LeastPrivilege" {
            differences.push(Difference::RunLevel(run_level.to_owned()));
        }
        for (differs, difference) in [
            (self.disallow_start_on_batteries, Difference::NotOnBatteries),
            (self.stop_going_on_batteries, Difference::StopsOnBatteries),
            (self.run_only_if_idle, Difference::WaitsForIdle),
            (self.stop_on_idle_end, Difference::StopsWhenBusy),
            (self.run_only_if_network, Difference::WaitsForNetwork),
            (!self.start_on_demand, Difference::NotOnDemand),
        ] {
            if differs {
                differences.push(difference);
            }
        }
        if self.multiple_instances.trim() != "Parallel" {
            differences.push(Difference::NotParallel(self.multiple_instances.clone()));
        }
        if self.execution_time_limit.trim() != "PT0S" {
            differences.push(Difference::TimeLimited(self.execution_time_limit.clone()));
        }
        if self.priority.trim() != "5" {
            differences.push(Difference::Priority(self.priority.clone()));
        }
        if !self.enabled {
            differences.push(Difference::Disabled);
        }
        differences
    }
}

/// One way a registered task differs from the one this build registers.
///
/// What was read from the task is kept for the daemon's own record of a refused launch, which
/// says it. A command that tells a person about it says only which of these it is, in its own
/// words, and never what the task holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Difference {
    /// It runs another program than this installation's starter.
    Program {
        /// The program it runs, as it was read.
        found: String,
        /// This installation's starter.
        expected: PathBuf,
    },
    /// It gives the starter other arguments.
    Arguments {
        /// What it gives, as it was read.
        found: String,
        /// What this build gives.
        expected: String,
    },
    /// It runs in another directory than the environment's state directory.
    WorkingDirectory {
        /// Its directory, as it was read.
        found: String,
        /// The environment's state directory.
        expected: PathBuf,
    },
    /// It has other than one action.
    Actions(usize),
    /// It has a trigger, so it runs without being asked.
    Triggered,
    /// It logs on another way than the one expected.
    Logon {
        /// How it logs on, when it is a way this host registers.
        found: Option<LogonType>,
        /// How the expected task logs on.
        expected: LogonType,
    },
    /// It runs with more than the least privilege; the level, as it was read.
    RunLevel(String),
    /// It does not start on batteries.
    NotOnBatteries,
    /// It stops when the machine goes on batteries.
    StopsOnBatteries,
    /// It waits for the machine to be idle.
    WaitsForIdle,
    /// It stops when the machine stops being idle.
    StopsWhenBusy,
    /// It waits for a network.
    WaitsForNetwork,
    /// It may not be run when asked.
    NotOnDemand,
    /// A second run while one is running is not in parallel; the policy, as it was read.
    NotParallel(String),
    /// Its runs are limited in time; the limit, as it was read.
    TimeLimited(String),
    /// It runs at another priority than the normal 5; the priority, as it was read.
    Priority(String),
    /// It is disabled.
    Disabled,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Program { found, expected } => {
                write!(formatter, "it runs {found}, not {}", expected.display())
            }
            Self::Arguments { found, expected } => {
                write!(
                    formatter,
                    "it gives the starter {found:?}, not {expected:?}"
                )
            }
            Self::WorkingDirectory { found, expected } => {
                write!(formatter, "it runs in {found}, not {}", expected.display())
            }
            Self::Actions(count) => write!(formatter, "it has {count} actions, not one"),
            Self::Triggered => {
                formatter.write_str("it has a trigger, so it runs without being asked")
            }
            Self::Logon { found, expected } => write!(
                formatter,
                "it logs on as {}, not {}",
                found.map_or("something this host does not register", LogonType::as_str),
                expected.as_str()
            ),
            Self::RunLevel(level) => {
                write!(
                    formatter,
                    "it runs at {level}, not with the least privilege"
                )
            }
            Self::NotOnBatteries => formatter.write_str("it does not start on batteries"),
            Self::StopsOnBatteries => {
                formatter.write_str("it stops when the machine goes on batteries")
            }
            Self::WaitsForIdle => formatter.write_str("it waits for the machine to be idle"),
            Self::StopsWhenBusy => {
                formatter.write_str("it stops when the machine stops being idle")
            }
            Self::WaitsForNetwork => formatter.write_str("it waits for a network"),
            Self::NotOnDemand => formatter.write_str("it may not be run when asked"),
            Self::NotParallel(policy) => write!(
                formatter,
                "a second run while one is running is {policy:?}, not in parallel"
            ),
            Self::TimeLimited(limit) => write!(formatter, "its runs are limited to {limit:?}"),
            Self::Priority(priority) => {
                write!(
                    formatter,
                    "it runs at priority {priority:?}, not the normal 5"
                )
            }
            Self::Disabled => formatter.write_str("it is disabled"),
        }
    }
}

/// Why a task under an environment's name is not that environment's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForeignReason {
    /// This user cannot read it, so whose it is cannot be established; what the Task Scheduler
    /// said.
    Unreadable {
        /// The Task Scheduler's own words.
        said: String,
    },
    /// It runs as another account.
    Account {
        /// The account, as the export names it.
        user: String,
        /// Its description, as it was read.
        description: String,
    },
    /// It runs as this user and belongs to another environment.
    Environment {
        /// Its description, as it was read.
        description: String,
    },
}

/// What the failure to register the environment's task begins with, before the task's name.
pub(crate) const DID_NOT_REGISTER: &str = "the Task Scheduler did not register ";

/// What the failure to remove the environment's task begins with, before the task's name.
pub(crate) const DID_NOT_REMOVE: &str = "the Task Scheduler did not remove ";

/// What the failure to list the environment's task begins with, before the task's name.
pub(crate) const COULD_NOT_LIST: &str = "the Task Scheduler could not list ";

/// What the failure to run the environment's task begins with, before the task's name.
pub(crate) const DID_NOT_RUN: &str = "the Task Scheduler did not run ";

/// What the refusal to use a task under the environment's name that is not its own begins with,
/// before the task's name.
pub(crate) const A_TASK_NAMED: &str = "a task named ";

/// What follows the name of that task, before whose it is.
pub(crate) const IS_REGISTERED: &str = " is registered ";

/// What a task that is the environment's own says of how it differs from the one this
/// installation registers, before the differences.
pub(crate) const NOT_THE_ONE_REGISTERED: &str = " is not the one this installation registers (";

/// What a change to the task says when it read back differently, before the differences.
pub(crate) const READS_BACK_DIFFERENTLY: &str = " was changed and reads back differently (";

/// What a person does about a task that is missing, foreign or not this installation's.
#[cfg(any(windows, test))]
pub(crate) const SETUP_ACTION: &str = "run kr host startup --set standalone";

/// The failure to register the environment's task `name`, which the Task Scheduler's own words
/// follow.
#[cfg(any(windows, test))]
pub(crate) fn did_not_register(name: &str) -> String {
    format!("{DID_NOT_REGISTER}{name}")
}

/// The failure to remove the environment's task `name`, which the Task Scheduler's own words
/// follow.
#[cfg(any(windows, test))]
pub(crate) fn did_not_remove(name: &str) -> String {
    format!("{DID_NOT_REMOVE}{name}")
}

/// The failure to list the environment's task `name`, which the Task Scheduler's own words follow.
#[cfg(any(windows, test))]
pub(crate) fn could_not_list(name: &str) -> String {
    format!("{COULD_NOT_LIST}{name}")
}

/// The failure to list the tasks, which the Task Scheduler's own words follow.
#[cfg(any(windows, test))]
pub(crate) fn could_not_list_tasks() -> String {
    format!("{COULD_NOT_LIST}its tasks")
}

/// The failure to run the environment's task `name`, which the Task Scheduler's own words follow.
#[cfg(any(windows, test))]
pub(crate) fn did_not_run(name: &str) -> String {
    format!("{DID_NOT_RUN}{name}")
}

/// What a launch says of the environment's task `name` when it differs from the one this
/// installation registers in `differences`, and what a person does about it.
#[cfg(any(windows, test))]
pub(crate) fn task_differs(name: &str, differences: &[Difference]) -> String {
    format!(
        "the environment's task {name}{NOT_THE_ONE_REGISTERED}{}): {SETUP_ACTION} to repair it",
        differences
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    )
}

/// A task under an environment's name that is not that environment's own. It is never replaced
/// or removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Foreign {
    /// The task's name.
    pub name: String,
    /// The environment the name was looked at for.
    pub environment_id: EnvironmentId,
    /// Why it is not that environment's.
    pub reason: ForeignReason,
}

impl std::fmt::Display for Foreign {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reason {
            ForeignReason::Unreadable { said } => write!(
                formatter,
                "{A_TASK_NAMED}{}{IS_REGISTERED}and this user cannot read it ({said})",
                self.name
            ),
            ForeignReason::Account { user, description } => write!(
                formatter,
                "{A_TASK_NAMED}{}{IS_REGISTERED}for {user} with the description {description:?}, \
                 which is not this user's task for environment {}",
                self.name, self.environment_id
            ),
            ForeignReason::Environment { description } => write!(
                formatter,
                "{A_TASK_NAMED}{}{IS_REGISTERED}for this user with the description \
                 {description:?}, which is not the task of environment {}",
                self.name, self.environment_id
            ),
        }
    }
}

/// Whether two Windows paths name the same place.
///
/// Case and the separator do not matter there, and neither does the verbatim prefix a resolved
/// path carries. Where both are absolute and name something that is there, they are also compared
/// as the file system resolves them, so a short name and its long form are the same place.
fn same_path(written: &str, expected: &Path) -> bool {
    let normal = |path: &Path| {
        without_verbatim_prefix(path.to_path_buf())
            .display()
            .to_string()
            .trim()
            .replace('/', "\\")
            .to_lowercase()
    };
    let written = Path::new(written.trim());
    if normal(written) == normal(expected) {
        return true;
    }
    // A relative path would be resolved against this process's own directory, which is not where
    // the Task Scheduler runs anything, so only a path that names its place in full is resolved.
    if !written.is_absolute() || !expected.is_absolute() {
        return false;
    }
    match (
        std::fs::canonicalize(written),
        std::fs::canonicalize(expected),
    ) {
        (Ok(one), Ok(other)) => normal(&one) == normal(&other),
        _ => false,
    }
}

/// A path without the verbatim prefix, `\\?\`, a path resolved on Windows carries: the same place,
/// named as a person and the Task Scheduler name it. Any other path is returned as it is.
#[must_use]
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let named = {
        let text = path.as_os_str().to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            Some(PathBuf::from(format!(r"\\{rest}")))
        } else {
            text.strip_prefix(r"\\?\")
                .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
                .map(PathBuf::from)
        }
    };
    named.unwrap_or(path)
}

/// Escapes text for an XML element.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Reads a boolean element, or `default` when it is absent or not a boolean.
fn flag(xml: &str, name: &str, default: bool) -> bool {
    match element(xml, name).map(str::trim) {
        Some("true") => true,
        Some("false") => false,
        _ => default,
    }
}

/// Reads the text of the first element named `name`, with its entities resolved, or empty.
fn text(xml: &str, name: &str) -> String {
    element(xml, name).map(unescape).unwrap_or_default()
}

/// Returns what the first element named `name` holds, as written, or `None` when there is none.
///
/// An element written empty, `<Name />`, holds nothing. A name is matched whole: `<Exec>` is not
/// found inside `<ExecutionTimeLimit>`.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = xml[from..].find(&format!("<{name}")) {
        let start = from + at + 1 + name.len();
        let rest = &xml[start..];
        match rest.chars().next() {
            Some('>') => {
                let body = &rest[1..];
                let end = body.find(&format!("</{name}>"))?;
                return Some(&body[..end]);
            }
            Some(' ' | '\t' | '\r' | '\n' | '/') => {
                let close = rest.find('>')?;
                if rest[..close].ends_with('/') {
                    return Some("");
                }
                let body = &rest[close + 1..];
                let end = body.find(&format!("</{name}>"))?;
                return Some(&body[..end]);
            }
            _ => from = start,
        }
    }
    None
}

/// Counts the elements named `name` in `xml`, matched whole.
fn count(xml: &str, name: &str) -> usize {
    xml.match_indices(&format!("<{name}"))
        .filter(|(at, _)| {
            xml[at + 1 + name.len()..]
                .chars()
                .next()
                .is_some_and(|next| matches!(next, '>' | ' ' | '/' | '\t' | '\r' | '\n'))
        })
        .count()
}

/// Resolves the five entities XML predefines and numeric character references.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..end];
        let resolved = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse().ok())
                })
                .and_then(char::from_u32),
        };
        match resolved {
            Some(character) => out.push(character),
            None => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Reads what a Task Scheduler command printed, in whichever encoding it used.
///
/// An export is UTF-16 when it is written as the file it describes and may be the console's code
/// page when it is printed, so both are read: UTF-16 by its byte-order mark or by the zero byte
/// every character of an XML declaration has in its second half, anything else as UTF-8.
#[must_use]
pub fn decode_output(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xff, 0xfe]) || (bytes.len() >= 2 && bytes[1] == 0);
    if utf16 {
        let body = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8_lossy(body).into_owned()
}

/// The process that reached a launch, as the daemon reads it from the launch pipe.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug)]
struct Reaching<'a> {
    /// Its identifier.
    pid: u32,
    /// The executable it runs.
    image: &'a Path,
    /// Whether it runs as this daemon's account.
    same_user: bool,
    /// The login session it runs in.
    session: u32,
}

/// Why the process that reached a launch is not handed it, if it is not: it must run this
/// installation's `starter`, as this daemon's account, in this daemon's login `session`. A starter
/// the Task Scheduler ran in another session of the user is refused, and nothing is created, so
/// no worker lands in a session whose sign-out would not be the daemon's.
#[cfg(any(windows, test))]
fn starter_refusal(reaching: &Reaching<'_>, starter: &Path, session: u32) -> Option<String> {
    if !same_path(&reaching.image.display().to_string(), starter) {
        return Some(format!(
            "process {} reached the launch running {}, not this installation's starter {}",
            reaching.pid,
            reaching.image.display(),
            starter.display()
        ));
    }
    if !reaching.same_user {
        return Some(format!(
            "process {} reached the launch as another account",
            reaching.pid
        ));
    }
    if reaching.session != session {
        return Some(format!(
            "the starter runs in login session {}, not this daemon's {session}: the Task \
             Scheduler ran it where another session of this user is signed in",
            reaching.session
        ));
    }
    None
}

/// Where an environment's task stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// No task has the environment's name.
    Absent,
    /// A task has the name and is not this environment's: another account's, or another
    /// environment's whose identity shares the prefix. It is never replaced or removed.
    Foreign(Foreign),
    /// The environment's own task, with what makes it other than the one this build registers:
    /// empty when it is exactly that one.
    Owned(Vec<Difference>),
}

/// What a change to an environment's task did, so the change can be undone.
///
/// The prior task is kept as the Task Scheduler exported it, which it takes back exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskChange {
    /// Nothing: the task was already the one asked for, or there was none to remove.
    Unchanged,
    /// No task had the name, and the one asked for was registered.
    Registered,
    /// The environment's own task, which differed, was registered again as asked.
    Repaired {
        /// The task as it was, exported.
        prior: String,
    },
    /// The environment's own task was removed.
    Removed {
        /// The task as it was, exported.
        prior: String,
    },
}

/// What the Task Scheduler was asked when it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// To export one task.
    Query,
    /// To list every task this user can see.
    List,
    /// To register a task.
    Register,
    /// To remove a task.
    Remove,
}

impl Asked {
    /// What was asked, as a verb.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Query => "read",
            Self::List => "list",
            Self::Register => "register",
            Self::Remove => "remove",
        }
    }
}

/// How far a Task Scheduler command that failed got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It could not be started, so it did nothing.
    NotStarted,
    /// It was started and its end was not seen: it did not finish within its bound, or it could
    /// not be waited for. What it did is not known.
    Unseen,
    /// It ended, with the exit code it gave where it gave one.
    Ended(Option<i32>),
}

/// Why a look at, or a change to, an environment's task did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskError {
    /// The task under the name is not this environment's own, and it is left as it is.
    Foreign(Foreign),
    /// The Task Scheduler could not be asked, or did not do what it was asked.
    Scheduler {
        /// What it was asked.
        asked: Asked,
        /// How far the command got.
        outcome: Outcome,
        /// What went wrong, in the Task Scheduler's own words where it gave any.
        detail: String,
    },
    /// The task was changed and did not read back as the one asked for, so the change was undone
    /// as far as it could be; `undone` says whether it was.
    ReadBack {
        /// The task's name.
        name: String,
        /// What the task read back as.
        found: ReadBack,
        /// Whether the change was undone.
        undone: bool,
    },
    /// The lock every change to the task takes could not be taken.
    Locked(String),
    /// The definition could not be written where the Task Scheduler reads it.
    Unwritten(String),
}

impl TaskError {
    /// Whether the task is as it was before the call that failed: a refusal before any change,
    /// or a change that was undone. A change the Task Scheduler was asked for and whose end was
    /// not seen may have been made.
    #[must_use]
    pub const fn changed_nothing(&self) -> bool {
        match self {
            Self::ReadBack { undone, .. } => *undone,
            Self::Scheduler {
                asked: Asked::Register | Asked::Remove,
                outcome: Outcome::Unseen,
                ..
            } => false,
            Self::Foreign(_) | Self::Scheduler { .. } | Self::Locked(_) | Self::Unwritten(_) => {
                true
            }
        }
    }
}

/// What a task read back as after a change, when it was not the task the change asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadBack {
    /// The environment's own task, differing as listed.
    Differs(Vec<Difference>),
    /// No task under the name.
    Gone,
    /// A task under the name that is not the environment's own.
    Foreign(Foreign),
    /// The task could not be read back at all, and why.
    Unread(String),
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Foreign(foreign) => write!(formatter, "{foreign}, so it is left as it is"),
            Self::Scheduler { detail, .. } | Self::Locked(detail) | Self::Unwritten(detail) => {
                formatter.write_str(detail)
            }
            Self::ReadBack {
                name,
                found,
                undone,
            } => {
                match found {
                    ReadBack::Differs(differences) => write!(
                        formatter,
                        "{name}{READS_BACK_DIFFERENTLY}{})",
                        differences
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )?,
                    ReadBack::Gone => write!(formatter, "{name} was changed and cannot be found")?,
                    ReadBack::Foreign(foreign) => {
                        write!(
                            formatter,
                            "{name} was changed and now reads back as {foreign}"
                        )?;
                    }
                    ReadBack::Unread(detail) => {
                        write!(
                            formatter,
                            "{name} was changed and could not be read back: {detail}"
                        )?;
                    }
                }
                write!(
                    formatter,
                    "; the change was {}",
                    if *undone { "undone" } else { "not undone" }
                )
            }
        }
    }
}

/// What a change to a task comes to once the task has been read back: the change, when the task
/// is the one asked for; otherwise the change undone by `revert` as far as it can be, and a refusal
/// that says what was found and whether it was undone. A read-back that fails is a task not known
/// to be the one asked for, so it is undone too.
#[cfg(any(windows, test))]
fn settle(
    name: &str,
    change: TaskChange,
    read_back: Result<Standing, TaskError>,
    revert: impl FnOnce(&TaskChange) -> Result<(), TaskError>,
) -> Result<TaskChange, TaskError> {
    let found = match read_back {
        Ok(Standing::Owned(differences)) if differences.is_empty() => return Ok(change),
        Ok(Standing::Owned(differences)) => ReadBack::Differs(differences),
        Ok(Standing::Absent) => ReadBack::Gone,
        Ok(Standing::Foreign(foreign)) => ReadBack::Foreign(foreign),
        Err(error) => ReadBack::Unread(error.to_string()),
    };
    let undone = revert(&change).is_ok();
    Err(TaskError::ReadBack {
        name: name.to_owned(),
        found,
        undone,
    })
}

/// How the task's last run ended, for all of its runs together: the Task Scheduler keeps one
/// result for a task whose runs are in parallel, so it says nothing about any one launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastResult {
    /// It has not run since it was registered.
    NotRun,
    /// A run is under way.
    Running,
    /// The last run ended with this code: zero when it succeeded.
    Ended(u32),
}

impl LastResult {
    /// The result the Task Scheduler reports as a number.
    #[must_use]
    pub const fn from_code(code: u32) -> Self {
        // `SCHED_S_TASK_HAS_NOT_RUN` and `SCHED_S_TASK_RUNNING`.
        match code {
            0x0004_1303 => Self::NotRun,
            0x0004_1301 => Self::Running,
            code => Self::Ended(code),
        }
    }
}

/// Reads the last result from one line of the Task Scheduler's verbose list in its comma-separated
/// form, whose seventh field it is.
///
/// Every field is quoted and a quote inside one is doubled. The list's words are in the machine's
/// own language, and this field is a number in every language.
#[must_use]
pub fn last_result_in(line: &str) -> Option<LastResult> {
    let field = csv_fields(line).into_iter().nth(6)?;
    let field = field.trim();
    let code = field
        .parse::<i64>()
        .ok()
        .and_then(|code| {
            u32::try_from(code)
                .ok()
                .or_else(|| i32::try_from(code).ok().map(i32::cast_unsigned))
        })
        .or_else(|| {
            field
                .strip_prefix("0x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        })?;
    Some(LastResult::from_code(code))
}

/// Splits one line of comma-separated fields, each quoted, a doubled quote standing for one.
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut characters = line.trim_end_matches(['\r', '\n']).chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted && characters.peek() == Some(&'"') => {
                field.push('"');
                characters.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            other => field.push(other),
        }
    }
    fields.push(field);
    fields
}

#[cfg(windows)]
pub use self::platform::{
    Registration, clear, last_result, register, registration, remove, run, set_up, standing, undo,
};

/// The calls to the Task Scheduler, through `schtasks.exe` from the system directory.
#[cfg(windows)]
mod platform {
    use super::{
        Asked, Foreign, ForeignReason, LastResult, Outcome, RegisteredTask, Standing, TaskChange,
        TaskDefinition, TaskError, could_not_list, could_not_list_tasks, decode_output,
        did_not_register, did_not_remove, did_not_run, last_result_in,
    };
    use crate::supervision::{RunFailure, TASK_SCHEDULER_BOUND, command_within};

    /// The Task Scheduler's command, from the system directory and never from the search path.
    fn schtasks() -> std::path::PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::path::Path::new(&root)
            .join("System32")
            .join("schtasks.exe")
    }

    /// Runs one command of the Task Scheduler's, `program` being the Task Scheduler's own, and
    /// waits for its answer until [`TASK_SCHEDULER_BOUND`] takes it for hung.
    ///
    /// Every call this host puts to the Task Scheduler runs through here.
    pub(super) fn scheduler_within(
        program: &std::path::Path,
        arguments: &[&str],
    ) -> Result<std::process::Output, RunFailure> {
        command_within(
            &program.display().to_string(),
            arguments,
            TASK_SCHEDULER_BOUND,
        )
    }

    /// Runs one Task Scheduler command within its bound.
    fn schtasks_within(
        asked: Asked,
        arguments: &[&str],
    ) -> Result<std::process::Output, TaskError> {
        scheduler_within(&schtasks(), arguments).map_err(|failure| TaskError::Scheduler {
            asked,
            outcome: match failure {
                RunFailure::NotRun(_) => Outcome::NotStarted,
                RunFailure::Failed(_) => Outcome::Unseen,
            },
            detail: failure.detail(),
        })
    }

    /// What a Task Scheduler command that ran and failed said.
    fn refused(asked: Asked, what: &str, output: &std::process::Output) -> TaskError {
        TaskError::Scheduler {
            asked,
            outcome: Outcome::Ended(output.status.code()),
            detail: format!("{what}: {}", decode_output(&output.stderr).trim()),
        }
    }

    /// Reads where `definition`'s task stands: absent, another's, or this environment's own and how
    /// it differs from `definition`.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the Task Scheduler could not be asked, or answered with
    /// something other than a task or its absence.
    pub fn standing(definition: &TaskDefinition) -> Result<Standing, TaskError> {
        read(definition).map(|(standing, _)| standing)
    }

    /// Reads where `definition`'s task stands, with the task as the Task Scheduler exports it when
    /// this user can read it, and nothing otherwise.
    pub(super) fn read(definition: &TaskDefinition) -> Result<(Standing, String), TaskError> {
        let output = schtasks_within(Asked::Query, &["/Query", "/TN", &definition.name, "/XML"])?;
        let foreign = |reason| Foreign {
            name: definition.name.clone(),
            environment_id: definition.environment_id,
            reason,
        };
        if !output.status.success() {
            // Why it could not be read is said in the machine's own language, so it is not read.
            // The list of every task this user can see says whether the name is held at all.
            let said = decode_output(&output.stderr).trim().to_owned();
            if !is_listed(&definition.name)? {
                return Ok((Standing::Absent, String::new()));
            }
            return Ok((
                Standing::Foreign(foreign(ForeignReason::Unreadable { said })),
                String::new(),
            ));
        }
        let exported = decode_output(&output.stdout);
        let registered = RegisteredTask::parse(&exported);
        let sid_of = |name: &str| kr_ipc::starter::account_sid(name).ok();
        let standing = match registered.whose(definition, sid_of) {
            Some(reason) => Standing::Foreign(foreign(reason)),
            None => Standing::Owned(registered.differences(definition)),
        };
        Ok((standing, exported))
    }

    /// Whether a task named `name` is in the Task Scheduler's root folder, as this user sees it.
    fn is_listed(name: &str) -> Result<bool, TaskError> {
        let output = schtasks_within(Asked::List, &["/Query", "/FO", "CSV", "/NH"])?;
        if !output.status.success() {
            return Err(refused(Asked::List, &could_not_list_tasks(), &output));
        }
        let wanted = format!("\\{name}");
        Ok(decode_output(&output.stdout).lines().any(|line| {
            line.trim_start()
                .strip_prefix('"')
                .and_then(|rest| rest.split('"').next())
                .is_some_and(|listed| listed.eq_ignore_ascii_case(&wanted))
        }))
    }

    /// How long a registration waits for another one of the same task to finish.
    const REGISTRATION_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

    /// Holds the one lock every process of this user takes before it changes the task named
    /// `name`, whichever environment it serves: two environments whose identities share a prefix
    /// share the name, and a check of the task followed by a change to it holds only while no other
    /// change of this host's comes between them.
    fn registration_lock(name: &str) -> Result<kr_ipc::starter::NamedLock, TaskError> {
        kr_ipc::starter::NamedLock::acquire(
            &format!("Global\\{name}-registration"),
            REGISTRATION_BOUND,
        )
        .map_err(|error| {
            TaskError::Locked(format!(
                "the registration of {name} could not be locked: {error}"
            ))
        })
    }

    /// The lock every change to one task name takes, held with the environment's definition for
    /// as long as a change and the undoing of it last.
    ///
    /// Two environments whose identities share a prefix share the name. A command that may have to
    /// undo a change, because what it does next can fail, holds this until it knows it will not
    /// have to, so no other change under the name comes between the change and its undoing.
    #[derive(Debug)]
    pub struct Registration<'a> {
        definition: &'a TaskDefinition,
        _lock: kr_ipc::starter::NamedLock,
    }

    /// Takes the lock every change to `definition`'s task name takes.
    ///
    /// # Errors
    ///
    /// Returns [`TaskError::Locked`] when another change keeps it past the bound, or it cannot be
    /// taken.
    pub fn registration(definition: &TaskDefinition) -> Result<Registration<'_>, TaskError> {
        Ok(Registration {
            definition,
            _lock: registration_lock(&definition.name)?,
        })
    }

    impl Registration<'_> {
        /// Registers the definition for its environment and says what that changed, so the
        /// change can be undone.
        ///
        /// A task of the same name that is not this environment's is refused and left as it is.
        /// This environment's own task is left as it is when it is already the definition, and
        /// registered again when it differs, its prior form kept as the Task Scheduler exported
        /// it. A name no task holds is taken only while it is still free. The definition is
        /// written to a UTF-16 file in the environment's owner-only state directory for the Task
        /// Scheduler to read, and removed again. The task is read back afterwards and must be
        /// exactly the definition; one that is not, or that cannot be read back, has its change
        /// undone, and the refusal says whether it was.
        ///
        /// The Task Scheduler changes a task by its name alone, and offers no change that holds
        /// only while the task is what was looked at, so an edit something other than this host
        /// makes between the look and the change is not refused. The definition is written before
        /// the look, so what comes between the two is the Task Scheduler's command starting.
        ///
        /// # Errors
        ///
        /// Returns what went wrong: a foreign task, a registration the Task Scheduler refused, or
        /// a task that did not read back as the one registered.
        pub fn set_up(&self) -> Result<TaskChange, TaskError> {
            let definition = self.definition;
            let written = Written::definition(definition, &definition.xml())?;
            let (found, exported) = read(definition)?;
            let change = match found {
                Standing::Foreign(foreign) => return Err(TaskError::Foreign(foreign)),
                Standing::Owned(differences) if differences.is_empty() => {
                    return Ok(TaskChange::Unchanged);
                }
                Standing::Owned(_) => {
                    written.register(definition, true)?;
                    TaskChange::Repaired { prior: exported }
                }
                Standing::Absent => {
                    if let Err(error) = written.register(definition, false) {
                        // A creation refused because the name was taken meanwhile, by something
                        // that does not take this lock, leaves that task as it is and says whose
                        // it is. Otherwise the creation's own failure stands, a look that fails
                        // included: it is what says whether anything may have changed.
                        return match standing(definition) {
                            Ok(Standing::Foreign(foreign)) => Err(TaskError::Foreign(foreign)),
                            _ => Err(error),
                        };
                    }
                    TaskChange::Registered
                }
            };
            drop(written);
            super::settle(&definition.name, change, standing(definition), |change| {
                self.undo(change)
            })
        }

        /// Removes this environment's own task and says what that changed, its prior form kept
        /// as the Task Scheduler exported it so the removal can be undone.
        ///
        /// A task of the same name that is not this environment's is refused and left as it is.
        /// Removing a task leaves every process it started running: only ending a run would end
        /// them, and this host never ends one. The Task Scheduler removes a task by its name alone,
        /// so an edit something other than this host makes between the look and the removal is
        /// not refused; nothing is done between the two but starting the Task Scheduler's command.
        ///
        /// # Errors
        ///
        /// Returns what went wrong: a foreign task, or a removal the Task Scheduler refused.
        pub fn clear(&self) -> Result<TaskChange, TaskError> {
            let definition = self.definition;
            let (found, exported) = read(definition)?;
            match found {
                Standing::Absent => return Ok(TaskChange::Unchanged),
                Standing::Foreign(foreign) => return Err(TaskError::Foreign(foreign)),
                Standing::Owned(_) => {}
            }
            delete(definition)?;
            Ok(TaskChange::Removed { prior: exported })
        }

        /// Undoes `change`, which [`Self::set_up`] or [`Self::clear`] made: a task registered
        /// where there was none is removed, and a task repaired or removed is put back as it was
        /// exported.
        ///
        /// Whatever is under the name now is checked first: a task that is not this environment's
        /// own is never replaced or removed, and one that is gone is put back only while the name
        /// is free.
        ///
        /// # Errors
        ///
        /// Returns what went wrong: a foreign task under the name, or a change the Task Scheduler
        /// refused.
        pub fn undo(&self, change: &TaskChange) -> Result<(), TaskError> {
            let definition = self.definition;
            // A task to put back has its definition written before the look, as a setup does.
            let written = match change {
                TaskChange::Repaired { prior } | TaskChange::Removed { prior } => {
                    Some(Written::definition(definition, prior)?)
                }
                TaskChange::Unchanged | TaskChange::Registered => None,
            };
            let found = standing(definition)?;
            if let Standing::Foreign(foreign) = found {
                return Err(TaskError::Foreign(foreign));
            }
            let Some(written) = written else {
                // Nothing to put back: an unchanged task stays, and a registered one goes.
                return match (change, found) {
                    (TaskChange::Registered, Standing::Owned(_)) => delete(definition),
                    _ => Ok(()),
                };
            };
            written.register(definition, matches!(found, Standing::Owned(_)))?;
            drop(written);
            match standing(definition)? {
                Standing::Owned(_) => Ok(()),
                Standing::Foreign(foreign) => Err(TaskError::Foreign(foreign)),
                Standing::Absent => Err(TaskError::ReadBack {
                    name: definition.name.clone(),
                    found: super::ReadBack::Gone,
                    undone: false,
                }),
            }
        }
    }

    /// Registers `definition`, or brings this environment's own task back to it, as
    /// [`Registration::set_up`] does.
    ///
    /// # Errors
    ///
    /// Returns what went wrong, as [`Registration::set_up`] does.
    pub fn register(definition: &TaskDefinition) -> Result<(), TaskError> {
        registration(definition)?.set_up().map(drop)
    }

    /// Registers `definition` and says what that changed, holding the registration for the change
    /// alone, as [`Registration::set_up`] does.
    ///
    /// # Errors
    ///
    /// Returns what went wrong, as [`Registration::set_up`] does.
    pub fn set_up(definition: &TaskDefinition) -> Result<TaskChange, TaskError> {
        registration(definition)?.set_up()
    }

    /// Removes this environment's own task, and says whether there was one.
    ///
    /// # Errors
    ///
    /// Returns what went wrong, as [`Registration::clear`] does.
    pub fn remove(definition: &TaskDefinition) -> Result<bool, TaskError> {
        clear(definition).map(|change| matches!(change, TaskChange::Removed { .. }))
    }

    /// Removes this environment's own task and says what that changed, holding the registration
    /// for the removal alone, as [`Registration::clear`] does.
    ///
    /// # Errors
    ///
    /// Returns what went wrong, as [`Registration::clear`] does.
    pub fn clear(definition: &TaskDefinition) -> Result<TaskChange, TaskError> {
        registration(definition)?.clear()
    }

    /// Undoes `change`, holding the registration for the undoing alone, as
    /// [`Registration::undo`] does.
    ///
    /// # Errors
    ///
    /// Returns what went wrong, as [`Registration::undo`] does.
    pub fn undo(definition: &TaskDefinition, change: &TaskChange) -> Result<(), TaskError> {
        registration(definition)?.undo(change)
    }

    /// A definition written for the Task Scheduler to read, as UTF-16, in the environment's
    /// owner-only state directory, and removed again when this is dropped.
    struct Written {
        file: std::path::PathBuf,
    }

    impl Written {
        /// Writes `xml` for `definition`'s task.
        fn definition(definition: &TaskDefinition, xml: &str) -> Result<Self, TaskError> {
            let file = definition
                .working_directory
                .join(format!("{}.xml", definition.name));
            let mut bytes = vec![0xff, 0xfe];
            bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
            kr_ipc::paths::write_owner_only_file(&file, &bytes).map_err(|error| {
                TaskError::Unwritten(format!(
                    "write the definition of {}: {error}",
                    definition.name
                ))
            })?;
            Ok(Self { file })
        }

        /// Registers what was written under `definition`'s name, through the Task Scheduler.
        ///
        /// `replace` says the task under the name is this environment's own, found so under the
        /// registration lock, and is replaced. Otherwise the name was free when it was looked at, and
        /// the creation takes it only if it still is: a definition given as XML without `/F` is
        /// registered as a new task and refused when the name is held, so a task something else made
        /// in the meantime is never replaced.
        fn register(&self, definition: &TaskDefinition, replace: bool) -> Result<(), TaskError> {
            let file_text = self.file.display().to_string();
            let mut arguments = vec!["/Create", "/TN", &definition.name, "/XML", &file_text];
            if replace {
                arguments.push("/F");
            }
            let output = schtasks_within(Asked::Register, &arguments)?;
            if !output.status.success() {
                return Err(refused(
                    Asked::Register,
                    &did_not_register(&definition.name),
                    &output,
                ));
            }
            Ok(())
        }
    }

    impl Drop for Written {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.file);
        }
    }

    /// Registers `definition` through the Task Scheduler, as [`Written::register`] does.
    #[cfg(test)]
    pub(super) fn create_task(definition: &TaskDefinition, replace: bool) -> Result<(), TaskError> {
        Written::definition(definition, &definition.xml())?.register(definition, replace)
    }

    /// Removes the task under `definition`'s name, which the caller found to be this environment's
    /// own under the registration lock.
    fn delete(definition: &TaskDefinition) -> Result<(), TaskError> {
        let output = schtasks_within(Asked::Remove, &["/Delete", "/TN", &definition.name, "/F"])?;
        if !output.status.success() {
            return Err(refused(
                Asked::Remove,
                &did_not_remove(&definition.name),
                &output,
            ));
        }
        Ok(())
    }

    /// Reads how the task's last run ended, which is one result for all of its runs.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the Task Scheduler could not be asked, or its list has no
    /// result for the task.
    pub fn last_result(definition: &TaskDefinition) -> Result<LastResult, TaskError> {
        let output = schtasks_within(
            Asked::Query,
            &["/Query", "/TN", &definition.name, "/V", "/FO", "CSV", "/NH"],
        )?;
        if !output.status.success() {
            return Err(refused(
                Asked::Query,
                &could_not_list(&definition.name),
                &output,
            ));
        }
        decode_output(&output.stdout)
            .lines()
            .find(|line| !line.trim().is_empty())
            .and_then(last_result_in)
            .ok_or_else(|| TaskError::Scheduler {
                asked: Asked::Query,
                outcome: Outcome::Ended(output.status.code()),
                detail: format!(
                    "the Task Scheduler's list of {} has no last result",
                    definition.name
                ),
            })
    }

    /// Asks the Task Scheduler to run `definition`'s task once, now.
    ///
    /// # Errors
    ///
    /// Returns [`RunFailure::NotRun`] when the Task Scheduler could not be asked, and
    /// [`RunFailure::Failed`] when it was asked and did not start the run, which it may have begun
    /// first.
    pub fn run(definition: &TaskDefinition) -> Result<(), RunFailure> {
        let output = scheduler_within(&schtasks(), &["/Run", "/I", "/TN", &definition.name])?;
        if output.status.success() {
            return Ok(());
        }
        Err(RunFailure::Failed(format!(
            "{}: {}",
            did_not_run(&definition.name),
            decode_output(&output.stderr).trim()
        )))
    }
}

/// Refuses to start a daemon in a login session other than the one that work an earlier daemon of
/// this environment left is still running in.
///
/// Windows ends a login session's processes when the user signs out of it, so an environment's
/// work has to stay in one session: a worker in another would be ended by the wrong sign-out, or
/// outlive the one that ends the rest. A daemon that took over work in another session would then
/// start its own workers in this one, and the environment would be in two. So what an earlier
/// daemon left is read before anything is recovered, adopted or accepted, and a daemon whose
/// session is not the one it runs in refuses to start, naming the session and the way out.
///
/// What counts as work is what recovery would act on: a worker of a live session, and a launch
/// that was handed over and reported a process, was claimed, or was fenced, since a fenced launch
/// is unresolved and may still be running. A launch that reported no process is not work: a worker
/// starts a shell only after its claim, which recovery fences before anything is served. Each
/// process is read by the kernel, so nothing a record says is believed, and the boot a record
/// belongs to needs no check: a process that has ended is not work, whether a sign-out or a
/// restart of the machine ended it, which is how a daemon in the next session is told apart from
/// one beside work left behind. See [`work_elsewhere`] for how a process the kernel does not
/// establish is read.
///
/// # Errors
///
/// Returns the refusal, or the registry's failure to be read.
#[cfg(windows)]
pub(crate) fn refuse_work_in_another_session(
    registry: &crate::registry::Registry,
    here: u32,
) -> crate::error::Result<()> {
    use crate::registry::LaunchPhase;

    let mut left: Vec<kr_protocol::identity::ProcessStartIdentity> = registry
        .workers()?
        .into_iter()
        .map(|worker| worker.process_identity)
        .collect();
    for phase in [
        LaunchPhase::Spawned,
        LaunchPhase::Claimed,
        LaunchPhase::Fenced,
    ] {
        left.extend(
            registry
                .reservations_in(phase)?
                .into_iter()
                .filter_map(|reservation| reservation.launcher_identity),
        );
    }
    // By the whole identity: two records may name one number, of which only the later is a
    // process that still runs.
    left.sort();
    left.dedup();
    let settled = settle_unread(
        &left,
        here,
        read_recorded_process,
        std::thread::sleep,
        std::time::Instant::now,
    );
    // So that a log that shows a start that waited, or a refusal that came after the readings,
    // says so.
    for line in &settled.decided {
        eprintln!("kr-controller: {line}");
    }
    let Settled {
        elsewhere, unread, ..
    } = settled;
    if elsewhere.is_empty() && unread.is_empty() {
        return Ok(());
    }
    let mut said = format!(
        "this daemon did not start: this environment's work is still running outside this \
         daemon's login session, {here}, and a daemon here takes none of it over"
    );
    if !elsewhere.is_empty() {
        said.push_str(&format!(" (processes {})", elsewhere.join(", ")));
    }
    if !unread.is_empty() {
        said.push_str(&format!(
            "; the login session of the processes {} could not be read",
            unread.join(", ")
        ));
    }
    said.push_str(if elsewhere.is_empty() {
        ". End those processes, or restart the machine"
    } else {
        ". Sign in to that session and end the work there, or end those processes, or restart the \
         machine"
    });
    Err(crate::error::ControllerError::work_in_another_session(said))
}

/// What the kernel said of one process an earlier daemon recorded that has not ended.
#[cfg(any(windows, test))]
#[derive(Debug)]
struct Seen {
    /// Its identifier.
    pid: u32,
    /// Whether the kernel establishes it as the process that was recorded.
    state: kr_ipc::identity::ProcessState,
    /// Its login session and whether it is this account's, or the failure to read them.
    facts: std::io::Result<(u32, bool)>,
}

/// Which of the recorded processes that have not ended are in a login session other than `here`,
/// and which run where this account cannot read their session.
///
/// A process the kernel establishes as the recorded one is read by its session. One it does not
/// establish (its reading failed, or the clock it is judged against has stepped back, so that a
/// creation time lies ahead of it) is read by its session as well when this account can read it,
/// since then it may be a worker of this environment whose reading failed for a reason other than
/// being another account's. When it cannot be read, or is another account's, it is not work: the
/// processes of an environment are created by a task of the account that runs its daemon, which
/// can open them, so a number this account cannot open is another account's process by now.
#[cfg(any(windows, test))]
fn work_elsewhere(seen: &[Seen], here: u32) -> (Vec<String>, Vec<String>) {
    use kr_ipc::identity::ProcessState;

    let mut elsewhere = Vec::new();
    let mut unread = Vec::new();
    for one in seen {
        let running = match &one.state {
            ProcessState::Ended => continue,
            ProcessState::Running => true,
            ProcessState::Unknown { .. } => false,
        };
        match &one.facts {
            Ok((session, _)) if *session == here => {}
            Ok((_, false)) if !running => {}
            Ok((session, _)) => elsewhere.push(format!("{} in session {session}", one.pid)),
            Err(_) if running => unread.push(one.pid.to_string()),
            Err(_) => {}
        }
    }
    (elsewhere, unread)
}

/// The most that a daemon waits, counted from the start of the readings, for a process that runs
/// where this account cannot read its login session. A start can wait longer: for the first pass,
/// which is not bounded, or for the one reading that began before this time (see
/// [`settle_unread`]).
#[cfg(any(windows, test))]
const UNREAD_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// How long to wait between two readings of such a process.
#[cfg(any(windows, test))]
const UNREAD_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

/// How many times such a process is read again: with [`UNREAD_PAUSE`], [`UNREAD_BOUND`] in all.
/// A reading takes time and a pause lasts at least as long as it is told to, so the bound ends
/// the readings first and a daemon reads a process at most 40 times in all; the 41 of the first
/// reading and these 40 are reached only by a clock that stands still while a reading is made.
#[cfg(any(windows, test))]
const UNREAD_PAUSES: u32 = 40;

/// What [`settle_unread`] made of the recorded processes.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct Settled {
    /// The processes that run in a login session other than this daemon's, each with its session.
    elsewhere: Vec<String>,
    /// The processes still running, or not established as ended, whose session could not be read.
    unread: Vec<String>,
    /// One line, for the daemon's log, for each process that a reading after the first decided,
    /// and for each that was read more than once and is still unresolved.
    decided: Vec<String>,
}

/// The process number of a recorded identity, as the kernel is asked about it.
#[cfg(any(windows, test))]
fn recorded_pid(identity: &kr_protocol::identity::ProcessStartIdentity) -> u32 {
    u32::try_from(identity.pid.get()).unwrap_or(u32::MAX)
}

/// Reads the recorded processes as [`work_elsewhere`] judges them, and reads again those that run
/// where this account cannot read their login session.
///
/// A worker that is ending can be refused a reading of its session for a moment before the
/// kernel reports it gone, and a process whose session this account may not read is refused one
/// for as long as it runs; one reading cannot tell the two apart. So a process that is running
/// and unreadable is read again, and only that process, [`UNREAD_PAUSE`] apart, at most
/// [`UNREAD_PAUSES`] times and within [`UNREAD_BOUND`] of the start, by the clock `now`: each
/// pause is cut to the time left, and no later reading begins after it. The first pass is not
/// bounded: it reads every identity once, however long that takes. So a start waits at most as
/// long as that pass, or as the bound and the one reading that began before it, whichever is
/// longer; and if the first pass alone takes the bound or more, no process is read again.
///
/// A process stops counting only when the kernel says that it ended or its session is read: one
/// that read as running and then cannot be read or established stays unresolved, and so does one
/// the time ran out on. Each is returned as unread, as a single reading returns a process that is
/// running and unreadable. Work that is readable in another session ends the readings at once: it
/// is refused whatever else is unread. `read` answers `None` for a process that has ended, and
/// `pause` waits for the time it is given.
#[cfg(any(windows, test))]
fn settle_unread(
    left: &[kr_protocol::identity::ProcessStartIdentity],
    here: u32,
    mut read: impl FnMut(&kr_protocol::identity::ProcessStartIdentity) -> Option<Seen>,
    mut pause: impl FnMut(std::time::Duration),
    mut now: impl FnMut() -> std::time::Instant,
) -> Settled {
    let deadline = now() + UNREAD_BOUND;
    let mut settled = Settled::default();
    // The identities not yet resolved, each with how many times it was read.
    let mut waiting: Vec<(&kr_protocol::identity::ProcessStartIdentity, u32)> =
        left.iter().map(|identity| (identity, 0)).collect();
    for reading in 0..=UNREAD_PAUSES {
        if reading > 0 {
            let remaining = deadline.saturating_duration_since(now());
            if remaining.is_zero() {
                break;
            }
            pause(remaining.min(UNREAD_PAUSE));
        }
        let mut unresolved = Vec::new();
        let mut rest = waiting.into_iter();
        while let Some((identity, earlier)) = rest.next() {
            if reading > 0 && now() > deadline {
                unresolved.push((identity, earlier));
                unresolved.extend(rest.by_ref());
                break;
            }
            let times = earlier + 1;
            let pid = recorded_pid(identity);
            let Some(one) = read(identity) else {
                if reading > 0 {
                    settled.decided.push(decision(pid, times, "it has ended"));
                }
                continue;
            };
            let (there, unseen) = work_elsewhere(std::slice::from_ref(&one), here);
            // What was running when it was first read does not stop counting for being read
            // by no session later, whether it still runs or the kernel no longer establishes it.
            if !unseen.is_empty() || (reading > 0 && one.facts.is_err()) {
                unresolved.push((identity, times));
                continue;
            }
            if reading > 0 {
                let outcome = if there.is_empty() {
                    "it is not work outside this daemon's login session"
                } else {
                    "it runs in another login session"
                };
                settled.decided.push(decision(pid, times, outcome));
            }
            settled.elsewhere.extend(there);
        }
        waiting = unresolved;
        if waiting.is_empty() || !settled.elsewhere.is_empty() {
            break;
        }
    }
    for (identity, times) in waiting {
        let pid = recorded_pid(identity);
        settled.unread.push(pid.to_string());
        if times > 1 {
            settled.decided.push(decision(
                pid,
                times,
                "its login session could not be read, and it is not known to have ended",
            ));
        }
    }
    settled
}

/// The line of the daemon's log that says what the readings after the first made of a process.
#[cfg(any(windows, test))]
fn decision(pid: u32, times: u32, outcome: &str) -> String {
    format!("recorded process {pid}, read {times} times: {outcome}")
}

/// What the kernel says of the recorded process `identity` now: `None` when it has ended, and
/// otherwise its state and the facts of its login session.
#[cfg(windows)]
fn read_recorded_process(identity: &kr_protocol::identity::ProcessStartIdentity) -> Option<Seen> {
    let pid = recorded_pid(identity);
    let state = kr_ipc::identity::process_state(identity);
    // What has ended is not read again.
    (state != kr_ipc::identity::ProcessState::Ended).then(|| Seen {
        pid,
        state,
        facts: kr_ipc::starter::process_facts(pid).map(|facts| (facts.session, facts.same_user)),
    })
}

#[cfg(windows)]
pub use self::launching::{StarterExit, TaskSupervisor, run_starter};

/// A launch, from the daemon that hands it over to the starter that creates it.
///
/// The daemon never creates a worker. For each launch it validates the environment's task, opens
/// one instance of the launch pipe, runs the task and waits on that instance; the task's starter
/// reaches it, says which environment it serves, is checked, is handed the launch, creates the
/// process ([`kr_ipc::starter::start_child`]) and reports it. What the daemon records is the
/// identity the starter read from the handle that created the process.
///
/// The outcome follows what the daemon can know. Nothing handed over is [`LaunchOutcome::NotStarted`]:
/// the task was missing, foreign or not this build's, the run failed, no starter came, or the one
/// that came was not this installation's starter. A launch handed over whose answer was lost is
/// [`LaunchOutcome::Uncertain`] with no process identifier, because the starter may have created
/// something. A starter's refusal is `NotStarted` when its child was ended, and `Uncertain` when
/// it could not be.
#[cfg(windows)]
mod launching {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use kr_ipc::paths::{EnvironmentPaths, HostPaths};
    use kr_ipc::starter::{self, ChildCommand, LaunchListener, LaunchStream, Reached};
    use kr_protocol::identity::ProcessStartIdentity;
    use kr_protocol::ids::EnvironmentId;
    use serde::{Deserialize, Serialize};

    use super::{SETUP_ACTION, Standing, TaskDefinition, run, standing, task_differs};
    use kr_protocol::identity::WorkerProfile;

    use crate::supervision::{
        LaunchOutcome, Readiness, RunFailure, ServiceLaunch, TASK_SCHEDULER_BOUND, WorkerLaunch,
        WorkerSupervisor,
    };

    /// The version of the exchange on the launch pipe.
    const LAUNCH_PROTOCOL: u32 = 2;

    /// How long the task's starter is given to reach a launch once the task has been run: the
    /// Task Scheduler starts a process within a second or two, and a machine under load is slower.
    const REACH_BOUND: Duration = Duration::from_secs(30);

    /// How long each message of the exchange is given.
    const EXCHANGE_BOUND: Duration = Duration::from_secs(10);

    /// How long a starter waits for the daemon's answer to its hello.
    ///
    /// The task starts the starter while the call that runs the task is still waiting for the Task
    /// Scheduler, and the daemon answers only once that call has returned. The call is given
    /// [`TASK_SCHEDULER_BOUND`] before it is taken for hung, so a starter that gave up after the
    /// ten seconds a message of the exchange is given would leave without its launch whenever the
    /// Scheduler was slow to answer a run it had already carried out.
    const ANSWER_BOUND: Duration =
        Duration::from_secs(TASK_SCHEDULER_BOUND.as_secs() + EXCHANGE_BOUND.as_secs());

    /// How long a starter is given to create the process and report it.
    const REPORT_BOUND: Duration = Duration::from_secs(30);

    /// What a starter says first: the exchange it speaks and the environment it serves.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StarterHello {
        protocol: u32,
        environment: EnvironmentId,
    }

    /// One variable a launch sets for the process it starts.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Variable {
        name: String,
        value: String,
    }

    /// The one launch the daemon hands a starter it accepted.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Launch {
        program: String,
        arguments: Vec<String>,
        working_directory: String,
        environment: Vec<Variable>,
        /// The daemon's login session, which the process must run in.
        session: u32,
        /// The name of a desktop of its own to make the process on, apart from the person's
        /// interactive one, or `None` to run it on the starter's.
        own_desktop: Option<String>,
    }

    /// What the daemon answers a starter's hello with.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", deny_unknown_fields)]
    enum Answer {
        /// The launch, for a starter the daemon accepted.
        Launch(Launch),
        /// Nothing, and why.
        Declined { reason: String },
    }

    /// What a starter reports once it has acted on a launch.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", deny_unknown_fields)]
    enum Report {
        /// The process was created, checked and let run.
        Started {
            identity: ProcessStartIdentity,
            session: u32,
            in_job: bool,
        },
        /// The process was not let run, and why; `remaining` when one was created and could not
        /// be ended.
        Refused { detail: String, remaining: bool },
    }

    fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, String> {
        kr_cbor::to_canonical_vec(message).map_err(|error| format!("encode: {error}"))
    }

    fn decode<T: serde::de::DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T, String> {
        kr_cbor::from_canonical_slice(bytes, &kr_cbor::Limits::DEFAULT)
            .map_err(|error| format!("decode: {error}"))
    }

    /// The desktop a worker is made on, by its profile.
    ///
    /// A headless worker has no business on the person's desktop, so it is made one of its own,
    /// named for the worker. A desktop-bound worker belongs to that desktop, and so does every
    /// service: they are created on the starter's own.
    fn own_desktop(launch: &WorkerLaunch) -> Option<String> {
        match launch.profile {
            WorkerProfile::HeadlessUser => Some(launch.label()),
            WorkerProfile::DesktopBound => None,
        }
    }

    #[cfg(test)]
    mod placement {
        use kr_protocol::identity::WorkerProfile;

        use super::own_desktop;
        use crate::supervision::WorkerLaunch;

        fn launch(profile: WorkerProfile) -> WorkerLaunch {
            WorkerLaunch {
                reservation_id: kr_protocol::worker::ReservationId::new(kr_ipc::new_uuid()),
                session_id: kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
                environment_id: kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
                display_number: kr_protocol::session::DisplayNumber::new(1),
                program: "kr-worker.exe".into(),
                rendezvous: "rendezvous".into(),
                runtime_directory: "runtime".into(),
                state_directory: "state".into(),
                jobs_directory: "jobs".into(),
                working_directory: "work".into(),
                desktop_environment: Vec::new(),
                profile,
            }
        }

        /// KR-REQ-03.24: the mapping from a worker's profile to the desktop it is made on: a
        /// headless worker's own, named for the worker, and the starter's own for a desktop-bound
        /// one. That `start` hands this over is shown by the keyed native case, which starts a
        /// real session of each profile and reads the desktop each one is on.
        #[test]
        fn only_a_headless_worker_is_made_on_a_desktop_of_its_own() {
            let headless = launch(WorkerProfile::HeadlessUser);
            assert_eq!(own_desktop(&headless), Some(headless.label()));
            assert_eq!(own_desktop(&launch(WorkerProfile::DesktopBound)), None);
        }
    }

    /// The Windows supervisor: every worker, and every service, is created by the environment's
    /// scheduled task's starter, never by this daemon, so none of them is ever in a job this daemon
    /// runs in.
    #[derive(Debug)]
    pub struct TaskSupervisor {
        environment: EnvironmentPaths,
        expected: TaskDefinition,
        /// How long a test makes the daemon take to answer a starter whose hello it has received.
        #[cfg(feature = "testing")]
        slow_answer: Duration,
    }

    impl TaskSupervisor {
        /// A supervisor for `environment`, whose task runs `starter`: this installation's
        /// `kr-controller`.
        ///
        /// # Errors
        ///
        /// Returns the operating system's error when this process's account cannot be read.
        pub fn new(environment: EnvironmentPaths, starter: &Path) -> std::io::Result<Self> {
            let user = starter::current_user_sid()?;
            let expected = TaskDefinition::for_setup(user, &environment, starter);
            Ok(Self::for_definition(environment, expected))
        }

        /// A supervisor for `environment` whose task must be exactly `expected`: a test host that
        /// registered its task with the logon its session allows expects that one.
        #[must_use]
        pub const fn for_definition(
            environment: EnvironmentPaths,
            expected: TaskDefinition,
        ) -> Self {
            Self {
                environment,
                expected,
                #[cfg(feature = "testing")]
                slow_answer: Duration::ZERO,
            }
        }

        /// Makes the daemon answer a starter `extra` after it has received and checked the
        /// starter's hello, for this host's own tests: the wait a starter has for that answer is
        /// what a Task Scheduler slow to answer the run it carried out holds it in. The starter's
        /// wait is measured from before it writes the hello, so the delay, which begins once the
        /// daemon has the hello, always falls inside the wait. It compiles to nothing without the
        /// `testing` feature, and no shipped build enables it.
        #[cfg(feature = "testing")]
        #[must_use]
        pub const fn answering_late(mut self, extra: Duration) -> Self {
            self.slow_answer = extra;
            self
        }

        /// Hands one launch to the environment's starter and says what came of it.
        fn hand_over(
            &self,
            launch: &ServiceLaunch,
            variables: &[(String, String)],
            own_desktop: Option<String>,
        ) -> LaunchOutcome {
            let not_started = |detail: String| LaunchOutcome::NotStarted { detail };
            match standing(&self.expected) {
                Ok(Standing::Owned(differences)) if differences.is_empty() => {}
                Ok(Standing::Owned(differences)) => {
                    return not_started(task_differs(&self.expected.name, &differences));
                }
                Ok(Standing::Absent) => {
                    return not_started(format!(
                        "the environment has no task to start workers: {SETUP_ACTION}"
                    ));
                }
                Ok(Standing::Foreign(foreign)) => {
                    return not_started(format!("{foreign}: {SETUP_ACTION} for this environment"));
                }
                Err(error) => return not_started(error.to_string()),
            }
            let (Some(program), Some(working_directory)) =
                (launch.program.to_str(), launch.working_directory.to_str())
            else {
                return not_started(format!(
                    "{} or the directory it runs in is not a path this host can hand over",
                    launch.program.display()
                ));
            };
            let session = match starter::current_session() {
                Ok(session) => session,
                Err(error) => {
                    return not_started(format!("this daemon's login session: {error}"));
                }
            };
            let listener = match self
                .environment
                .starter_endpoint()
                .map_err(|error| error.to_string())
                .and_then(|endpoint| {
                    LaunchListener::create(&endpoint).map_err(|error| error.to_string())
                }) {
                Ok(listener) => listener,
                Err(detail) => {
                    return not_started(format!("the launch pipe could not be opened: {detail}"));
                }
            };
            // The launch reaches a starter only through this instance, so a run that failed, or a
            // starter that never came, leaves nothing that could still start it once the instance
            // is dropped.
            if let Err(failure) = run(&self.expected) {
                let detail = match failure {
                    RunFailure::NotRun(detail) | RunFailure::Failed(detail) => detail,
                };
                return not_started(detail);
            }
            let mut stream = match listener.accept(Instant::now() + REACH_BOUND) {
                Ok(Some(stream)) => stream,
                Ok(None) => {
                    return not_started(format!(
                        "the environment's task {} was run and no starter reached the launch within \
                         {:?}",
                        self.expected.name, REACH_BOUND
                    ));
                }
                Err(error) => {
                    return not_started(format!("waiting for the starter failed: {error}"));
                }
            };
            if let Err(reason) = self.accept_starter(&mut stream, session) {
                // Best effort: a starter that is told why logs nothing and starts nothing either way.
                if let Ok(declined) = encode(&Answer::Declined {
                    reason: reason.clone(),
                }) {
                    let _ = stream.send(&declined, Instant::now() + EXCHANGE_BOUND);
                }
                return not_started(reason);
            }
            #[cfg(feature = "testing")]
            std::thread::sleep(self.slow_answer);
            let handed = Launch {
                program: program.to_owned(),
                arguments: launch.arguments.clone(),
                working_directory: working_directory.to_owned(),
                environment: variables
                    .iter()
                    .map(|(name, value)| Variable {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .collect(),
                session,
                own_desktop,
            };
            let bytes = match encode(&Answer::Launch(handed)) {
                // A frame the pipe would refuse to carry is refused here, before anything leaves
                // this daemon: it is nothing started, not a launch whose answer was lost.
                Ok(bytes) if bytes.len() > starter::MAX_LAUNCH_FRAME => {
                    let detail = format!(
                        "the launch of {} is {} bytes, more than the {} the launch pipe carries",
                        launch.program.display(),
                        bytes.len(),
                        starter::MAX_LAUNCH_FRAME
                    );
                    if let Ok(declined) = encode(&Answer::Declined {
                        reason: detail.clone(),
                    }) {
                        let _ = stream.send(&declined, Instant::now() + EXCHANGE_BOUND);
                    }
                    return not_started(detail);
                }
                Ok(bytes) => bytes,
                Err(detail) => return not_started(detail),
            };
            // From here the starter may have the launch, so a failure is uncertain, never nothing.
            let uncertain = |detail: String| LaunchOutcome::Uncertain { detail, pid: None };
            if let Err(error) = stream.send(&bytes, Instant::now() + EXCHANGE_BOUND) {
                return uncertain(format!(
                    "the launch was handed to the starter and may not have arrived: {error}"
                ));
            }
            let report = match stream
                .receive(Instant::now() + REPORT_BOUND)
                .map_err(|error| error.to_string())
                .and_then(|bytes| decode::<Report>(&bytes))
            {
                Ok(report) => report,
                Err(detail) => {
                    return uncertain(format!(
                        "the starter took the launch and its answer was lost: {detail}"
                    ));
                }
            };
            match report {
                Report::Started {
                    identity,
                    session: started_in,
                    ..
                } if started_in == session => LaunchOutcome::Started(identity),
                Report::Started {
                    session: started_in,
                    ..
                } => uncertain(format!(
                    "the starter reports a process in login session {started_in}, not {session}"
                )),
                Report::Refused {
                    detail,
                    remaining: false,
                } => not_started(detail),
                Report::Refused {
                    detail,
                    remaining: true,
                } => uncertain(detail),
            }
        }

        /// Checks that the process at the other end is this installation's starter, of this user,
        /// in this daemon's session, and that it serves this environment in this exchange.
        fn accept_starter(&self, stream: &mut LaunchStream, session: u32) -> Result<(), String> {
            let peer = stream
                .peer()
                .map_err(|error| format!("the process that reached the launch: {error}"))?;
            if let Some(refusal) = super::starter_refusal(
                &super::Reaching {
                    pid: peer.pid,
                    image: &peer.image,
                    same_user: peer.same_user,
                    session: peer.session,
                },
                &self.expected.starter,
                session,
            ) {
                return Err(refusal);
            }
            let hello: StarterHello = stream
                .receive(Instant::now() + EXCHANGE_BOUND)
                .map_err(|error| error.to_string())
                .and_then(|bytes| decode(&bytes))
                .map_err(|detail| format!("the starter did not say who it is: {detail}"))?;
            if hello.protocol != LAUNCH_PROTOCOL {
                return Err(format!(
                    "the starter speaks launch exchange {}, not {LAUNCH_PROTOCOL}",
                    hello.protocol
                ));
            }
            if hello.environment != self.expected.environment_id {
                return Err(format!(
                    "the starter serves environment {}, not {}",
                    hello.environment, self.expected.environment_id
                ));
            }
            Ok(())
        }
    }

    impl WorkerSupervisor for TaskSupervisor {
        fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
            self.hand_over(
                &launch.service(),
                &launch.desktop_environment,
                own_desktop(launch),
            )
        }

        fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
            self.hand_over(launch, &[], None)
        }

        fn describe(&self) -> &'static str {
            "the environment's scheduled task, whose starter creates each worker outside this \
             daemon's jobs"
        }

        fn readiness(&self) -> Readiness {
            let found = match standing(&self.expected) {
                Ok(Standing::Owned(differences)) if differences.is_empty() => {
                    return Readiness::Ready;
                }
                Ok(Standing::Owned(_)) => {
                    "the environment's scheduled task is not the one this installation registers, \
                     so no worker can be started"
                }
                Ok(Standing::Absent) => {
                    "the environment has no scheduled task to start workers, so none can be started"
                }
                Ok(Standing::Foreign(_)) => {
                    "the scheduled task under this environment's name is not this installation's, \
                     so no worker can be started"
                }
                Err(_) => {
                    "the Task Scheduler could not be read, so whether a worker can be started is \
                     not known"
                }
            };
            Readiness::Unavailable {
                found,
                remedy: "Run kr host startup --set standalone, which registers or repairs the \
                         environment's task.",
            }
        }
    }

    /// How long a starter looks for a waiting launch before it looks for a start claim.
    const LOOK_BOUND: Duration = Duration::from_secs(5);

    /// What a starter run ended with, which the Task Scheduler records as the run's result.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u8)]
    pub enum StarterExit {
        /// It created what it was asked to, or found nothing to do.
        Done = 0,
        /// The daemon declined it, or the exchange failed before anything was created.
        Declined = 2,
        /// It refused to let a process run.
        Refused = 3,
        /// The environment or the machine could not be read.
        Unusable = 4,
    }

    /// Runs this process as the environment's starter, for the environment whose roots are given.
    ///
    /// It takes the launch waiting on the environment's launch pipe, if there is one. Otherwise it
    /// takes a start claim, if there is one it may still act on, and starts the environment's
    /// control daemon. Otherwise it creates nothing. Whatever it creates, it creates suspended and
    /// lets run only once [`kr_ipc::starter::start_child`] has checked it.
    #[must_use]
    pub fn run_starter(runtime_root: &Path, state_root: &Path) -> StarterExit {
        let Ok(paths) = HostPaths::new(runtime_root, state_root) else {
            return StarterExit::Unusable;
        };
        let Ok(Some(environment_id)) = paths.recorded_environment_id() else {
            return StarterExit::Unusable;
        };
        let environment = paths.environment(environment_id);
        let Ok(endpoint) = environment.starter_endpoint() else {
            return StarterExit::Unusable;
        };
        match starter::connect(&endpoint, Instant::now() + LOOK_BOUND) {
            Ok(Reached::Connected(stream)) => serve_launch(stream, environment_id),
            Ok(Reached::NoInstance | Reached::Busy) | Err(_) => {
                start_claimed_daemon(&environment, runtime_root, state_root)
            }
        }
    }

    /// Serves the one launch this starter reached.
    fn serve_launch(mut stream: LaunchStream, environment: EnvironmentId) -> StarterExit {
        let hello = StarterHello {
            protocol: LAUNCH_PROTOCOL,
            environment,
        };
        let Ok(bytes) = encode(&hello) else {
            return StarterExit::Declined;
        };
        // The wait for the answer is measured from before the hello is written, so the daemon
        // cannot have the hello, and begin to answer, before the wait has begun.
        let answer_by = Instant::now() + ANSWER_BOUND;
        if stream
            .send(&bytes, Instant::now() + EXCHANGE_BOUND)
            .is_err()
        {
            return StarterExit::Declined;
        }
        let answer = stream
            .receive(answer_by)
            .map_err(|error| error.to_string())
            .and_then(|bytes| decode::<Answer>(&bytes));
        let launch = match answer {
            Ok(Answer::Launch(launch)) => launch,
            Ok(Answer::Declined { .. }) | Err(_) => return StarterExit::Declined,
        };
        let program = PathBuf::from(&launch.program);
        let line = kr_worker::pty::command_line(
            &std::iter::once(launch.program.clone())
                .chain(launch.arguments.iter().cloned())
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        );
        let variables: Vec<(String, String)> = launch
            .environment
            .iter()
            .map(|variable| (variable.name.clone(), variable.value.clone()))
            .collect();
        let started = starter::start_child(&ChildCommand {
            application: &program,
            command_line: &line,
            directory: Path::new(&launch.working_directory),
            environment: &variables,
            session: launch.session,
            output: None,
            own_desktop: launch.own_desktop.as_deref(),
        });
        let (report, exit) = match started {
            Ok(child) => (
                Report::Started {
                    identity: child.identity,
                    session: child.session,
                    in_job: child.in_job,
                },
                StarterExit::Done,
            ),
            Err(refusal) => (
                Report::Refused {
                    detail: refusal.detail,
                    remaining: refusal.remaining_pid.is_some(),
                },
                StarterExit::Refused,
            ),
        };
        // A report that does not arrive leaves the daemon uncertain, which is what it must be:
        // the process, if one was let run, is running.
        if let Ok(bytes) = encode(&report) {
            let _ = stream.send(&bytes, Instant::now() + EXCHANGE_BOUND);
        }
        exit
    }

    /// Starts the environment's control daemon for a start claim this starter took, if there is
    /// one it may still act on.
    fn start_claimed_daemon(
        environment: &EnvironmentPaths,
        runtime_root: &Path,
        state_root: &Path,
    ) -> StarterExit {
        let Ok(boot) = kr_ipc::identity::boot_identity() else {
            return StarterExit::Unusable;
        };
        let taken = match starter::take_claim(environment, &boot, kr_ipc::clock::boot_elapsed_ms())
        {
            Ok(Some(taken)) => taken,
            Ok(None) => return StarterExit::Done,
            Err(_) => return StarterExit::Unusable,
        };
        let (Ok(program), Ok(session)) =
            (kr_ipc::install::image_path(), starter::current_session())
        else {
            return StarterExit::Unusable;
        };
        let line = kr_worker::pty::command_line(&[
            program.as_os_str().to_owned(),
            "--runtime-dir".into(),
            runtime_root.as_os_str().to_owned(),
            "--state-dir".into(),
            state_root.as_os_str().to_owned(),
        ]);
        // What the daemon writes goes to the environment's log, as it does wherever a start runs
        // the daemon. A log that is not a regular file of this user's alone is not written
        // through: the daemon then runs with nothing to write to, and the command that asked for
        // it has already said what is wrong with the log.
        let log = starter::open_log(
            &environment.state_dir().join(super::DAEMON_LOG),
            starter::LogAccess::Append,
        )
        .ok();
        // The admission point: the deadline is read again right before anything is created.
        if !taken.admits(&boot, kr_ipc::clock::boot_elapsed_ms()) {
            return StarterExit::Done;
        }
        match starter::start_child(&ChildCommand {
            application: &program,
            command_line: &line,
            directory: environment.state_dir(),
            environment: &[],
            session,
            output: log.as_ref().map(std::os::windows::io::AsHandle::as_handle),
            own_desktop: None,
        }) {
            Ok(_) => StarterExit::Done,
            Err(_) => StarterExit::Refused,
        }
    }
}

/// For suites that host a daemon on Windows: the environment's task registered for a test's own
/// temporary environment, and the supervisor that starts through it.
///
/// A daemon a test hosts runs inside `cargo test`'s job, which kills its members when it closes
/// and forbids breakaway, so a worker it created itself would die with the test. Through the task
/// it creates nothing itself: the task's starter creates the worker, outside that job.
#[cfg(all(windows, feature = "testing"))]
pub mod testing {
    use std::path::{Path, PathBuf};

    use kr_ipc::paths::EnvironmentPaths;

    use super::{LogonType, TaskDefinition, TaskSupervisor, register, remove};

    /// The logon this host can register a task with: the one the setup step registers in a
    /// session where the user is signed in, and the one without a session in session 0, where a
    /// test host runs with nobody signed in.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when this process's session cannot be read.
    pub fn logon_for_this_session() -> std::io::Result<LogonType> {
        Ok(if kr_ipc::starter::current_session()? == 0 {
            LogonType::S4U
        } else {
            LogonType::InteractiveToken
        })
    }

    /// Finds a binary this workspace built for the test running now.
    ///
    /// No one package's `CARGO_BIN_EXE_` names both `kr-controller` and `kr-worker`, so a suite
    /// finds them where the build put them: beside the directory its own executable is in, which
    /// is `target/<profile>/deps`.
    ///
    /// # Errors
    ///
    /// Returns what to build when the binary is not there.
    pub fn built_binary(name: &str) -> Result<PathBuf, String> {
        let this = std::env::current_exe().map_err(|error| format!("this test: {error}"))?;
        let profile = this
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| format!("{} is not inside a build directory", this.display()))?;
        let binary = profile.join(format!("{name}.exe"));
        if binary.is_file() {
            Ok(binary)
        } else {
            Err(format!(
                "{} is not built: build it before this suite (cargo build -p {name})",
                binary.display()
            ))
        }
    }

    /// The environment's task, registered for a test and removed when this is dropped, and only
    /// if it is still that environment's own.
    ///
    /// It belongs to the test's host tree rather than to a daemon, so a daemon the test stops and
    /// starts again finds the same task.
    #[derive(Debug)]
    pub struct TestTask {
        definition: TaskDefinition,
    }

    impl TestTask {
        /// Registers `environment`'s task, running `starter`, with the logon this host allows.
        ///
        /// # Errors
        ///
        /// Returns what went wrong when the account, the session or the registration failed.
        pub fn register(environment: &EnvironmentPaths, starter: &Path) -> Result<Self, String> {
            let definition = definition(environment, starter)?;
            register(&definition).map_err(|error| error.to_string())?;
            Ok(Self { definition })
        }

        /// The definition registered.
        #[must_use]
        pub const fn definition(&self) -> &TaskDefinition {
            &self.definition
        }

        /// The supervisor that starts through this task, expecting exactly this definition.
        #[must_use]
        pub fn supervisor(&self, environment: &EnvironmentPaths) -> TaskSupervisor {
            TaskSupervisor::for_definition(environment.clone(), self.definition.clone())
        }

        /// The supervisor a daemon a test hosts starts through: the one the shipping daemon
        /// chooses where a user is signed in, and the same type over this task where nobody is.
        ///
        /// A host nobody is signed in to has no session for the setup step's task to run in, so
        /// its task logs on without one, and the shipping daemon's choice would refuse it.
        #[must_use]
        pub fn product_supervisor(
            &self,
            environment: &EnvironmentPaths,
        ) -> Box<dyn crate::supervision::WorkerSupervisor> {
            if self.definition.logon == LogonType::InteractiveToken {
                crate::supervision::detect(environment, &self.definition.starter)
            } else {
                Box::new(self.supervisor(environment))
            }
        }
    }

    impl Drop for TestTask {
        fn drop(&mut self) {
            let _ = remove(&self.definition);
        }
    }

    /// The supervisor a daemon a test hosts starts through, for an environment whose task
    /// registered `starter`, by the rule of [`TestTask::product_supervisor`].
    ///
    /// For a process that hosts a daemon on behalf of a test and does not own the task, which is
    /// the test's.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the account or the session could not be read.
    pub fn supervisor_for(
        environment: &EnvironmentPaths,
        starter: &Path,
    ) -> Result<Box<dyn crate::supervision::WorkerSupervisor>, String> {
        let expected = definition(environment, starter)?;
        Ok(if expected.logon == LogonType::InteractiveToken {
            crate::supervision::detect(environment, starter)
        } else {
            Box::new(TaskSupervisor::for_definition(
                environment.clone(),
                expected,
            ))
        })
    }

    /// A process of this user that runs in a login session other than this process's, started by
    /// the Task Scheduler and ended when this is dropped.
    ///
    /// Where this process is in a session where the user is signed in, the process runs in session
    /// 0 through a task that logs on without a session; where it is in session 0, it runs in the
    /// session where the user is signed in. Either way a recorded worker whose process is this one
    /// is a worker in another login session than the daemon's.
    #[derive(Debug)]
    pub struct ProcessInAnotherSession {
        /// The process, by its start identity.
        pub identity: kr_protocol::identity::ProcessStartIdentity,
        /// The login session it runs in.
        pub session: u32,
        /// Last: the task goes once the process has been ended.
        _task: OneShotTask,
    }

    /// A task this module registered for a test, removed when it is dropped.
    #[derive(Debug)]
    struct OneShotTask(TaskDefinition);

    impl Drop for OneShotTask {
        fn drop(&mut self) {
            let _ = remove(&self.0);
        }
    }

    impl ProcessInAnotherSession {
        /// Starts it, writing the number it finds under `directory`.
        ///
        /// # Errors
        ///
        /// Returns what went wrong when the task could not be registered or run, or the process
        /// did not come.
        pub fn start(directory: &Path) -> Result<Self, String> {
            let here = kr_ipc::starter::current_session().map_err(|error| error.to_string())?;
            let logon = if here == 0 {
                LogonType::InteractiveToken
            } else {
                LogonType::S4U
            };
            let user = kr_ipc::starter::current_user_sid().map_err(|error| error.to_string())?;
            let named = kr_ipc::new_uuid().to_string();
            let written = directory.join("process-in-another-session");
            let powershell = PathBuf::from(
                std::env::var_os("SystemRoot").ok_or("the system directory is not named")?,
            )
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
            let definition = TaskDefinition {
                name: format!("KalaReach-{}", &named[..8]),
                user,
                environment_id: kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
                logon,
                starter: powershell,
                arguments: format!(
                    "-NoProfile -NonInteractive -Command \"[IO.File]::WriteAllText('{}', \
                     [string]$PID); Start-Sleep -Seconds 600\"",
                    written.display()
                ),
                working_directory: directory.to_path_buf(),
            };
            register(&definition).map_err(|error| error.to_string())?;
            let task = OneShotTask(definition);
            super::run(&task.0).map_err(|failure| failure.detail())?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
            let pid = loop {
                if let Some(pid) = std::fs::read_to_string(&written)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                {
                    break pid;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "the task {} did not start its process within two minutes; the Task \
                         Scheduler's last result: {:?}",
                        task.0.name,
                        super::last_result(&task.0)
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            let identity =
                kr_ipc::identity::process_start_identity(pid).map_err(|error| error.to_string())?;
            let mut started = Self {
                identity,
                session: here,
                _task: task,
            };
            // Dropped, which ends the process, when it is not what was asked for.
            let session = kr_ipc::starter::process_facts(pid)
                .map_err(|error| error.to_string())?
                .session;
            if session == here {
                return Err(format!(
                    "the process runs in this process's session, {here}"
                ));
            }
            started.session = session;
            Ok(started)
        }

        /// Ends the process if it is still the one that started, held by a handle that outlasts
        /// the check.
        pub fn end(&self) {
            let _ = kr_ipc::identity::stop_process(&self.identity, kr_ipc::identity::Stop::Kill);
        }
    }

    impl Drop for ProcessInAnotherSession {
        fn drop(&mut self) {
            self.end();
        }
    }

    /// Registers `environment`'s task, running the `kr-controller` built beside this test, and
    /// returns it with the supervisor that starts through it.
    ///
    /// # Errors
    ///
    /// Returns what went wrong: the starter not built, or the task not registered.
    pub fn supervisor(
        environment: &EnvironmentPaths,
    ) -> Result<(TestTask, TaskSupervisor), String> {
        let starter = built_binary("kr-controller")?;
        let task = TestTask::register(environment, &starter)?;
        let supervisor = task.supervisor(environment);
        Ok((task, supervisor))
    }

    /// The definition a test host registers for `environment`, running `starter`, with the logon
    /// this host allows.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the account or the session could not be read.
    pub fn definition(
        environment: &EnvironmentPaths,
        starter: &Path,
    ) -> Result<TaskDefinition, String> {
        let user = kr_ipc::starter::current_user_sid()
            .map_err(|error| format!("this account: {error}"))?;
        let logon = logon_for_this_session().map_err(|error| format!("this session: {error}"))?;
        Ok(TaskDefinition::new(user, environment, starter, logon))
    }
}

#[cfg(test)]
mod tests {
    use kr_ipc::identity::ProcessState;
    use kr_ipc::testing::TempHost;

    use super::*;

    const USER: &str = "S-1-5-21-1000-2000-3000-1001";

    fn starter(host: &TempHost) -> PathBuf {
        host.root().join("bin").join("kr-controller.exe")
    }

    fn seen(pid: u32, state: ProcessState, facts: Option<(u32, bool)>) -> Seen {
        Seen {
            pid,
            state,
            facts: facts.ok_or_else(|| std::io::ErrorKind::PermissionDenied.into()),
        }
    }

    fn not_established() -> ProcessState {
        ProcessState::Unknown {
            detail: "the kernel did not say".to_owned(),
        }
    }

    /// KR-REQ-07.58: what a daemon that starts in session 2 makes of the processes an earlier
    /// daemon recorded. Only a process that runs where this daemon is not is work elsewhere; one
    /// whose session cannot be read although it runs is said to be unread; what has ended is not
    /// read at all.
    #[test]
    fn work_elsewhere_is_what_runs_in_another_login_session() {
        let (elsewhere, unread) = work_elsewhere(
            &[
                seen(10, ProcessState::Running, Some((2, true))),
                seen(11, ProcessState::Running, Some((3, true))),
                seen(12, ProcessState::Running, None),
            ],
            2,
        );
        assert_eq!(elsewhere, vec!["11 in session 3".to_owned()]);
        assert_eq!(unread, vec!["12".to_owned()]);
    }

    /// The code of this module, without the lines that are comments, which quote the words.
    fn code_without_comments() -> String {
        include_str!("windows.rs")
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .expect("the code of this module")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The code of the submodule `name` in `code`.
    fn section_of<'a>(code: &'a str, name: &str) -> &'a str {
        code.split(&format!("\nmod {name} {{"))
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_else(|| panic!("the code of {name}"))
    }

    /// How many calls in `calls` refuse a command the Task Scheduler ran, when every one of them
    /// writes its words with one of the functions beside the markers; otherwise the first that
    /// does not.
    fn refusals_in(calls: &str) -> Result<usize, String> {
        let mut refusals = 0;
        for (at, _) in calls.match_indices("refused(") {
            let named = calls[..at]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_');
            if named {
                continue;
            }
            if calls[..at].ends_with("fn ") {
                let body = calls[at..].split("\n    }\n").next().expect("its body");
                if !body.contains("format!(\"{what}: ") {
                    return Err(format!("the refusal begins with its words: {body}"));
                }
                continue;
            }
            let words = calls[at + "refused(".len()..]
                .split_once(',')
                .expect("the question that was asked")
                .1
                .trim_start();
            let first_line = words.lines().next().unwrap_or_default();
            let Some(call) = [
                "&did_not_register(",
                "&did_not_remove(",
                "&could_not_list(",
                "&could_not_list_tasks(",
            ]
            .into_iter()
            .find(|shared| words.starts_with(shared)) else {
                return Err(format!(
                    "a refusal is written with words of its own: {first_line}"
                ));
            };
            // The value of the call is the whole of the argument: only the comma that ends the
            // argument follows the call's closing parenthesis.
            let mut open = 1_usize;
            let end = words[call.len()..]
                .char_indices()
                .find_map(|(at, character)| {
                    match character {
                        '(' => open += 1,
                        ')' => open -= 1,
                        _ => {}
                    }
                    (open == 0).then_some(call.len() + at + 1)
                });
            if !end.is_some_and(|end| words[end..].trim_start().starts_with(',')) {
                return Err(format!(
                    "the words of a refusal are changed after the call that writes them: {first_line}"
                ));
            }
            refusals += 1;
        }
        Ok(refusals)
    }

    /// The Task Scheduler's refusals that a paired device is told by their reason are known to the
    /// device rule by the words their functions write, and the calls that make them run only on
    /// Windows, where no case of another platform reaches them. So the source is read: each call
    /// that writes a refusal takes its words from the function beside the markers, and the words of
    /// a marker are written once, in its constant. A call that went back to a literal would match
    /// today and stop matching on the day either side was reworded, and what the scheduler printed
    /// after it, which can hold an account's name, would reach a device.
    #[test]
    fn the_calls_to_the_task_scheduler_write_their_refusals_with_the_words_of_the_markers() {
        let code = code_without_comments();
        let section = |name: &str| section_of(&code, name);

        // The words of each marker are in the code once, in the constant that holds them.
        for (name, words) in [
            ("DID_NOT_REGISTER", DID_NOT_REGISTER),
            ("DID_NOT_REMOVE", DID_NOT_REMOVE),
            ("COULD_NOT_LIST", COULD_NOT_LIST),
            ("DID_NOT_RUN", DID_NOT_RUN),
            ("A_TASK_NAMED", A_TASK_NAMED),
            ("IS_REGISTERED", IS_REGISTERED),
            ("NOT_THE_ONE_REGISTERED", NOT_THE_ONE_REGISTERED),
            ("READS_BACK_DIFFERENTLY", READS_BACK_DIFFERENTLY),
        ] {
            assert_eq!(
                code.matches(words).count(),
                1,
                "{name} is written once, and a call writes it by the constant"
            );
        }

        // Each failure of a command the scheduler ran is written by one of the functions, and the
        // refusal puts those words first.
        let calls = section("platform");
        assert_eq!(
            refusals_in(calls),
            Ok(4),
            "the calls that refuse a command the scheduler ran"
        );

        // The failure to run the task, and the launch that finds the task differing.
        let run = calls
            .split("pub fn run(definition")
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .expect("the call that runs the task");
        assert!(run.contains("did_not_run(&definition.name)"), "{run}");
        assert!(
            section("launching").contains("task_differs("),
            "a launch that finds the task differing says so with the shared words"
        );
    }

    /// The device rule knows a refusal by the exact words of its marker, so the value of the
    /// function that writes them reaches the refusal as it is. A call that changes it, here by
    /// lower-casing or upper-casing the words, writes words the rule no longer knows.
    #[test]
    fn a_refusal_whose_shared_words_are_changed_after_the_call_is_not_the_shared_words() {
        let code = code_without_comments();
        let calls = section_of(&code, "platform");
        assert_eq!(refusals_in(calls), Ok(4), "the calls as they are");
        for (call, changed) in [
            ("&did_not_register(&definition.name)", ".to_lowercase()"),
            ("&did_not_remove(&definition.name)", ".to_uppercase()"),
        ] {
            let mutated = calls.replacen(call, &format!("{call}{changed}"), 1);
            assert_ne!(
                mutated, calls,
                "{call} is a call in the code of the platform"
            );
            assert!(
                refusals_in(&mutated).is_err(),
                "a refusal written with {call}{changed} is not written with the shared words"
            );
        }
    }

    /// KR-REQ-07.58: a process the kernel does not establish is read by what this account can read
    /// of it. A reading that failed for another reason than the process being another account's
    /// (a clock stepped back past the allowance leaves every creation time out of range) must not
    /// let a worker of this account in another session through; a number this account cannot open,
    /// or one that is another account's, is no work of this environment.
    #[test]
    fn a_process_the_kernel_does_not_establish_counts_when_this_account_can_read_it() {
        let (elsewhere, unread) = work_elsewhere(
            &[
                seen(20, not_established(), Some((3, true))),
                seen(21, not_established(), Some((3, false))),
                seen(22, not_established(), None),
                seen(23, not_established(), Some((2, true))),
            ],
            2,
        );
        assert_eq!(
            elsewhere,
            vec!["20 in session 3".to_owned()],
            "only the process of this account, in another session, counts"
        );
        assert!(
            unread.is_empty(),
            "a number this account cannot open is not work: {unread:?}"
        );
    }

    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
    use std::time::{Duration, Instant};

    fn recorded_at(pid: u64, start: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(pid, ProcessStartSource::WindowsProcessCreationTime, start)
    }

    fn recorded(pid: u64) -> ProcessStartIdentity {
        recorded_at(pid, 1)
    }

    /// One reading of a process: `None` where it has ended, and otherwise its state and, where it
    /// could be read, its login session and whether it is this account's.
    type Reading = Option<(ProcessState, Option<(u32, bool)>)>;

    /// What a settling did: its verdict, each reading it made (the process number and start it
    /// read, and the time since the settling began that the reading began at) and each time it
    /// waited, with how long it was told to wait.
    struct Trace {
        settled: Settled,
        reads: Vec<(u64, u64, Duration)>,
        pauses: Vec<Duration>,
    }

    /// Settles `left` in session 2 with a reader that gives the identity it is asked about the
    /// answer `answer` names for it (the identity, and how many readings of it came before), and a
    /// clock that each reading moves on by `cost` and each pause by the time it was told to wait,
    /// so that no case waits or reads the real clock.
    fn settling(
        left: &[ProcessStartIdentity],
        cost: Duration,
        mut answer: impl FnMut(&ProcessStartIdentity, usize) -> Reading,
    ) -> Trace {
        let start = Instant::now();
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let reads = std::cell::RefCell::new(Vec::new());
        let pauses = std::cell::RefCell::new(Vec::new());
        let settled = settle_unread(
            left,
            2,
            |identity| {
                let (pid, from) = (identity.pid.get(), identity.start_value.get());
                let earlier = reads
                    .borrow()
                    .iter()
                    .filter(|(number, began, _)| (*number, *began) == (pid, from))
                    .count();
                reads.borrow_mut().push((pid, from, elapsed.get()));
                elapsed.set(elapsed.get() + cost);
                answer(identity, earlier)
                    .map(|(state, facts)| seen(recorded_pid(identity), state, facts))
            },
            |wait| {
                pauses.borrow_mut().push(wait);
                elapsed.set(elapsed.get() + wait);
            },
            || start + elapsed.get(),
        );
        Trace {
            settled,
            reads: reads.into_inner(),
            pauses: pauses.into_inner(),
        }
    }

    /// The settling of one process, number 10, that gives `answers` to its first readings and
    /// `last` to every reading after those, with readings that take no time.
    fn single(answers: &[Reading], last: Reading) -> Trace {
        settling(&[recorded(10)], Duration::ZERO, |_, earlier| {
            answers
                .get(earlier)
                .cloned()
                .unwrap_or_else(|| last.clone())
        })
    }

    /// Each reading of a settling as the process number it read and the time it began at.
    fn reads_at(run: &Trace) -> Vec<(u64, Duration)> {
        run.reads.iter().map(|(pid, _, at)| (*pid, *at)).collect()
    }

    /// KR-REQ-07.58: a worker that is ending is unreadable for a few milliseconds before the
    /// kernel reports it gone, and a daemon that starts then does not refuse for it. A process
    /// that is running and unreadable is read again, and one that has ended by then is not work.
    #[test]
    fn a_process_that_ends_while_it_is_unreadable_is_not_work() {
        let run = single(&[Some((ProcessState::Running, None)), None], None);
        let Settled {
            elsewhere,
            unread,
            decided,
        } = &run.settled;
        assert!(elsewhere.is_empty(), "{elsewhere:?}");
        assert!(
            unread.is_empty(),
            "a process that ended is not work: {unread:?}"
        );
        assert_eq!(
            (run.reads.len(), run.pauses.len()),
            (2, 1),
            "it was read again once, after one pause"
        );
        assert!(
            decided.len() == 1
                && decided[0].contains("process 10")
                && decided[0].contains("2 times")
                && decided[0].contains("ended"),
            "the second reading that decided it is said once: {decided:?}"
        );
    }

    /// KR-REQ-07.58: a process that stays running and unreadable is still refused, after the
    /// readings are used up, and not before: the daemon takes none of what it cannot place.
    #[test]
    fn a_process_that_stays_unreadable_is_refused_after_its_last_reading() {
        let run = single(&[], Some((ProcessState::Running, None)));
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert_eq!(run.settled.unread, vec!["10".to_owned()]);
        assert_eq!(
            (run.reads.len(), run.pauses.len()),
            (41, 40),
            "one reading and then each of the readings again, a pause before each"
        );
        // The pauses are 40 of 50 ms, which are the at most two seconds that the daemon waits
        // besides the first pass and the one reading that began before the bound. The clock here
        // stands still while a reading is made, so all 41 readings are made; a real clock moves
        // during each reading and reaches the bound at 40 readings or fewer.
        assert!(
            run.pauses
                .iter()
                .all(|wait| *wait == Duration::from_millis(50)),
            "{:?}",
            run.pauses
        );
        assert_eq!(run.pauses.iter().sum::<Duration>(), Duration::from_secs(2));
        assert!(
            run.settled.decided.len() == 1 && run.settled.decided[0].contains("41 times"),
            "the refusal after the readings is said once, with their number: {:?}",
            run.settled.decided
        );
    }

    /// KR-REQ-07.58: a process that is unreadable at first and can be read on a later reading is
    /// judged by its session, so work that runs in another session is refused, and work in this
    /// daemon's own session is not.
    #[test]
    fn a_process_that_becomes_readable_is_judged_by_its_session() {
        let there = single(
            &[
                Some((ProcessState::Running, None)),
                Some((ProcessState::Running, Some((3, true)))),
            ],
            None,
        );
        assert_eq!(there.settled.elsewhere, vec!["10 in session 3".to_owned()]);
        assert!(
            there.settled.unread.is_empty(),
            "{:?}",
            there.settled.unread
        );

        let here = single(
            &[
                Some((ProcessState::Running, None)),
                Some((ProcessState::Running, Some((2, true)))),
            ],
            None,
        );
        assert!(here.settled.elsewhere.is_empty());
        assert!(here.settled.unread.is_empty());
        assert_eq!(
            here.reads.len(),
            2,
            "a process in this session is not read again"
        );
    }

    /// KR-REQ-07.58: a process stops counting only when the kernel says that it ended or its
    /// session is read. One that read as running, and then cannot be established or read, is
    /// still unresolved, and is refused after the last reading as a process that stays running
    /// and unreadable is; one whose session is then read is judged by it.
    #[test]
    fn a_process_that_read_as_running_is_not_let_go_when_it_is_no_longer_established() {
        let run = single(
            &[Some((ProcessState::Running, None))],
            Some((not_established(), None)),
        );
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert_eq!(run.settled.unread, vec!["10".to_owned()]);
        assert_eq!(
            run.reads.len(),
            41,
            "it was read until the readings ran out"
        );

        let read = single(
            &[Some((ProcessState::Running, None))],
            Some((not_established(), Some((3, true)))),
        );
        assert_eq!(read.settled.elsewhere, vec!["10 in session 3".to_owned()]);
        assert!(read.settled.unread.is_empty(), "{:?}", read.settled.unread);
    }

    /// KR-REQ-07.58: the readings are bounded by the clock as well as by their number. Each pause
    /// is cut to the time left, and no later reading begins after the bound, so that slow
    /// readings, or many processes, cannot hold the start for longer than the first pass, or the
    /// bound and one reading, whichever is longer; what was not resolved is refused.
    #[test]
    fn slow_readings_end_at_the_bound_with_the_process_unresolved() {
        let run = settling(&[recorded(10)], Duration::from_millis(700), |_, _| {
            Some((ProcessState::Running, None))
        });
        assert_eq!(run.settled.unread, vec!["10".to_owned()]);
        assert_eq!(
            run.reads.iter().map(|(_, _, at)| *at).collect::<Vec<_>>(),
            [0, 750, 1500].map(Duration::from_millis),
            "a reading begins before the bound and the next would begin after it"
        );
        assert!(run.reads.iter().all(|(_, _, at)| *at < UNREAD_BOUND));
        assert_eq!(run.pauses, vec![Duration::from_millis(50); 2]);

        let late = settling(&[recorded(10)], Duration::from_millis(1990), |_, _| {
            Some((ProcessState::Running, None))
        });
        assert_eq!(late.settled.unread, vec!["10".to_owned()]);
        assert_eq!(
            late.pauses,
            vec![Duration::from_millis(10)],
            "the pause is cut to the time that is left"
        );
        assert_eq!(
            late.reads.iter().map(|(_, _, at)| *at).collect::<Vec<_>>(),
            [0, 2000].map(Duration::from_millis),
            "the pause ends at the bound, the reading after it is the last, and none begins later"
        );
    }

    /// KR-REQ-07.58: a reading that would begin after the bound is not begun in the middle of a
    /// pass either: the processes that the pass did not reach stay unresolved and are refused,
    /// and the one that the kernel reports ended is the only one let go.
    #[test]
    fn a_reading_that_would_begin_after_the_bound_is_not_begun_and_its_process_stays_refused() {
        // Each reading takes 700 ms. The two processes are read at 0 and 700 ms, the pass after
        // one pause begins at 1450 ms, and its first reading ends at 2150 ms, after the bound.
        let run = settling(
            &[recorded(10), recorded(11)],
            Duration::from_millis(700),
            |_, _| Some((ProcessState::Running, None)),
        );
        assert_eq!(
            reads_at(&run),
            [(10, 0), (11, 700), (10, 1450)].map(|(pid, ms)| (pid, Duration::from_millis(ms))),
            "the second process is not read in the pass that crossed the bound"
        );
        assert_eq!(run.pauses, vec![Duration::from_millis(50)]);
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert_eq!(
            run.settled.unread,
            vec!["10".to_owned(), "11".to_owned()],
            "the process that was not reached is refused with the one that was"
        );

        let ended = settling(
            &[recorded(10), recorded(11)],
            Duration::from_millis(700),
            |identity, earlier| match (identity.pid.get(), earlier) {
                (10, 1..) => None,
                _ => Some((ProcessState::Running, None)),
            },
        );
        assert_eq!(
            reads_at(&ended),
            reads_at(&run),
            "the process that ended is the last that is read"
        );
        assert_eq!(
            ended.settled.unread,
            vec!["11".to_owned()],
            "only the process that the kernel reported ended is let go"
        );

        // With three processes and readings of 500 ms, the second pass begins at 1550 ms and its
        // first reading ends at 2050 ms: the second process is the one that would begin after the
        // bound, and the third, which the pass never reached, is refused with it.
        let three = settling(
            &[recorded(10), recorded(11), recorded(12)],
            Duration::from_millis(500),
            |_, _| Some((ProcessState::Running, None)),
        );
        assert_eq!(
            reads_at(&three),
            [(10, 0), (11, 500), (12, 1000), (10, 1550)]
                .map(|(pid, ms)| (pid, Duration::from_millis(ms))),
            "neither 11 nor 12 is read in the pass whose first reading crossed the bound"
        );
        assert_eq!(three.pauses, vec![Duration::from_millis(50)]);
        assert_eq!(
            three.settled.unread,
            vec!["10".to_owned(), "11".to_owned(), "12".to_owned()],
            "every process the pass did not reach is refused"
        );
        assert!(
            three.settled.decided.len() == 1
                && three.settled.decided[0].contains("process 10")
                && three.settled.decided[0].contains("read 2 times"),
            "only the process that was read twice is said, once, with its number of readings: {:?}",
            three.settled.decided
        );
    }

    /// KR-REQ-07.58: the first pass is not bounded: it reads every recorded process once, however
    /// long that takes, so that no process is left unread for the time the pass took. When the
    /// pass alone takes the bound or more, no process is read again, none is waited for, and
    /// each that read as running is refused.
    #[test]
    fn a_first_pass_that_outlasts_the_bound_reads_every_process_once_and_none_again() {
        let run = settling(
            &[recorded(10), recorded(11), recorded(12)],
            Duration::from_millis(1100),
            |_, _| Some((ProcessState::Running, None)),
        );
        assert_eq!(
            reads_at(&run),
            [(10, 0), (11, 1100), (12, 2200)].map(|(pid, ms)| (pid, Duration::from_millis(ms))),
            "the third process is read in the first pass, after the bound, and none is read again"
        );
        assert!(run.pauses.is_empty(), "{:?}", run.pauses);
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert_eq!(
            run.settled.unread,
            vec!["10".to_owned(), "11".to_owned(), "12".to_owned()],
            "each process that read as running and could not be read is refused"
        );
        assert!(run.settled.decided.is_empty(), "{:?}", run.settled.decided);
    }

    /// KR-REQ-07.58: a process that the kernel does not establish and whose session cannot be
    /// read is not work at its first reading, as `work_elsewhere` judges it: it is not read
    /// again, there is no pause for it, and it is not refused.
    #[test]
    fn a_process_that_is_not_established_at_its_first_reading_is_not_work() {
        let run = single(&[Some((not_established(), None))], None);
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert!(run.settled.unread.is_empty(), "{:?}", run.settled.unread);
        assert_eq!((run.reads.len(), run.pauses.len()), (1, 0));
        assert!(run.settled.decided.is_empty(), "{:?}", run.settled.decided);
    }

    /// KR-REQ-07.58: a process that had ended at its first reading is not work, is not read
    /// again, and is not said in the daemon's log, which says what a later reading decided.
    #[test]
    fn a_process_that_ended_at_its_first_reading_is_not_work_and_is_not_logged() {
        let run = single(&[None], None);
        assert!(
            run.settled.elsewhere.is_empty(),
            "{:?}",
            run.settled.elsewhere
        );
        assert!(run.settled.unread.is_empty(), "{:?}", run.settled.unread);
        assert_eq!((run.reads.len(), run.pauses.len()), (1, 0));
        assert!(run.settled.decided.is_empty(), "{:?}", run.settled.decided);
    }

    /// KR-REQ-07.58: a later reading is made of the processes that are unresolved and of no
    /// others, whatever else is recorded under the same number.
    #[test]
    fn only_the_processes_that_are_unresolved_are_read_again() {
        let run = settling(
            &[recorded_at(10, 1), recorded_at(10, 2), recorded_at(11, 1)],
            Duration::ZERO,
            |identity, earlier| match (identity.pid.get(), identity.start_value.get(), earlier) {
                (10, 1, 0) => Some((ProcessState::Running, None)),
                (10, 1, _) => None,
                (10, 2, _) => Some((ProcessState::Running, Some((2, true)))),
                (11, 1, 0 | 1) => Some((ProcessState::Running, None)),
                _ => Some((ProcessState::Running, Some((2, true)))),
            },
        );
        assert!(run.settled.elsewhere.is_empty());
        assert!(run.settled.unread.is_empty(), "{:?}", run.settled.unread);
        assert_eq!(
            run.reads
                .iter()
                .map(|(pid, start, _)| (*pid, *start))
                .collect::<Vec<_>>(),
            vec![(10, 1), (10, 2), (11, 1), (10, 1), (11, 1), (11, 1)],
            "the number that has a successor under it is read once, and an unresolved one until it is"
        );
        assert_eq!(run.settled.decided.len(), 2, "{:?}", run.settled.decided);
    }

    /// KR-REQ-07.58: work readable in another session is refused at once, with no pause, and a
    /// process that is unreadable beside it is not waited for.
    #[test]
    fn work_in_another_session_is_refused_without_waiting_for_what_is_unreadable() {
        let run = settling(
            &[recorded(10), recorded(11)],
            Duration::ZERO,
            |identity, _| {
                Some(match identity.pid.get() {
                    10 => (ProcessState::Running, Some((3, true))),
                    _ => (ProcessState::Running, None),
                })
            },
        );
        assert_eq!(run.settled.elsewhere, vec!["10 in session 3".to_owned()]);
        assert_eq!(run.settled.unread, vec!["11".to_owned()]);
        assert!(run.pauses.is_empty(), "{:?}", run.pauses);
        assert!(run.settled.decided.is_empty(), "{:?}", run.settled.decided);
    }

    /// KR-REQ-07.69: the setup step registers a task that logs on as the user in a session where
    /// the user is signed in, runs only when it is asked, runs its instances in parallel at normal
    /// priority with no time limit, and starts this installation's starter in the environment's
    /// state directory with the two roots.
    #[test]
    fn the_setup_step_registers_an_interactive_logon_that_runs_only_when_asked() {
        let host = TempHost::create();
        let environment = host.environment();
        let definition = TaskDefinition::for_setup(USER, &environment, &starter(&host));
        assert_eq!(definition.logon, LogonType::InteractiveToken);
        assert_eq!(definition.name, task_name(environment.environment_id()));
        let xml = definition.xml();
        for expected in [
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<Triggers />",
            "<MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<Priority>5</Priority>",
            &format!("<UserId>{USER}</UserId>"),
        ] {
            assert!(
                xml.contains(expected),
                "the definition says {expected}: {xml}"
            );
        }
        let read = RegisteredTask::parse(&xml);
        assert_eq!(
            read.description,
            format!("KalaReach environment {}", environment.environment_id())
        );
        assert!(same_path(&read.command, &starter(&host)));
        assert!(same_path(&read.working_directory, environment.state_dir()));
        assert!(
            read.arguments.starts_with("--starter --runtime-dir "),
            "the starter is told it is one, and the roots: {}",
            read.arguments
        );
        assert!(
            read.arguments
                .contains(&environment.runtime_root().display().to_string())
        );
        assert!(
            read.arguments
                .contains(&environment.state_root().display().to_string())
        );
        assert!(!read.triggered);
        assert_eq!(read.actions, 1);
    }

    /// A command the Task Scheduler answers late is waited for.
    ///
    /// The Task Scheduler answers slowly on a machine busy starting processes, and a start that
    /// gave a question up after the ten seconds a service manager is given would fail for it. The
    /// command here is `ping`, which answers once its twelve echoes, eleven seconds, are done.
    #[cfg(windows)]
    #[test]
    fn a_task_scheduler_command_that_answers_late_is_waited_for() {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let ping = std::path::Path::new(&root)
            .join("System32")
            .join("ping.exe");
        let output = platform::scheduler_within(&ping, &["-n", "12", "127.0.0.1"])
            .expect("a command that answers after eleven seconds is waited for");
        assert!(output.status.success(), "it answered: {:?}", output.status);
    }

    /// A test host, which has nobody signed in, registers the same definition with the other logon.
    #[test]
    fn a_host_nobody_is_signed_in_to_registers_the_same_task_without_a_session() {
        let host = TempHost::create();
        let environment = host.environment();
        let setup = TaskDefinition::for_setup(USER, &environment, &starter(&host));
        let session_less = TaskDefinition::new(USER, &environment, &starter(&host), LogonType::S4U);
        assert!(session_less.xml().contains("<LogonType>S4U</LogonType>"));
        assert_eq!(
            session_less.xml().replace(
                "<LogonType>S4U</LogonType>",
                "<LogonType>InteractiveToken</LogonType>"
            ),
            setup.xml(),
            "only the logon differs"
        );
    }

    /// A task reads back as the definition it was registered from: this environment's own, and
    /// exactly the one this build registers.
    #[test]
    fn a_task_reads_back_as_the_definition_it_was_registered_from() {
        let host = TempHost::create();
        let definition = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let read = RegisteredTask::parse(&definition.xml());
        assert_eq!(read.whose(&definition, |_| None), None);
        assert_eq!(read.differences(&definition), Vec::<Difference>::new());
        assert_eq!(read.logon, Some(LogonType::InteractiveToken));
    }

    /// The Task Scheduler's export adds elements, leaves a default out, reorders what it keeps and
    /// may name the account rather than give its identifier; the task still reads back as this
    /// environment's own and as the one registered.
    #[test]
    fn an_export_is_read_whatever_the_task_scheduler_adds_or_leaves_out() {
        let host = TempHost::create();
        let definition =
            TaskDefinition::new(USER, &host.environment(), &starter(&host), LogonType::S4U);
        let exported = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
             <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
             \x20 <RegistrationInfo>\r\n    <Date>2026-09-25T12:00:00</Date>\r\n    <Author>HOST\\me</Author>\r\n\
             \x20   <Description>{description}</Description>\r\n    <URI>\\{name}</URI>\r\n  </RegistrationInfo>\r\n\
             \x20 <Principals>\r\n    <Principal id=\"Author\">\r\n      <UserId>HOST\\me</UserId>\r\n\
             \x20     <LogonType>S4U</LogonType>\r\n    </Principal>\r\n  </Principals>\r\n\
             \x20 <Settings>\r\n    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\r\n\
             \x20   <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
             \x20   <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
             \x20   <Priority>5</Priority>\r\n    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
             \x20   <IdleSettings>\r\n      <StopOnIdleEnd>false</StopOnIdleEnd>\r\n    </IdleSettings>\r\n  </Settings>\r\n\
             \x20 <Triggers />\r\n\
             \x20 <Actions Context=\"Author\">\r\n    <Exec>\r\n      <Command>{command}</Command>\r\n\
             \x20     <Arguments>{arguments}</Arguments>\r\n      <WorkingDirectory>{directory}</WorkingDirectory>\r\n\
             \x20   </Exec>\r\n  </Actions>\r\n</Task>\r\n",
            description = definition.description(),
            name = definition.name,
            command = escape(&definition.starter.display().to_string().to_uppercase()),
            arguments = escape(&definition.arguments),
            directory = escape(&definition.working_directory.display().to_string()),
        );
        let read = RegisteredTask::parse(&exported);
        let resolve = |name: &str| (name == "HOST\\me").then(|| USER.to_owned());
        assert!(
            read.whose(&definition, resolve).is_none(),
            "the named account is this user"
        );
        assert!(
            read.whose(&definition, |_| None).is_some(),
            "an account nothing resolves is not"
        );
        assert_eq!(
            read.differences(&definition),
            Vec::<Difference>::new(),
            "a default left out and a path in another case are no difference"
        );
    }

    /// A task is this environment's only with this user's account and this environment's full
    /// identity: another account's, or another environment's whose identity shares the prefix,
    /// is someone else's.
    #[test]
    fn a_task_is_this_environments_only_with_its_account_and_its_identity() {
        let host = TempHost::create();
        let ours = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let theirs_account = TaskDefinition {
            user: "S-1-5-21-1000-2000-3000-1002".to_owned(),
            ..ours.clone()
        };
        let theirs_environment = TaskDefinition {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            ..ours.clone()
        };
        for other in [theirs_account, theirs_environment] {
            let read = RegisteredTask::parse(&other.xml());
            assert!(
                read.whose(&ours, |_| None).is_some(),
                "{other:?} is not ours"
            );
        }
    }

    /// Every way a registered task can differ from the one this build registers is named: its
    /// program, what it gives it, the directory, a second action, a trigger, a logon other than the
    /// one expected, a privilege above the least, and each setting a run of the starter depends on:
    /// batteries, idleness, a network, being run when asked, parallel runs, the time limit, the
    /// priority and being enabled. A battery setting left out is the Task Scheduler's default,
    /// which is not this build's.
    #[test]
    fn every_way_a_task_can_differ_from_this_builds_is_named() {
        let host = TempHost::create();
        let definition = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let xml = definition.xml();
        let changed = |from: &str, to: &str| {
            assert!(xml.contains(from), "the definition has {from}");
            RegisteredTask::parse(&xml.replace(from, to)).differences(&definition)
        };
        let program = escape(&definition.starter.display().to_string());
        let cases = [
            changed(&program, "C:\\elsewhere\\kr-controller.exe"),
            changed("--starter", "--other"),
            changed(
                &format!(
                    "<WorkingDirectory>{}",
                    escape(&definition.working_directory.display().to_string())
                ),
                "<WorkingDirectory>C:\\elsewhere",
            ),
            changed("</Exec>", "</Exec><Exec><Command>cmd.exe</Command></Exec>"),
            changed(
                "<Triggers />",
                "<Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>",
            ),
            changed(
                "<LogonType>InteractiveToken</LogonType>",
                "<LogonType>Password</LogonType>",
            ),
            changed(
                "<LogonType>InteractiveToken</LogonType>",
                "<LogonType>S4U</LogonType>",
            ),
            changed(
                "<RunLevel>LeastPrivilege</RunLevel>",
                "<RunLevel>HighestAvailable</RunLevel>",
            ),
            changed(
                "<DisallowStartIfOnBatteries>false",
                "<DisallowStartIfOnBatteries>true",
            ),
            changed(
                "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
                "",
            ),
            changed(
                "<StopIfGoingOnBatteries>false",
                "<StopIfGoingOnBatteries>true",
            ),
            changed("<RunOnlyIfIdle>false", "<RunOnlyIfIdle>true"),
            changed("<StopOnIdleEnd>false", "<StopOnIdleEnd>true"),
            changed(
                "<RunOnlyIfNetworkAvailable>false",
                "<RunOnlyIfNetworkAvailable>true",
            ),
            changed("<AllowStartOnDemand>true", "<AllowStartOnDemand>false"),
            changed(
                "<MultipleInstancesPolicy>Parallel",
                "<MultipleInstancesPolicy>IgnoreNew",
            ),
            changed("<ExecutionTimeLimit>PT0S", "<ExecutionTimeLimit>PT72H"),
            changed("<Priority>5", "<Priority>7"),
            changed("<Enabled>true", "<Enabled>false"),
        ];
        for (index, differences) in cases.iter().enumerate() {
            assert_eq!(
                differences.len(),
                1,
                "case {index} is one difference: {differences:?}"
            );
        }
    }

    /// The daemon hands a launch only to this installation's starter, running as its own account
    /// in its own login session: a starter the Task Scheduler ran in another session of the user,
    /// another program, or another account is refused, and nothing is created.
    #[test]
    fn a_launch_is_refused_to_a_starter_in_another_session_or_of_another_program_or_account() {
        let host = TempHost::create();
        let ours = starter(&host);
        fn reaching(image: &Path, same_user: bool, session: u32) -> Reaching<'_> {
            Reaching {
                pid: 4242,
                image,
                same_user,
                session,
            }
        }
        assert_eq!(starter_refusal(&reaching(&ours, true, 2), &ours, 2), None);
        let elsewhere = starter_refusal(&reaching(&ours, true, 3), &ours, 2)
            .expect("a starter in another session is refused");
        assert!(
            elsewhere.contains("login session 3, not this daemon's 2"),
            "{elsewhere}"
        );
        assert!(
            starter_refusal(&reaching(&ours, false, 2), &ours, 2)
                .expect("another account's process is refused")
                .contains("as another account")
        );
        let other = host.root().join("other.exe");
        assert!(
            starter_refusal(&reaching(&other, true, 2), &ours, 2)
                .expect("another program is refused")
                .contains("not this installation's starter")
        );
    }

    /// A change the Task Scheduler was asked for and whose end was not seen may have been made, so
    /// it is not said to have changed nothing. A change it refused, one whose command never
    /// started, and every look at a task, changed nothing.
    #[test]
    fn only_a_change_whose_end_was_not_seen_may_have_changed_the_task() {
        let failed = |asked, outcome| TaskError::Scheduler {
            asked,
            outcome,
            detail: String::new(),
        };
        for asked in [Asked::Register, Asked::Remove] {
            assert!(
                !failed(asked, Outcome::Unseen).changed_nothing(),
                "{asked:?}"
            );
            for outcome in [
                Outcome::NotStarted,
                Outcome::Ended(Some(1)),
                Outcome::Ended(None),
            ] {
                assert!(
                    failed(asked, outcome).changed_nothing(),
                    "{asked:?} {outcome:?}"
                );
            }
        }
        for asked in [Asked::Query, Asked::List] {
            assert!(
                failed(asked, Outcome::Unseen).changed_nothing(),
                "{asked:?}"
            );
        }
    }

    /// A change that reads back as asked is the change. One that reads back otherwise, or that
    /// cannot be read back at all, is undone as far as it can be, and the refusal says what was
    /// found and whether the undoing worked, which is whether anything is left changed.
    #[test]
    fn a_change_not_read_back_as_asked_is_undone_and_says_whether_it_was() {
        let host = TempHost::create();
        let definition = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let name = definition.name.as_str();
        assert_eq!(
            settle(
                name,
                TaskChange::Registered,
                Ok(Standing::Owned(Vec::new())),
                |_| panic!("a change read back as asked is not undone"),
            ),
            Ok(TaskChange::Registered)
        );
        let mut undone = Vec::new();
        let unread = settle(
            name,
            TaskChange::Registered,
            Err(TaskError::Scheduler {
                asked: Asked::Query,
                outcome: Outcome::Unseen,
                detail: "the query timed out".to_owned(),
            }),
            |change| {
                undone.push(change.clone());
                Ok(())
            },
        )
        .expect_err("a task that cannot be read back is not known to be as asked");
        assert_eq!(undone, [TaskChange::Registered], "so the change is undone");
        assert!(matches!(
            &unread,
            TaskError::ReadBack {
                found: ReadBack::Unread(_),
                undone: true,
                ..
            }
        ));
        assert!(unread.changed_nothing());
        let prior = TaskChange::Repaired {
            prior: definition.xml(),
        };
        let differs = settle(
            name,
            prior,
            Ok(Standing::Owned(vec![Difference::Disabled])),
            |_| Err(TaskError::Locked("held".to_owned())),
        )
        .expect_err("a task that reads back otherwise is refused");
        assert!(matches!(
            &differs,
            TaskError::ReadBack {
                found: ReadBack::Differs(_),
                undone: false,
                ..
            }
        ));
        assert!(
            !differs.changed_nothing(),
            "a change that could not be undone is left changed"
        );
        assert!(differs.to_string().contains("the change was not undone"));
        assert!(matches!(
            settle(name, TaskChange::Registered, Ok(Standing::Absent), |_| Ok(
                ()
            )),
            Err(TaskError::ReadBack {
                found: ReadBack::Gone,
                undone: true,
                ..
            })
        ));
    }

    /// A relative command is never taken for this installation's program, even where it would
    /// resolve to it from this process's own directory: the Task Scheduler does not run anything
    /// there. An absolute alias of the same file is the same place.
    #[test]
    fn a_relative_command_is_not_taken_for_this_installations_program() {
        let directory = std::env::current_dir().expect("this test's directory");
        let manifest = directory.join("Cargo.toml");
        assert!(manifest.is_file(), "the test runs in its crate's directory");
        assert!(!same_path("Cargo.toml", &manifest));
        let alias = directory.join("src").join("..").join("Cargo.toml");
        assert!(same_path(&alias.display().to_string(), &manifest));
    }

    /// A path resolved on Windows is named without its verbatim prefix, a network path as a
    /// network path; anything else is left as it is.
    #[test]
    fn a_resolved_path_is_named_without_its_verbatim_prefix() {
        for (resolved, named) in [
            (
                r"\\?\C:\Users\me\kr\kr-controller.exe",
                r"C:\Users\me\kr\kr-controller.exe",
            ),
            (
                r"\\?\UNC\server\share\kr-controller.exe",
                r"\\server\share\kr-controller.exe",
            ),
            (r"C:\kr\kr-controller.exe", r"C:\kr\kr-controller.exe"),
            (
                r"\\?\Volume{0}\kr-controller.exe",
                r"\\?\Volume{0}\kr-controller.exe",
            ),
        ] {
            assert_eq!(
                without_verbatim_prefix(PathBuf::from(resolved)),
                PathBuf::from(named)
            );
        }
        assert!(same_path(
            r"\\?\C:\Users\Me\kr\kr-controller.exe",
            Path::new(r"c:/users/me/kr/kr-controller.exe")
        ));
    }

    /// Markup characters in a path survive being written into the definition and read back.
    #[test]
    fn a_path_with_markup_characters_survives_the_definition() {
        let host = TempHost::create();
        let odd = host.root().join("R&D <'tools'>").join("kr-controller.exe");
        let definition = TaskDefinition::for_setup(USER, &host.environment(), &odd);
        let read = RegisteredTask::parse(&definition.xml());
        assert_eq!(read.command, odd.display().to_string());
        assert_eq!(read.differences(&definition), Vec::<Difference>::new());
    }

    /// The last result is read from the verbose list's seventh field in whatever language the
    /// machine's words are in, quoted and with commas inside a field, and as the Task Scheduler's
    /// two running states or a code.
    #[test]
    fn the_last_result_is_read_from_the_verbose_list_in_any_language() {
        let line = |result: &str, when: &str| {
            format!(
                "\"HOST\",\"\\KalaReach-1d6e814d\",\"N/A\",\"Bereit\",\"Nur interaktiv\",\"{when}\",\
                 \"{result}\",\"N/A\",\"C:\\kr\\kr-controller.exe --starter --runtime-dir \"\"C:\\r\"\"\",\
                 \"C:\\s\",\"KalaReach environment 1d6e814d\"\r\n"
            )
        };
        assert_eq!(
            last_result_in(&line("0", "9/25/2026 10:47:32 AM")),
            Some(LastResult::Ended(0))
        );
        assert_eq!(
            last_result_in(&line("267011", "Freitag, 25. September 2026, 10:47:32")),
            Some(LastResult::NotRun),
            "a comma inside a quoted field is the field's"
        );
        assert_eq!(
            last_result_in(&line("267009", "N/A")),
            Some(LastResult::Running)
        );
        assert_eq!(
            last_result_in(&line("-2147020576", "N/A")),
            Some(LastResult::Ended(0x8007_10e0)),
            "a failure code is written as a signed number"
        );
        assert_eq!(
            last_result_in(&line("0x800710E0", "N/A")),
            Some(LastResult::Ended(0x8007_10e0))
        );
        assert_eq!(last_result_in(&line("Bereit", "N/A")), None, "not a number");
        assert_eq!(
            last_result_in("\"HOST\",\"\\KalaReach-1d6e814d\""),
            None,
            "too short"
        );
    }

    /// A task that is not this environment's says why: another account's, or this account's for
    /// another environment; one of this environment's own says nothing.
    #[test]
    fn a_task_that_is_not_the_environments_says_whose_it_is_not() {
        let host = TempHost::create();
        let ours = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let read = |definition: &TaskDefinition| RegisteredTask::parse(&definition.xml());
        assert_eq!(read(&ours).whose(&ours, |_| None), None);
        let account = TaskDefinition {
            user: "S-1-5-21-1000-2000-3000-1002".to_owned(),
            ..ours.clone()
        };
        assert!(matches!(
            read(&account).whose(&ours, |_| None),
            Some(ForeignReason::Account { .. })
        ));
        let environment = TaskDefinition {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            ..ours.clone()
        };
        assert!(matches!(
            read(&environment).whose(&ours, |_| None),
            Some(ForeignReason::Environment { .. })
        ));
    }

    /// Each difference is written for the daemon's own record as it always was: what was read and
    /// what was expected.
    #[test]
    fn a_difference_is_written_with_what_was_read_for_the_daemons_record() {
        let host = TempHost::create();
        let definition = TaskDefinition::for_setup(USER, &host.environment(), &starter(&host));
        let differences = RegisteredTask::parse(
            &definition
                .xml()
                .replace("<Priority>5", "<Priority>7")
                .replace("<LogonType>InteractiveToken", "<LogonType>S4U"),
        )
        .differences(&definition);
        let written: Vec<String> = differences.iter().map(ToString::to_string).collect();
        assert_eq!(
            written,
            [
                "it logs on as S4U, not InteractiveToken",
                "it runs at priority \"7\", not the normal 5"
            ]
        );
    }

    /// What the Task Scheduler prints is read whether it wrote UTF-16 or UTF-8.
    #[test]
    fn the_task_schedulers_output_is_read_in_either_encoding() {
        let text = "<Task><Description>é</Description></Task>";
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_output(&utf16), text);
        let bare: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_output(&bare), text);
        assert_eq!(decode_output(text.as_bytes()), text);
        let mut marked = vec![0xef, 0xbb, 0xbf];
        marked.extend(text.as_bytes());
        assert_eq!(decode_output(&marked), text);
    }

    /// Registering, reading back, removing and running a real task, on a Windows host.
    #[cfg(windows)]
    mod windows {
        use super::*;

        /// Removes the task a test registered, however the test ends.
        struct Registered(TaskDefinition);

        impl Drop for Registered {
            fn drop(&mut self) {
                let _ = remove(&self.0);
            }
        }

        /// The logon a test host can register: the interactive one needs a session where the
        /// user is signed in, which session 0 is not.
        fn logon() -> LogonType {
            if kr_ipc::starter::current_session().expect("this session") == 0 {
                LogonType::S4U
            } else {
                LogonType::InteractiveToken
            }
        }

        fn definition(host: &TempHost, starter: &Path) -> TaskDefinition {
            TaskDefinition::new(
                kr_ipc::starter::current_user_sid().expect("this account"),
                &host.environment(),
                starter,
                logon(),
            )
        }

        /// A program that ends at once whatever it is given, standing in for the starter where a
        /// test only registers, reads and runs the task.
        fn harmless() -> PathBuf {
            PathBuf::from(std::env::var_os("SystemRoot").expect("the system directory"))
                .join("System32")
                .join("whoami.exe")
        }

        /// A task registered for an environment is that environment's own and exactly as
        /// registered; registering it again changes nothing; removing it leaves nothing, and a
        /// second removal finds nothing.
        #[test]
        fn a_registered_task_is_the_environments_own_and_as_registered() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            assert_eq!(standing(&definition).expect("asked"), Standing::Absent);
            let _registered = Registered(definition.clone());
            register(&definition).expect("registered");
            assert_eq!(
                standing(&definition).expect("asked"),
                Standing::Owned(Vec::new())
            );
            register(&definition).expect("registered again");
            assert_eq!(
                standing(&definition).expect("asked"),
                Standing::Owned(Vec::new())
            );
            assert!(
                remove(&definition).expect("removed"),
                "there was a task to remove"
            );
            assert_eq!(standing(&definition).expect("asked"), Standing::Absent);
            assert!(!remove(&definition).expect("nothing to remove"));
        }

        /// A task under the environment's name that belongs to another environment is refused:
        /// never replaced, never removed.
        #[test]
        fn another_environments_task_under_the_same_name_is_never_replaced_or_removed() {
            let host = TempHost::create();
            let ours = definition(&host, &harmless());
            let theirs = TaskDefinition {
                environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                ..ours.clone()
            };
            let _theirs = Registered(theirs.clone());
            // Removes the task a registration that wrongly took the name would leave, which is
            // this environment's, so a broken copy of the refusal leaves nothing behind either.
            let _ours = Registered(ours.clone());
            register(&theirs).expect("the other environment's task");
            assert!(matches!(
                standing(&ours).expect("asked"),
                Standing::Foreign(_)
            ));
            assert!(register(&ours).is_err(), "it is not replaced");
            assert!(remove(&ours).is_err(), "it is not removed");
            assert_eq!(
                standing(&theirs).expect("asked"),
                Standing::Owned(Vec::new()),
                "and it is exactly as its own environment registered it"
            );
        }

        /// A creation made for a name that was free when it was looked at, and that something
        /// else took in the meantime, is refused and leaves that task exactly as it is: the
        /// registration never replaces a task it did not find to be the environment's own.
        #[test]
        fn a_creation_for_a_free_name_never_replaces_a_task_that_took_it_meanwhile() {
            let host = TempHost::create();
            let ours = definition(&host, &harmless());
            let theirs = TaskDefinition {
                environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                ..ours.clone()
            };
            let _theirs = Registered(theirs.clone());
            // Removes the task a creation that wrongly took the name would leave, which is this
            // environment's, so a broken copy of the refusal leaves nothing behind either.
            let _ours = Registered(ours.clone());
            register(&theirs).expect("the task that took the name meanwhile");
            let created = super::super::platform::create_task(&ours, false);
            assert_eq!(
                standing(&theirs).expect("asked"),
                Standing::Owned(Vec::new()),
                "the task that took the name is exactly as it was, whatever the creation said: \
                 {created:?}"
            );
            assert!(
                created.is_err(),
                "and the creation for a free name says it did not take it"
            );
        }

        /// This environment's task, changed after it was registered, is still its own and says
        /// how it differs; registering again brings it back.
        #[test]
        fn a_changed_task_is_named_as_different_and_brought_back() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            let moved = TaskDefinition {
                starter: host.root().join("moved").join("kr-controller.exe"),
                ..definition.clone()
            };
            let _registered = Registered(definition.clone());
            register(&moved).expect("an installation that has since moved");
            let Standing::Owned(differences) = standing(&definition).expect("asked") else {
                panic!("the task is this environment's own");
            };
            assert_eq!(differences.len(), 1, "the program differs: {differences:?}");
            register(&definition).expect("brought back");
            assert_eq!(
                standing(&definition).expect("asked"),
                Standing::Owned(Vec::new())
            );
        }

        /// A registered task runs when it is asked; an absent one does not.
        #[test]
        fn a_registered_task_runs_when_asked_and_an_absent_one_does_not() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            assert!(
                run(&definition).is_err(),
                "nothing is registered under the name yet"
            );
            let _registered = Registered(definition.clone());
            register(&definition).expect("registered");
            run(&definition).expect("the run is started");
        }

        /// The task as the Task Scheduler exports it, which is what a change keeps of the task it
        /// changed.
        fn exported(definition: &TaskDefinition) -> String {
            let (standing, exported) =
                super::super::platform::read(definition).expect("the task is read");
            assert!(
                matches!(standing, Standing::Owned(_)),
                "it is the environment's own: {standing:?}"
            );
            exported
        }

        /// The setup step's change says what it did: a free name registered, the environment's own
        /// task left as it is when it is already the one asked for and registered again when it
        /// differs, keeping what it was; each of those is undone exactly; and a task that is not
        /// the environment's is refused and left as it is.
        #[test]
        fn a_setup_says_what_it_changed_and_that_is_undone_exactly() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            let _registered = Registered(definition.clone());

            let registered = set_up(&definition).expect("registered");
            assert_eq!(registered, TaskChange::Registered);
            assert_eq!(
                standing(&definition).expect("asked"),
                Standing::Owned(Vec::new())
            );
            assert_eq!(
                set_up(&definition).expect("asked again"),
                TaskChange::Unchanged,
                "the task already asked for is left as it is"
            );
            undo(&definition, &registered).expect("undone");
            assert_eq!(standing(&definition).expect("asked"), Standing::Absent);

            // An installation that has since moved: the environment's own task, stale.
            let moved = TaskDefinition {
                starter: host.root().join("moved").join("kr-controller.exe"),
                ..definition.clone()
            };
            set_up(&moved).expect("the earlier installation's task");
            let before = exported(&moved);
            let repaired = set_up(&definition).expect("repaired");
            let TaskChange::Repaired { prior } = &repaired else {
                panic!("the stale task is repaired: {repaired:?}");
            };
            assert_eq!(prior, &before, "and kept as it was");
            assert_eq!(
                standing(&definition).expect("asked"),
                Standing::Owned(Vec::new())
            );
            undo(&definition, &repaired).expect("undone");
            assert_eq!(
                exported(&moved),
                before,
                "the repaired task is put back exactly as it was"
            );
        }

        /// Clearing removes only the environment's own task, keeping what it was so the removal
        /// can be undone exactly; a free name is nothing to remove.
        #[test]
        fn a_clear_removes_only_the_environments_own_and_is_undone_exactly() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            let _registered = Registered(definition.clone());
            assert_eq!(clear(&definition).expect("asked"), TaskChange::Unchanged);
            set_up(&definition).expect("registered");
            let before = exported(&definition);
            let removed = clear(&definition).expect("removed");
            assert_eq!(
                removed,
                TaskChange::Removed {
                    prior: before.clone()
                }
            );
            assert_eq!(standing(&definition).expect("asked"), Standing::Absent);
            undo(&definition, &removed).expect("put back");
            assert_eq!(
                exported(&definition),
                before,
                "the removed task is put back exactly as it was"
            );
        }

        /// A task under the environment's name that is not its own is refused by the setup, the
        /// clear and the undo alike, and is left exactly as it is.
        #[test]
        fn another_environments_task_is_refused_by_every_change() {
            let host = TempHost::create();
            let ours = definition(&host, &harmless());
            let theirs = TaskDefinition {
                environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                ..ours.clone()
            };
            let _theirs = Registered(theirs.clone());
            let _ours = Registered(ours.clone());
            set_up(&theirs).expect("the other environment's task");
            let before = exported(&theirs);
            assert!(matches!(set_up(&ours), Err(TaskError::Foreign(_))));
            assert!(matches!(clear(&ours), Err(TaskError::Foreign(_))));
            assert!(matches!(
                undo(&ours, &TaskChange::Registered),
                Err(TaskError::Foreign(_))
            ));
            assert!(matches!(
                undo(&ours, &TaskChange::Removed { prior: ours.xml() }),
                Err(TaskError::Foreign(_))
            ));
            assert_eq!(exported(&theirs), before, "and it is exactly as it was");
        }

        /// A task that has not run says so, and once a run of it has ended its result is read.
        #[test]
        fn a_tasks_last_result_is_read_before_and_after_a_run() {
            let host = TempHost::create();
            let definition = definition(&host, &harmless());
            let _registered = Registered(definition.clone());
            set_up(&definition).expect("registered");
            assert_eq!(last_result(&definition).expect("read"), LastResult::NotRun);
            run(&definition).expect("the run is started");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                match last_result(&definition).expect("read") {
                    // The stand-in program answers the starter's arguments with its own code;
                    // that a code is read at all is what is established here.
                    LastResult::Ended(_) => break,
                    running => assert!(
                        std::time::Instant::now() < deadline,
                        "the run ended within the bound: {running:?}"
                    ),
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
}
