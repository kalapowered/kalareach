//! The command surface.
//!
//! Section 7 fixes the commands, their one-letter forms and the standard options. Two rules shape
//! the definitions here: a literal `--` ends KalaReach option parsing, and no shell command or path
//! is ever assembled by interpolating text.

use kr_client::shown::Shown;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// The KalaReach command line.
#[derive(Parser)]
#[command(
    name = "kr",
    // The usage a failure prints names the command by this, never by how it was invoked: the
    // invocation's first argument is whatever the caller put there.
    bin_name = "kr",
    version,
    about = "KalaReach: persistent terminal sessions",
    after_help = "`kr` alone starts a session without options, at a terminal and outside a \
                  session.\n`kr new` starts one and takes the options.",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Print machine-readable output instead of text for people.
    #[arg(long, global = true)]
    pub json: bool,

    /// The command.
    #[command(subcommand)]
    pub command: Command,
}

/// Where a run of the program stands, as far as `kr` typed alone is concerned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Surroundings {
    /// Standard input, standard output and standard error are all terminals: a person at a
    /// terminal has all three, and `kr 2>/dev/null` is not that person's request.
    at_a_terminal: bool,
    /// The system answers that another process group holds the foreground of the terminal, as it
    /// does for `kr &`, whose attachment would stop at its first read.
    in_the_background: bool,
    /// `KR_SESSION` or `KR_ATTACHMENT` is set, as the guard of the commands that stay outside a
    /// session reads it.
    in_a_session: bool,
    /// The effective user is root.
    as_root: bool,
}

impl Surroundings {
    /// What this process stands in.
    fn of_this_process() -> Self {
        use std::io::IsTerminal as _;

        let at_a_terminal = std::io::stdin().is_terminal()
            && crate::output::is_terminal()
            && crate::report::is_terminal();
        Self {
            at_a_terminal,
            in_the_background: at_a_terminal && in_the_background(),
            in_a_session: crate::bind::variable_set_here().is_some(),
            as_root: is_root(),
        }
    }
}

/// What this process stands in, as a window's command `kr new --or-shell` reads it.
#[must_use]
pub fn window_surroundings() -> crate::or_shell::Here {
    let here = Surroundings::of_this_process();
    crate::or_shell::Here {
        at_a_terminal: here.at_a_terminal,
        in_the_background: here.in_the_background,
        as_root: here.as_root,
        attachment_variable: std::env::var_os(crate::resolve::ATTACHMENT_VARIABLE).is_some(),
        session_variable: std::env::var_os(crate::resolve::SESSION_VARIABLE).is_some(),
    }
}

/// Whether the terminal's answer to which process group holds its foreground names another group
/// than `own`. Where the question itself fails, because the terminal is not this process's
/// controlling terminal, job control cannot stop an attachment there, and the answer is no.
#[cfg(unix)]
fn another_group_holds_the_foreground(
    answer: rustix::io::Result<rustix::process::Pid>,
    own: rustix::process::Pid,
) -> bool {
    answer.is_ok_and(|group| group != own)
}

#[cfg(unix)]
fn in_the_background() -> bool {
    another_group_holds_the_foreground(
        rustix::termios::tcgetpgrp(std::io::stdin()),
        rustix::process::getpgrp(),
    )
}

/// A system without foreground groups has no such test to fail.
#[cfg(not(unix))]
fn in_the_background() -> bool {
    false
}

#[cfg(unix)]
fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[cfg(not(unix))]
fn is_root() -> bool {
    false
}

/// What `kr` typed alone says where it starts nothing because a session is where it was typed.
const IN_A_SESSION: &str = "You are in a KalaReach session. To start another one, run `kr new`.";

/// What `kr` typed alone says for the root account.
const AS_ROOT: &str =
    "`kr` alone starts no session for the root account. Run `kr new` if you mean it.";

/// The words the parser reads for a command line, or the sentence that refuses the line.
///
/// A line of one word is `kr new` when it is typed at a terminal, so a person starts a session by
/// typing `kr`. The parser does not read the line's first word, so a line of one word is rewritten
/// whatever that word is. Every other line is read as it stands, and so is a line of one word
/// anywhere else: the parser refuses it for want of a command, which a script reads as the usage
/// mistake it is. `kr --json` alone has two words and stays that refusal.
///
/// The rewritten line is the explicit `kr new`, which does what it does everywhere. The bare form
/// alone refuses, before anything is started or written, inside a session and for the root account:
/// it is a request that a person makes by typing it, and a start file or a root shell that runs it
/// again and again is not that person.
///
/// # Errors
///
/// Returns the sentence that refuses the bare form inside a session or for the root account.
fn parser_words(
    line: impl IntoIterator<Item = std::ffi::OsString>,
    here: Surroundings,
) -> Result<Vec<std::ffi::OsString>, &'static str> {
    let mut words: Vec<std::ffi::OsString> = line.into_iter().collect();
    if here.at_a_terminal && !here.in_the_background && words.len() == 1 {
        if here.in_a_session {
            return Err(IN_A_SESSION);
        }
        if here.as_root {
            return Err(AS_ROOT);
        }
        words.push("new".into());
    }
    Ok(words)
}

/// What the parser reads for a command line: its words, or the sentence that refuses the line.
type Words = Result<Vec<std::ffi::OsString>, &'static str>;

/// The words of this run's own command line, set by the first reading and never again.
static WORDS_OF_THIS_RUN: std::sync::OnceLock<Words> = std::sync::OnceLock::new();

/// The words in `cell`: `read` fills it the first time this is asked, and a later ask is answered
/// from it without reading anything.
fn held_words(cell: &std::sync::OnceLock<Words>, read: impl FnOnce() -> Words) -> Words {
    cell.get_or_init(read).clone()
}

/// The words the parser reads for this run's own command line, or the sentence that refuses it.
///
/// The streams and the terminal are asked once, by the first call, and the words are held for the
/// rest of the run: the program parses them, and the handover to the store's release passes those
/// same words, even if a person has put the command into the background since the parse.
///
/// # Errors
///
/// Returns the sentence that refuses the bare form inside a session or for the root account.
#[doc(hidden)]
pub fn words_of_this_run() -> Result<Vec<std::ffi::OsString>, &'static str> {
    held_words(&WORDS_OF_THIS_RUN, || {
        parser_words(std::env::args_os(), Surroundings::of_this_process())
    })
}

/// One KalaReach command.
#[derive(Subcommand)]
pub enum Command {
    /// Create a session.
    #[command(visible_alias = "n")]
    New(NewArguments),
    /// Attach to an existing session. Never resumes or creates a replacement. A session whose
    /// worker is of another compatibility level is attached through the `kr` of its release.
    #[command(visible_alias = "a")]
    Attach(AttachArguments),
    /// Detach this attachment. A session whose worker is of another compatibility level is
    /// detached through the `kr` of its release.
    #[command(visible_alias = "d")]
    Detach(DetachArguments),
    /// Close a session and terminate the processes it owns.
    #[command(visible_alias = "c")]
    Close(CloseArguments),
    /// List sessions.
    #[command(visible_alias = "l")]
    List(ListArguments),
    /// Show a session's connection, process and adapter state.
    #[command(visible_alias = "s")]
    Status(StatusArguments),
    /// Wait for the end of the command that runs in another session, or of the next one to start
    /// there, and print how it ended.
    #[command(
        after_long_help = "`kr wait` exits with 0 when it prints the status, even if the command failed."
    )]
    Wait(WaitArguments),
    /// Read and answer the questions agents in this host's sessions are waiting on.
    #[command(subcommand)]
    Question(QuestionCommand),
    /// Install the contact skill and its tool configuration for an agent.
    #[command(subcommand)]
    Skill(SkillCommand),
    /// Run the contact tools for the agent that launched this process. Tools in a session whose
    /// worker is of another compatibility level are served by the `kr` of its release.
    AgentTools(AgentToolsArguments),
    /// Write a closed session's retained output to a file you name.
    Export(ExportArguments),
    /// Run read-only diagnostics.
    Doctor(DoctorArguments),
    /// Inspect or change this host's own settings.
    #[command(after_help = concat!(
        "To take this host off a computer, follow the guide at ",
        env!("CARGO_PKG_REPOSITORY"),
        "/blob/main/docs/host/remove.md"
    ))]
    Host(HostArguments),
    /// Set this host up after its first install: in a terminal it lists what it will do, waits for
    /// your Enter, then runs every step with no question (the path, the shell, the start of the
    /// host, its start when you sign in or when the system starts, staying awake on mains power,
    /// the agents it finds), signs this computer in (it waits until you are signed in, up to ten
    /// minutes) and pairs your phone where no device is paired yet. Each step can be skipped, and
    /// a second run changes nothing that is done. `--json` is a form of output, not a dry run: it
    /// needs `--yes`, then does the steps and prints one document.
    #[command(after_help = "\
Each step has its own command, to run it by hand later:
  path     add the folder of `kr` to PATH in your shell's startup file
  shell    kr shell install
  startup  kr host startup --set standalone
  network  kr host network --join
  start    kr host restart
  login    kr host login-item install
  boot     kr host startup --set service --boot
  linger   kr host linger --enable
  power    kr host power --set mains_only
  agents   kr skill install --agent claude-code --scope user (and --agent codex)
  account  kr account sign-in
  pair     kr pair
Setup adds no terminal profile: `kr host terminal-profile install` does.")]
    Setup(SetupArguments),
    /// Set up the managed shell integration, or report what it is.
    Shell(ShellArguments),
    /// Manage this host's managed-service account credentials.
    Account(AccountArguments),
    /// Serve this environment to a local process bridge, or manage the environments this host has
    /// enrolled.
    Bridge(BridgeArguments),
    /// Pair a device with this host. With no word after it, one guided pairing: it issues an
    /// owner invitation, names the device that answers it, takes the value that the device shows
    /// and confirms, and offers a new invitation when one runs out. The words below do each step
    /// alone: issue an invitation, approve the device that answers it, withdraw one, or show where
    /// one has reached.
    #[command(visible_alias = "p")]
    Pair(PairArguments),
    /// Commands that agents run inside their sessions.
    Agent(AgentArguments),
    /// Manage the source repositories of an environment. Plugin repositories are `kr plugin repo`.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Select and manage the shared or isolated working copies of a repository. A live session is
    /// never moved from the one it runs in.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// Manage the commands that the launch buttons offer beside the installed agents.
    #[command(subcommand)]
    Launch(LaunchCommand),
    /// Start a program that outlives a session.
    #[command(subcommand)]
    External(ExternalCommand),
    /// Capture, read or materialise exact versions of a workspace's work.
    #[command(subcommand)]
    Changeset(ChangesetCommand),
    /// Review changes, or apply or revert a change set explicitly at a destination you name.
    #[command(subcommand)]
    Diff(DiffCommand),
    /// Give a causal chain of this environment's workflows a new budget after its budget ran out.
    #[command(subcommand)]
    Workflow(WorkflowCommand),
    /// Inspect the devices paired with this host, or revoke one.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Show what the host recorded of one action.
    #[command(subcommand)]
    Action(ActionCommand),
    /// Share a session with a paired device, see who holds a share, take one back, or hand a
    /// session's control to another device.
    #[command(subcommand)]
    Share(ShareCommand),
    /// Manage plugin packages, their capabilities and the repositories they come from.
    #[command(subcommand)]
    Plugin(PluginCommand),
    /// Turn this environment's privacy mode on or off, or show where it stands.
    #[command(subcommand)]
    Privacy(PrivacyCommand),
    /// List, create and remove the places this host sends notifications besides paired devices: a
    /// webhook, Slack, Discord, Telegram or email.
    #[command(subcommand)]
    Destination(DestinationCommand),
    /// Manage what this host holds for voice calls.
    #[command(subcommand)]
    Voice(VoiceCommand),
    /// Enrol this host in an organisation's policy, or show what it holds for each.
    #[command(subcommand)]
    Organisation(OrganisationCommand),
    /// Restore a backup of this host's data with the recovery kit.
    #[command(subcommand)]
    Backup(BackupCommand),
}

/// One `kr backup` operation.
#[derive(Subcommand)]
pub enum BackupCommand {
    /// Restore a backup to readable files in a folder you made, using the recovery kit.
    ///
    /// The kit is read from a file you name, from standard input, or typed at the terminal; it is
    /// never an argument. The command shows what it would write and a digest of that, and writes
    /// only after you confirm it. Nothing is imported into this host: the files are copies to read.
    Restore(BackupRestoreArguments),
    /// Set this host's backups up: make the recovery kit, show it once, and turn the backups on.
    ///
    /// The kit is the only way to read the backups if this host is lost, and KalaReach keeps no
    /// copy. The command runs at a terminal outside every session, shows what it will do, shows
    /// the kit once, and sets nothing up until you have typed back the end of the kit's seed and
    /// said that the kit is stored. It runs at a terminal on macOS, Linux and Windows.
    Setup(BackupSetupArguments),
}

/// `kr backup setup`.
#[derive(Args)]
pub struct BackupSetupArguments {
    /// Replace the backups that are set up already with new ones under a new kit. The earlier kit
    /// stops being the kit of new backups, the earlier archive's unfinished uploads are stopped,
    /// and the earlier archive stays at the service until you delete it.
    #[arg(long)]
    pub replace: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr backup restore`.
#[derive(Args)]
pub struct BackupRestoreArguments {
    /// The folder to fill. You make it first: it has to exist and be empty, on Unix it has to be
    /// yours and not writable by every account, and it is not a link. It is never removed and never
    /// replaced.
    #[arg(long)]
    pub into: PathBuf,
    /// Read the recovery kit from this file. Without it, the kit comes from standard input: typed
    /// at the terminal, with nothing shown, or piped.
    #[arg(long, value_name = "PATH")]
    pub kit_file: Option<PathBuf>,
    /// The archive to restore, by identifier, when the recovery bundle names more than one.
    #[arg(long)]
    pub archive: Option<String>,
    /// Restore from an offline export file instead of from the storage service: no service is
    /// reached and no sign-in is needed. The file holds the recovery bundle and one archive as
    /// ciphertext, and the kit opens it as it opens them at the service. The recovery bundle at the
    /// service is not changed.
    #[arg(long, value_name = "PATH")]
    pub from_export: Option<PathBuf>,
    /// Print what would be restored and the digest of that, and write nothing.
    #[arg(long, conflicts_with = "confirm_plan")]
    pub preview: bool,
    /// Write only when what would be restored has this digest, as `--preview` printed it. Without
    /// `--preview` or this, the command asks at a terminal.
    #[arg(long, value_name = "DIGEST")]
    pub confirm_plan: Option<String>,
    /// Restore a generation older than the one the recovery bundle last verified, for a service
    /// that was put back to an earlier state on purpose. It names that one generation: the service
    /// has to hold exactly it and nothing newer. Without it, a service that holds an older
    /// generation than the bundle verified is refused as one that replays an old backup.
    #[arg(long, value_name = "GENERATION")]
    pub accept_older: Option<u64>,
    /// Apply the device configuration in the backup to this host: its preferences, profiles, default
    /// profile, description settings and agent choices. The plan shows what changes. Ceilings, the
    /// services this host selects, secret references, workflow commands and how its control daemon
    /// is started stay as they are.
    #[arg(long)]
    pub apply_configuration: bool,
}

/// The environment one command acts in.
#[derive(Args)]
pub struct EnvironmentSelector {
    /// The environment to act in, by identifier. Without it, this installation's own.
    #[arg(long)]
    pub environment: Option<String>,
}

/// One `kr project` operation.
#[derive(Subcommand)]
pub enum ProjectCommand {
    /// List the repositories this environment knows.
    List(ProjectListArguments),
    /// Create an empty repository in a new directory.
    Init(ProjectInitArguments),
    /// Clone a repository into a new directory.
    Clone(ProjectCloneArguments),
    /// Register a Git checkout that already exists. Nothing inside it changes.
    Adopt(ProjectAdoptArguments),
}

/// `kr project list`.
#[derive(Args)]
pub struct ProjectListArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr project init`.
#[derive(Args)]
pub struct ProjectInitArguments {
    /// The directory to create. Its parent has to exist, and it must not.
    pub path: PathBuf,
    /// The label the repository is shown with. The directory's name when absent.
    #[arg(long)]
    pub label: Option<String>,
    /// The name of the first branch. Git's own default when absent.
    #[arg(long)]
    pub initial_branch: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr project clone`.
#[derive(Args)]
pub struct ProjectCloneArguments {
    /// Where to clone from: an `https://` URL, an ssh remote (`ssh://host/path` or
    /// `user@host:path`), the absolute path of a repository on this machine, or the identifier of
    /// a repository this environment has registered.
    pub source: String,
    /// The directory to create. Its parent has to exist, and it must not.
    pub path: PathBuf,
    /// The label the repository is shown with. The directory's name when absent.
    #[arg(long)]
    pub label: Option<String>,
    /// The name the remote is given inside the new repository.
    #[arg(long, default_value = "origin")]
    pub remote_name: String,
    /// The approved credential broker that authenticates an https or ssh remote.
    #[arg(long, default_value = "os-secret-store")]
    pub credential_broker: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr project adopt`.
#[derive(Args)]
pub struct ProjectAdoptArguments {
    /// The Git checkout to register.
    pub path: PathBuf,
    /// The label the repository is shown with. The directory's name when absent.
    #[arg(long)]
    pub label: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr external` operation.
#[derive(Subcommand)]
pub enum ExternalCommand {
    /// Start a program outside a session's job, so that closing the session does not end it.
    ///
    /// Run it in a terminal that is not a KalaReach session. The program starts in its own folder,
    /// with no input, no output and none of the session's variables. The session's closure lists
    /// it while it runs and never ends it.
    Start(ExternalStartArguments),
}

/// `kr external start`.
#[derive(Args)]
pub struct ExternalStartArguments {
    /// The session whose worker starts the program, by display number or identifier.
    pub session: String,
    /// The environment, when a display number is ambiguous.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
    /// The absolute path of the program, and then its arguments, after `--`.
    #[arg(last = true, num_args = 1.., value_name = "PROGRAM")]
    pub command: Vec<String>,
}

/// One `kr launch` operation.
#[derive(Subcommand)]
pub enum LaunchCommand {
    /// List the launch commands saved on this host.
    List(LaunchListArguments),
    /// Save a launch command, or replace the command that has the same label.
    Add(LaunchAddArguments),
    /// Remove the launch command with this label.
    Remove(LaunchRemoveArguments),
}

/// `kr launch list`.
#[derive(Args)]
pub struct LaunchListArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr launch add`.
#[derive(Args)]
pub struct LaunchAddArguments {
    /// The label the launch button shows.
    pub label: String,
    /// The program, then its arguments. Write them after --.
    #[arg(last = true, required = true, num_args = 1..)]
    pub command: Vec<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr launch remove`.
#[derive(Args)]
pub struct LaunchRemoveArguments {
    /// The label the launch button shows.
    pub label: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr workspace` operation.
#[derive(Subcommand)]
pub enum WorkspaceCommand {
    /// List workspaces. Listing one never removes anything.
    List(WorkspaceListArguments),
    /// Create a shared or isolated workspace, or preview what one would hold.
    Create(WorkspaceCreateArguments),
    /// Remove a workspace, once no live session or run is bound to it.
    Remove(WorkspaceRemoveArguments),
}

/// `kr workspace list`.
#[derive(Args)]
pub struct WorkspaceListArguments {
    /// Only the workspaces of this repository, by identifier.
    #[arg(long)]
    pub project: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// Which kind of working copy a workspace is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum WorkspaceKindArgument {
    /// The repository's own working tree, used where it is, with its uncommitted work in place.
    Shared,
    /// A separate working tree, made from a base you name.
    Isolated,
}

/// How an isolated workspace is separated from the repository's own tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum IsolationArgument {
    /// A Git worktree: separate files, shared repository metadata. Not a security sandbox.
    GitWorktree,
    /// An independent clone, with its own objects and references.
    IndependentClone,
}

/// One class of uncommitted work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum InclusionArgument {
    /// Tracked files with uncommitted modifications.
    DirtyFiles,
    /// Files Git neither tracks nor ignores.
    UntrackedFiles,
    /// Submodule working trees.
    Submodules,
    /// Files whose content Git reports as binary.
    BinaryFiles,
    /// Files an ignore rule covers, which is what a build usually produces.
    GeneratedArtefacts,
    /// Every class above.
    All,
}

/// `kr workspace create`.
#[derive(Args)]
pub struct WorkspaceCreateArguments {
    /// The repository to make a working copy of, by identifier.
    pub project: String,
    /// Which kind of working copy. There is no default.
    #[arg(long, value_enum)]
    pub kind: WorkspaceKindArgument,
    /// How an isolated workspace is separated. Required for an isolated workspace.
    #[arg(long, value_enum)]
    pub isolation: Option<IsolationArgument>,
    /// Where an isolated workspace's tree goes: a new directory whose parent exists.
    #[arg(long)]
    pub path: Option<PathBuf>,
    /// A class of uncommitted work an isolated workspace starts with. Repeat it for each class;
    /// a class not named is left out, and the repository's own tree keeps it either way.
    #[arg(long = "include", value_enum)]
    pub include: Vec<InclusionArgument>,
    /// The revision an isolated workspace starts from. The repository's current one when absent.
    #[arg(long)]
    pub base: Option<String>,
    /// The change set, by identifier, whose version an isolated workspace starts from.
    #[arg(long)]
    pub base_change_set: Option<String>,
    /// Show what the workspace would hold, and create nothing.
    #[arg(long)]
    pub preview: bool,
    /// The label the workspace is shown with. The directory's name, or `shared`, when absent.
    #[arg(long)]
    pub label: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr workspace remove`.
#[derive(Args)]
pub struct WorkspaceRemoveArguments {
    /// The workspace, by identifier.
    pub workspace: String,
    /// Remove what the workspace still holds as well: its uncommitted work, pinned change sets
    /// and review evidence. Without it nothing held is removed, and what is held is listed.
    #[arg(long)]
    pub remove_retained: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr changeset` operation.
#[derive(Subcommand)]
pub enum ChangesetCommand {
    /// Capture an immutable version of a workspace's work.
    Capture(ChangesetCaptureArguments),
    /// Read one exact version of a change set, and every version beside it.
    Read(ChangesetReadArguments),
    /// Read what this host made of the test reports the suites that ran against a version wrote.
    TestReports(ChangesetTestReportsArguments),
    /// Write one exact version into an independent directory of this host's own.
    Materialize(ChangesetMaterializeArguments),
}

/// How consistent a capture's source has to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ConsistencyArgument {
    /// Files read one at a time from the live working tree.
    PerFile,
    /// The working tree held still for the whole of the read.
    Quiesced,
    /// Every path from an immutable Git object.
    Atomic,
}

/// `kr changeset capture`.
#[derive(Args)]
pub struct ChangesetCaptureArguments {
    /// The workspace to capture, by identifier.
    pub workspace: String,
    /// Add a version to this change set, by identifier, instead of starting a new one.
    #[arg(long)]
    pub change_set: Option<String>,
    /// The label a new change set is given.
    #[arg(long, required_unless_present = "change_set")]
    pub label: Option<String>,
    /// A class of uncommitted work to capture. Repeat it for each class; a class not named is
    /// left out.
    #[arg(long = "include", value_enum)]
    pub include: Vec<InclusionArgument>,
    /// Capture only paths under this one, relative to the repository's top level. Repeat it for
    /// each path.
    #[arg(long = "include-path")]
    pub include_paths: Vec<String>,
    /// Leave out paths under this one, whatever else says. Repeat it for each path.
    #[arg(long = "exclude-path")]
    pub exclude_paths: Vec<String>,
    /// Say that the working tree is quiet for this capture. The host records what you said and
    /// decides the consistency itself.
    #[arg(long)]
    pub quiesced: bool,
    /// Refuse the capture unless its source reaches this consistency.
    #[arg(long, value_enum)]
    pub require: Option<ConsistencyArgument>,
    /// Pin the version against its workspace, so removing the workspace accounts for it.
    #[arg(long)]
    pub pin: bool,
    /// A note recorded with the version.
    #[arg(long, default_value = "")]
    pub note: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr changeset read`.
#[derive(Args)]
pub struct ChangesetReadArguments {
    /// The change set, by identifier.
    pub change_set: String,
    /// The version to read. The latest when absent.
    #[arg(long)]
    pub version: Option<u64>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr changeset test-reports`.
#[derive(Args)]
pub struct ChangesetTestReportsArguments {
    /// The change set, by identifier.
    pub change_set: String,
    /// The version to read. The latest when absent.
    #[arg(long)]
    pub version: Option<u64>,
    /// Read the reports of this run alone, by the identifier `kr changeset read` gives its
    /// materialisation. The newest runs of the version when absent.
    #[arg(long)]
    pub run: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// What a materialisation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PurposeArgument {
    /// A test run.
    Test,
    /// A reviewer's own copy.
    Review,
    /// Somebody looking at it.
    Inspection,
}

/// `kr changeset materialize`.
#[derive(Args)]
pub struct ChangesetMaterializeArguments {
    /// The change set, by identifier.
    pub change_set: String,
    /// The exact version to write.
    pub version: u64,
    /// What the copy is for.
    #[arg(long, value_enum)]
    pub purpose: PurposeArgument,
    /// The label the copy is shown with. Its purpose when absent.
    #[arg(long)]
    pub label: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr workflow` operation.
#[derive(Subcommand)]
pub enum WorkflowCommand {
    /// Give a causal chain whose budget ran out a new one, and continue it.
    ///
    /// Only this, made under a grant this host holds with the right to manage automation, gives a
    /// chain a new budget; a late or replayed event never does. The chain is named by its causal
    /// root, which the attention item for the exhausted chain shows after
    /// `automation.causal_budget.`.
    Rearm(WorkflowRearmArguments),
}

/// `kr workflow rearm`.
#[derive(Args)]
pub struct WorkflowRearmArguments {
    /// The chain, by its causal root identifier.
    pub causal_root: String,
    /// The grant the rearm is made under, by identifier: a grant this host holds as live, for this
    /// environment, with the right to manage automation.
    #[arg(long)]
    pub grant: String,
    /// The budget generation the rearm leaves. Without it, the generation the chain is on when the
    /// command reads it. Naming it makes a repeat of the command safe: a chain already on the
    /// generation after it is told so and given no second budget.
    #[arg(long)]
    pub generation: Option<u64>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr diff` operation.
#[derive(Subcommand)]
pub enum DiffCommand {
    /// Read the changes of a workspace's live tree or of a captured version.
    Read(DiffReadArguments),
    /// Apply a change-set version at the destination you name.
    Apply(DiffApplyArguments),
    /// Revert a change-set version at the destination you name.
    Revert(DiffApplyArguments),
}

/// `kr diff read`.
#[derive(Args)]
pub struct DiffReadArguments {
    /// The workspace whose live tree to read, by identifier.
    #[arg(
        long,
        required_unless_present = "change_set",
        conflicts_with = "change_set"
    )]
    pub workspace: Option<String>,
    /// The change set whose captured version to read, by identifier.
    #[arg(long, requires = "version")]
    pub change_set: Option<String>,
    /// The exact version of the change set to read.
    #[arg(long, requires = "change_set")]
    pub version: Option<u64>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// Where an apply or a revert puts what it carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DestinationArgument {
    /// A new immutable version, written to no working tree.
    Proposal,
    /// A Git reference, moved to an object the repository holds only while it holds the value you
    /// expect.
    Reference,
    /// The workspace's own files, written in place. Conflict detection is best effort.
    WorkingTree,
}

/// `kr diff apply` and `kr diff revert`.
#[derive(Args)]
pub struct DiffApplyArguments {
    /// The change set, by identifier.
    pub change_set: String,
    /// The exact version of it.
    pub version: u64,
    /// Where it goes. There is no default.
    #[arg(long, value_enum)]
    pub to: DestinationArgument,
    /// The workspace the destination is in, by identifier. Every destination but a bare proposal
    /// names one.
    #[arg(long)]
    pub workspace: Option<String>,
    /// The full name of the reference a `reference` destination moves, such as `refs/heads/main`.
    #[arg(long, requires = "reference_at")]
    pub reference: Option<String>,
    /// The value that reference holds now, or `absent` when it does not exist.
    #[arg(long, requires = "reference")]
    pub reference_at: Option<String>,
    /// The full name of the object the reference moves to, which the repository already holds.
    /// A `--preflight` moves nothing and needs none.
    #[arg(long, requires = "reference")]
    pub reference_to: Option<String>,
    /// What one path holds now, as `PATH=DIGEST` with the digest `kr diff read` shows, or
    /// `PATH=absent`. Repeat it for every path the change writes.
    #[arg(long = "expect", value_name = "PATH=DIGEST")]
    pub expect: Vec<String>,
    /// Apply only this one of the version's changed paths. Repeat it for each; all of them when
    /// absent.
    #[arg(long = "path")]
    pub paths: Vec<String>,
    /// Check the destination and stop, whatever the check finds.
    #[arg(long)]
    pub preflight: bool,
    /// A limitation of the destination you have read, exactly as the host states it. A write to a
    /// working tree is refused until every one of them is passed back.
    #[arg(long = "acknowledge", value_name = "LIMITATION")]
    pub acknowledge: Vec<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr action` operation.
#[derive(Subcommand)]
pub enum ActionCommand {
    /// Show the receipt the host keeps for an action: its state, the revision of that state, and
    /// the failure recorded for it. An action whose outcome the host could not establish is shown
    /// as that. Reading a live session's receipt records, for you, the revision it showed.
    Read(ActionReadArguments),
}

/// `kr action read`.
#[derive(Args)]
pub struct ActionReadArguments {
    /// The action, by identifier.
    pub action: String,
    /// The session that performed it, by display number or identifier. Without it, the action is
    /// one the host performed itself, such as a catalogue or plugin change.
    #[arg(long)]
    pub session: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr device` operation.
#[derive(Subcommand)]
pub enum DeviceCommand {
    /// List the paired devices, and how the revocation feed stands.
    List(DeviceListArguments),
    /// Revoke a device and every grant it holds.
    Revoke(DeviceRevokeArguments),
}

/// `kr device list`.
#[derive(Args)]
pub struct DeviceListArguments {
    /// Include devices that have been revoked.
    #[arg(long)]
    pub include_revoked: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr device revoke`.
#[derive(Args)]
pub struct DeviceRevokeArguments {
    /// The device, by identifier.
    pub device: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr share` operation.
#[derive(Subcommand)]
pub enum ShareCommand {
    /// Share a session with a paired device: show what the share carries and, for a live screen,
    /// the lines on it now, then issue a single-use invitation the device accepts.
    ///
    /// A share that carries any consequence, or the live screen, is issued only after `share` is
    /// typed at the controlling terminal, which has to be outside every KalaReach session. The
    /// question prevents an accident. It is not isolation from other code running as the same
    /// user, which can send the same request itself.
    Invite(ShareInviteArguments),
    /// List the shares of a session, or of every session, and who holds them.
    List(ShareListArguments),
    /// Take a share back, or withdraw an invitation that has not been accepted.
    Revoke(ShareRevokeArguments),
    /// Hand a session's control to another paired device, on an owner device's confirmation.
    Transfer(ShareTransferArguments),
}

/// `kr share invite`.
#[derive(Args)]
pub struct ShareInviteArguments {
    /// The session, by display number or identifier.
    pub session: String,
    /// The device to share with, by identifier or by its exact name.
    #[arg(long)]
    pub to: String,
    /// What the device may do: `viewer` (watch), `controller` (also type, resize, prompt and
    /// answer) or `owner` (also manage sharing and close the session).
    #[arg(long, default_value = "viewer")]
    pub role: String,
    /// Include the live screen as it is when the device opens the session. The lines on it now are
    /// shown first.
    #[arg(long)]
    pub live: bool,
    /// How much earlier activity the device sees: `none`, `1h`, `1d` or `all`.
    #[arg(long, default_value = "none")]
    pub history: String,
    /// Let a viewer answer the agent's questions.
    #[arg(long)]
    pub answer_questions: bool,
    /// How long the share lasts: `15m`, `1h`, `1d`, `7d`, `30d`, or `pairing` for as long as the
    /// device's pairing. One hour when it fits, else until the pairing ends.
    #[arg(long = "for")]
    pub lasts: Option<String>,
    /// Do not ask for `share` at the terminal. Refused for a share that carries any consequence or
    /// the live screen.
    #[arg(long)]
    pub yes: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr share list`.
#[derive(Args)]
pub struct ShareListArguments {
    /// The session to list, by display number or identifier. Without it, every session.
    pub session: Option<String>,
    /// Include shares that were revoked or ran out.
    #[arg(long)]
    pub all: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr share revoke`.
#[derive(Args)]
pub struct ShareRevokeArguments {
    /// The grant, by identifier, as `kr share list` shows it.
    pub grant: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr share transfer`.
#[derive(Args)]
pub struct ShareTransferArguments {
    /// The session, by display number or identifier.
    pub session: String,
    /// The grant to give up, by identifier, as `kr share list` shows it.
    #[arg(long)]
    pub from: String,
    /// The device that receives the control, by identifier or by its exact name.
    #[arg(long)]
    pub to: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr privacy` operation.
#[derive(Subcommand)]
pub enum PrivacyCommand {
    /// Turn privacy mode on: retention stops, and what this host kept is cleaned up.
    On(PrivacyArguments),
    /// Turn privacy mode off, once its cleanup is complete. Nothing it removed comes back.
    Off(PrivacyArguments),
    /// Show where privacy mode stands: its generation, what is still owed, what is kept and what
    /// had already left this host.
    Status(PrivacyArguments),
    /// Ask the service that holds a copy `status` lists under what had already left this host to
    /// delete it. Typed at a terminal outside every session; privacy mode does not stop it.
    Delete(PrivacyDeleteArguments),
}

/// `kr privacy delete`.
#[derive(Args)]
pub struct PrivacyDeleteArguments {
    /// The copy, by the reference `kr privacy status` shows for it, such as
    /// `<archive> generation 3`.
    #[arg(required = true, num_args = 1..)]
    pub reference: Vec<String>,
    /// Do not ask for `delete` at the terminal. Refused inside a session.
    #[arg(long)]
    pub yes: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr privacy on`, `off` and `status`.
#[derive(Args)]
pub struct PrivacyArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr destination` operation.
#[derive(Subcommand)]
pub enum DestinationCommand {
    /// List the notification destinations: paired devices' and the ones you configured.
    List(DestinationListArguments),
    /// Create an external notification destination, or replace the one with the same identifier.
    ///
    /// Whoever can read the destination can read what it is sent, and every message says so. What
    /// the destination is told is decided by the grant you name: only the sessions, rights and
    /// history that grant reaches, and only while it stands.
    Configure(DestinationConfigureArguments),
    /// Remove a notification destination, the credential kept for it, and what was queued for it
    /// and not sent.
    Remove(DestinationRemoveArguments),
}

/// `kr destination list`.
#[derive(Args)]
pub struct DestinationListArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// Which service an external notification destination sends to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DestinationKindArgument {
    /// An HTTPS endpoint, which receives one POST for each message. It sends with no credential.
    Webhook,
    /// A Slack channel, through an incoming webhook.
    Slack,
    /// A Discord channel, through a webhook.
    Discord,
    /// A Telegram chat, through a bot.
    Telegram,
    /// An email recipient, through a mail submission account.
    Email,
}

/// `kr destination configure`.
#[derive(Args)]
pub struct DestinationConfigureArguments {
    /// The identifier to configure the destination under.
    pub destination: String,
    /// The service it sends to.
    #[arg(long, value_enum)]
    pub kind: DestinationKindArgument,
    /// Where it sends: a webhook's HTTPS address; for Slack and Discord the name of the channel
    /// the credential's webhook posts to; for Telegram the chat; for email the recipient's
    /// address. Never a credential.
    #[arg(long)]
    pub endpoint: String,
    /// The grant whose authority the content is intersected with, by identifier. It has to stand.
    #[arg(long, value_name = "GRANT")]
    pub grant: String,
    /// What to call the rule that sends to this destination. The destination's identifier when
    /// absent.
    #[arg(long, value_name = "NAME")]
    pub rule_name: Option<String>,
    /// The header a webhook deduplicates by, such as `Idempotency-Key`. This host sends each
    /// message's identifier under it, so a repeat is not a second message. Without it a webhook
    /// is never retried after an outcome nobody knows.
    #[arg(long, value_name = "HEADER")]
    pub idempotency_header: Option<String>,
    /// The file that holds the credential, for every service but a webhook: Slack's or Discord's
    /// webhook address, Telegram's bot token, or for email a JSON document with `server`, `port`,
    /// `security`, `username`, `password` and `from_address`. It is read once, kept in this host's
    /// secret store and never printed.
    #[arg(long, value_name = "PATH")]
    pub credential_file: Option<PathBuf>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr destination remove`.
#[derive(Args)]
pub struct DestinationRemoveArguments {
    /// The destination, by identifier. A paired device's is named by the device's identifier:
    /// removing it ends delivery to the device without unpairing it.
    pub destination: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr voice` operation.
#[derive(Subcommand)]
pub enum VoiceCommand {
    /// Keep or delete the key this host holds for voice calls on your own provider account.
    #[command(subcommand)]
    Credential(VoiceCredentialCommand),
}

/// One `kr voice credential` operation.
#[derive(Subcommand)]
pub enum VoiceCredentialCommand {
    /// Keep a provider's key on this host, replacing the one it holds.
    ///
    /// The key is read from standard input and never from an argument: type it where nothing is
    /// shown, or pipe it in. This host keeps it in its secret store and never prints it.
    Set(VoiceCredentialSetArguments),
    /// Delete the key this host holds for a provider.
    ///
    /// The host keeps the key, and says so, while a call on it is not confirmed closed.
    Remove(VoiceCredentialRemoveArguments),
    /// Forget this host's record of calls on a provider's key, and keep the key.
    ///
    /// Run it when a call has ended and the host could not confirm it, for example after the key
    /// was revoked at the provider. Then remove the key again if you want it gone.
    ForgetCalls(VoiceCredentialRemoveArguments),
}

/// `kr voice credential set`.
#[derive(Args)]
pub struct VoiceCredentialSetArguments {
    /// The provider the key is for. Only openai-live is accepted.
    ///
    /// A plain word and not a list the parser checks, because a parser that refuses a value
    /// repeats it, and a key typed here by mistake would be shown.
    #[arg(long, value_name = "PROVIDER")]
    pub provider: String,
    /// Anything a person types here instead of using standard input. It is never shown, and
    /// the command refuses it without repeating it.
    #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
    pub refused: Vec<std::ffi::OsString>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr voice credential remove`.
#[derive(Args)]
pub struct VoiceCredentialRemoveArguments {
    /// The provider whose key to delete. Only openai-live is accepted.
    #[arg(long, value_name = "PROVIDER")]
    pub provider: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr organisation` operation.
#[derive(Subcommand)]
pub enum OrganisationCommand {
    /// Opt this host into an organisation's policy and pin the keys that sign it.
    ///
    /// The organisation's chain of policy-signing keys is read from a file a member exported from
    /// the organisation's service. This host verifies the whole chain before it asks anybody,
    /// and an owner device confirms exactly the first key and the key signing now.
    Enrol(OrganisationEnrolArguments),
    /// Show the organisations this host is enrolled in, the devices bound to their members, and
    /// whether exclusive management is on.
    List(PrivacyArguments),
    /// Leave an organisation's policy.
    ///
    /// Every grant that requires the organisation stops being honoured and every lease installed
    /// under the enrolment ends with it, and the host fences the connections admitted under it.
    /// A host that is exclusively organisation-managed keeps its last organisation until
    /// exclusive management is ended.
    Withdraw(OrganisationWithdrawArguments),
    /// Present the membership lease the organisation signed for this host's own local owner.
    ///
    /// While the host is exclusively organisation-managed, its local owner answers to a lease like
    /// a member: the sessions on this host refuse what the owner asks for once the lease ends.
    /// `kr organisation list` shows the identity a lease for this host is signed for.
    Present(OrganisationPresentArguments),
    /// Apply the policy an organisation signed, so that the adapters it allows are the ones this
    /// host admits.
    ///
    /// The policy is read from a file a member exported from the organisation's service. This host
    /// verifies it under the key the organisation's chain ends with, refuses one at or below the
    /// revision it holds (the same policy again is a repeat), and applies the adapter allowlist
    /// the policy states: every enrolled organisation that states a list narrows what this host
    /// admits to the adapters all the lists name. When the organisation has rotated its key since
    /// this host last followed it, `--chain` gives the chain beside the policy.
    Policy(OrganisationPolicyArguments),
    /// Make this host exclusively organisation-managed, or end that.
    ///
    /// While it is on, a personal grant, the owner's own devices included, answers to a membership
    /// lease like a member's. Ending it needs an owner device's confirmation, or this terminal's
    /// when no device is left that can confirm for the host.
    #[command(subcommand)]
    Exclusive(OrganisationExclusiveCommand),
}

/// `kr organisation withdraw`.
#[derive(Args)]
pub struct OrganisationWithdrawArguments {
    /// The organisation, by identifier, as `kr organisation list` shows it.
    pub organisation: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr organisation exclusive`.
#[derive(Subcommand)]
pub enum OrganisationExclusiveCommand {
    /// Make this host exclusively organisation-managed, on an owner device's confirmation.
    On(PrivacyArguments),
    /// End exclusive management.
    Off(PrivacyArguments),
}

/// `kr organisation present`.
#[derive(Args)]
pub struct OrganisationPresentArguments {
    /// The file holding the lease the organisation signed for this host, as JSON.
    pub lease: std::path::PathBuf,
    /// A file holding the organisation's policy-signing chain, when it has moved since this host
    /// last accepted one.
    #[arg(long)]
    pub chain: Option<std::path::PathBuf>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr organisation policy`.
#[derive(Args)]
pub struct OrganisationPolicyArguments {
    /// The file holding the policy the organisation signed, as JSON.
    pub policy: std::path::PathBuf,
    /// A file holding the organisation's policy-signing chain, when it has moved since this host
    /// last accepted one.
    #[arg(long)]
    pub chain: Option<std::path::PathBuf>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr organisation enrol`.
#[derive(Args)]
pub struct OrganisationEnrolArguments {
    /// The file holding the organisation's published policy-signing chain, as JSON.
    pub chain: std::path::PathBuf,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr plugin` operation.
#[derive(Subcommand)]
pub enum PluginCommand {
    /// List the plugins installed in an environment.
    List(PluginListArguments),
    /// Install a package from an enrolled repository.
    Install(PluginInstallArguments),
    /// Remove an installed plugin.
    Remove(PluginArguments),
    /// Pin an installed plugin to one exact package hash, or release its pin.
    Pin(PluginPinArguments),
    /// Enable an installed plugin.
    Enable(PluginArguments),
    /// Disable an installed plugin without removing it.
    Disable(PluginArguments),
    /// Turn an installed plugin's command integration on or off for new sessions.
    #[command(subcommand)]
    Integration(PluginIntegrationCommand),
    /// Manage the repositories plugins come from and the trust placed in them.
    #[command(subcommand)]
    Repo(PluginRepoCommand),
}

/// One `kr plugin integration` operation.
///
/// Which integrations a session applies is the environment's configuration, fixed when the session
/// is created: the owner confirmed what an integration may add when the release was installed, and
/// these turn it on or off for the sessions created from then on.
#[derive(Subcommand)]
pub enum PluginIntegrationCommand {
    /// Turn it on: the package's command, typed at a managed prompt of a new session, starts with
    /// the flags and variables the package declares.
    Enable(PluginArguments),
    /// Turn it off: in a new session the package's command runs exactly as typed.
    Disable(PluginArguments),
}

/// `kr plugin list`.
#[derive(Args)]
pub struct PluginListArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr plugin install`.
#[derive(Args)]
pub struct PluginInstallArguments {
    /// The repository to install from.
    pub catalogue: String,
    /// The package, such as `kalareach/example-declarative`.
    pub plugin: String,
    /// The release.
    pub version: String,
    /// The exact package hash you expect, as `kr plugin repo sync` and the repository's index
    /// name it.
    #[arg(long)]
    pub digest: String,
    /// A capability to grant the installation. Repeat it for each capability.
    #[arg(long = "grant", value_name = "CAPABILITY")]
    pub grant: Vec<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr plugin remove`, `kr plugin enable`, `kr plugin disable` and `kr plugin integration`.
#[derive(Args)]
pub struct PluginArguments {
    /// The installed package.
    pub plugin: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr plugin pin`.
#[derive(Args)]
pub struct PluginPinArguments {
    /// The installed package.
    pub plugin: String,
    /// The exact package hash to hold it at. Without it the pin is released.
    #[arg(long)]
    pub digest: Option<String>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// One `kr plugin repo` operation.
#[derive(Subcommand)]
pub enum PluginRepoCommand {
    /// List the enrolled repositories, their roots, generations and budgets.
    List(PluginListArguments),
    /// Adopt a repository's trust root. Only an owner device can confirm that.
    Add(PluginRepoAddArguments),
    /// Fetch a repository's newest generation inside the trust it already has.
    Sync(PluginRepoArguments),
    /// Hold a repository at one generation, or release it.
    Pin(PluginRepoPinArguments),
    /// Remove a repository and stop trusting its root. What was installed from it stays.
    Remove(PluginRepoArguments),
}

/// `kr plugin repo add`.
#[derive(Args)]
pub struct PluginRepoAddArguments {
    /// The identifier this host gives the repository.
    pub catalogue: String,
    /// The trust root to adopt, as a file.
    #[arg(long)]
    pub root: PathBuf,
    /// Where the repository's metadata lives.
    #[arg(long)]
    pub metadata_url: String,
    /// Where the repository's targets live.
    #[arg(long)]
    pub targets_url: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr plugin repo sync` and `kr plugin repo remove`.
#[derive(Args)]
pub struct PluginRepoArguments {
    /// The repository.
    pub catalogue: String,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr plugin repo pin`.
#[derive(Args)]
pub struct PluginRepoPinArguments {
    /// The repository.
    pub catalogue: String,
    /// The generation to hold it at. Without it the pin is released.
    #[arg(long)]
    pub generation: Option<u64>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr pair`: one guided pairing, or one operation of it.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct PairArguments {
    /// For the guided pairing: offer a QR code the new device scans on this network, instead of a
    /// code.
    #[arg(long)]
    pub direct: bool,
    /// The operation to run alone. Without one, the whole pairing is guided.
    #[command(subcommand)]
    pub command: Option<PairCommand>,
}

/// One `kr pair` operation.
#[derive(Subcommand)]
pub enum PairCommand {
    /// Issue an invitation for a new device, and show its code or QR code.
    ///
    /// Issuing needs a fresh owner confirmation. On a host with no owner yet, the first owner is
    /// confirmed at this terminal, which has to be an interactive terminal outside every KalaReach
    /// session.
    Invite(PairInviteArguments),
    /// Approve the device that answered an invitation, once it shows its verification value.
    Confirm(PairInvitationArguments),
    /// Withdraw an invitation, or deny the device that answered it.
    Cancel(PairCancelArguments),
    /// Show where an invitation has reached.
    Status(PairInvitationArguments),
}

/// `kr pair invite`.
#[derive(Args)]
pub struct PairInviteArguments {
    /// Pair an owner device: every right over this host, until it is revoked.
    #[arg(long, conflicts_with = "guest")]
    pub owner: bool,
    /// Pair a guest: a device that reaches no session until one is shared with it
    /// (`kr share invite`), for the minutes given (one day when none are, 30 days at most).
    #[arg(long, value_name = "MINUTES", num_args = 0..=1, default_missing_value = "1440")]
    pub guest: Option<u64>,
    /// Offer a QR code the new device scans on this network, instead of a code.
    #[arg(long)]
    pub direct: bool,
    /// The rendezvous origin a code is reserved at, instead of this host's default.
    #[arg(long)]
    pub origin: Option<String>,
    /// Require membership of an organisation this host is enrolled in, by its identifier, so what
    /// the device asks for under its pairing answers to the organisation's lease for it. A share
    /// is personal, and answers to a lease only on an exclusively organisation-managed host.
    #[arg(long, value_name = "ORGANISATION", conflicts_with = "owner")]
    pub organisation: Option<String>,
    /// The environment to act in. Without it, this installation's own.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr pair confirm` and `kr pair status`.
#[derive(Args)]
pub struct PairInvitationArguments {
    /// The invitation, as `kr pair invite` named it.
    pub invitation: String,
    /// The environment to act in. Without it, this installation's own.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr pair cancel`.
#[derive(Args)]
pub struct PairCancelArguments {
    /// The invitation, as `kr pair invite` named it.
    pub invitation: String,
    /// Deny the device that answered it, rather than withdrawing the invitation.
    #[arg(long)]
    pub deny: bool,
    /// The environment to act in. Without it, this installation's own.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr bridge`.
///
/// Section 3 names the invocation this command has to answer to exactly: a Windows host runs
/// `wsl.exe --distribution <name> --user <user> --exec <absolute-kr-path> bridge --stdio`, and a
/// container host runs the equivalent against an enrolled container identifier. So `--stdio` is a
/// flag on this command rather than a word of its own, and the other operations are subcommands
/// beside it.
#[derive(Args)]
pub struct BridgeArguments {
    /// Serve this environment on standard input and output.
    #[arg(long)]
    pub stdio: bool,

    /// The environment to serve. Without it, this installation's own.
    #[arg(long)]
    pub environment: Option<String>,

    /// What to do instead of serving a bridge.
    #[command(subcommand)]
    pub command: Option<BridgeCommand>,
}

/// One `kr bridge` operation on this host's enrolled environments.
#[derive(Subcommand)]
pub enum BridgeCommand {
    /// List the enrolled environments from this host's cached inventory.
    ///
    /// The listing reports what was last observed and starts nothing.
    List(BridgeListArguments),
    /// Record an environment this host may reach.
    Enrol(BridgeEnrolArguments),
    /// Remove one enrolled environment and its cached inventory row.
    Forget(BridgeForgetArguments),
    /// Observe one enrolled environment now, optionally starting it.
    Refresh(BridgeRefreshArguments),
}

/// `kr bridge list`.
#[derive(Args)]
pub struct BridgeListArguments {
    /// Report only this access class: `wsl`, `container`, `ssh` or `paired`.
    #[arg(long)]
    pub access: Option<String>,
}

/// `kr bridge enrol`.
#[derive(Args)]
pub struct BridgeEnrolArguments {
    /// How this host reaches it: `wsl`, `container`, `ssh` or `paired`.
    #[arg(long)]
    pub access: String,
    /// The name a person selects this record by. A label, never an identity.
    #[arg(long)]
    pub label: String,
    /// The identity the platform issued: the distribution name, the container identifier, or the
    /// SSH destination. A container's human name is not its identity.
    #[arg(long)]
    pub target: String,
    /// The operating-system user the helper runs as inside the target.
    #[arg(long)]
    pub user: String,
    /// The absolute path of the helper installed in the target.
    #[arg(long)]
    pub helper: String,
    /// Where this environment's clipboard writes go. `terminal` is the one destination there is:
    /// the terminal an attachment is made from, which writes it. Without it, a clipboard write
    /// from a session in this environment reaches nobody.
    #[arg(long)]
    pub clipboard: Option<String>,
    /// The environment identity this record names, when it is already known.
    #[arg(long)]
    pub environment_id: Option<String>,
    /// Ask the destination which environment it is, instead of naming it. The destination has to
    /// be running: asking runs the helper inside it, and enrolment starts nothing.
    #[arg(long)]
    pub probe: bool,
}

/// `kr bridge forget`.
#[derive(Args)]
pub struct BridgeForgetArguments {
    /// The label of the record to remove.
    pub label: String,
}

/// `kr bridge refresh`.
#[derive(Args)]
pub struct BridgeRefreshArguments {
    /// The label of the record to observe.
    pub label: String,
    /// Start the environment when it is stopped. A listing never does; a refresh may.
    #[arg(long)]
    pub start: bool,
}

/// `kr account`.
#[derive(Args)]
pub struct AccountArguments {
    /// What to do.
    #[command(subcommand)]
    pub command: AccountCommand,
}

/// One `kr account` operation.
#[derive(Subcommand)]
pub enum AccountCommand {
    /// Sign this host in to the managed account service, in a browser.
    ///
    /// The control daemon listens on 127.0.0.1:8765 for the browser's answer and keeps the account
    /// it signs in; nothing the daemon holds is ever printed. This command opens the address and
    /// always prints it. On a host with no display, forward the port from the machine that has the
    /// browser (`ssh -L 8765:127.0.0.1:8765 <host>`) and open the printed address there.
    ///
    /// With --storage, it signs in the account at the storage service whose origin this host's
    /// storage.origin names, a service you run, for backup storage and nothing else. It says which
    /// service it signs in at before it opens the browser.
    SignIn(AccountSignArguments),
    /// Sign this host out of the managed account service.
    ///
    /// The control daemon removes the account it holds and asks the service to end the sign-in. It
    /// is refused while a voice call is open on this host, because a call closes under the account
    /// it started under.
    ///
    /// With --storage, it signs out the account at the storage service you run, and leaves the
    /// managed account as it is.
    SignOut(AccountSignArguments),
    /// Show whether this host is signed in to the managed account service, and to which. A host
    /// with an account at a storage service you run shows that account too.
    Show(AccountEnvironmentArguments),
}

/// The environment one `kr account` command acts in.
#[derive(Args)]
pub struct AccountEnvironmentArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// The environment `kr account sign-in` or `kr account sign-out` acts in, and which account.
#[derive(Args)]
pub struct AccountSignArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
    /// Act on the account at the storage service this host's storage.origin names, which you run,
    /// and not on the managed account.
    #[arg(long)]
    pub storage: bool,
}

/// `kr host`.
#[derive(Args)]
pub struct HostArguments {
    /// What to inspect or change.
    #[command(subcommand)]
    pub command: HostCommand,
}

/// One `kr host` operation.
#[derive(Subcommand)]
pub enum HostCommand {
    /// Show or change whether this host keeps itself awake for work it has admitted.
    Power(PowerArguments),
    /// Run the disclosed desktop checks now, in a session's own worker, and show what each found.
    /// With --file the read check reads that file; without it the read check reads nothing and
    /// says so.
    DesktopChecks(DesktopChecksArguments),
    /// Show or choose the shell mode a new session is created in when none is named.
    ShellMode(ShellModeArguments),
    /// Show or choose the push gateways, besides the official one, that a paired device's
    /// notification credential may name.
    PushGateways(PushGatewaysArguments),
    /// Show the terminal applications this host has, and which one a new window opens in.
    Terminal(TerminalArguments),
    /// Show, add, make the default, take out or finish a waiting change to the profile that makes
    /// each new window or tab of one terminal application a session of its own.
    TerminalProfile(TerminalProfileArguments),
    /// Install, show or remove the login item that is meant to start the control daemon when you
    /// log in.
    ///
    /// It is a launch agent file on macOS and an autostart entry on Linux, offered apart from the
    /// headless host `kr host startup` chooses, the shell startup entry and the terminal profile.
    /// `status`, `install` and `remove` start nothing now, and a daemon that is running is never
    /// ended; `start` is the command a Windows login entry runs at logon.
    ///
    /// A daemon that already serves this environment holds its lock, so the login item's daemon
    /// exits. On macOS that login has no desktop host until the other daemon ends and you log in
    /// again; on Linux the other daemon serves desktop workers. macOS 13 and later may list the
    /// item under Login Items, where you can switch it off; kr cannot read that switch. On Linux
    /// the daemon's output goes where your session sends an autostart program's, not to
    /// controller.log, and a desktop setting that edits the file makes kr read it as changed. kr
    /// writes the file where HOME (and XDG_CONFIG_HOME on Linux) point in the shell that runs it,
    /// and the item keeps that shell's runtime and state directories.
    LoginItem(LoginItemArguments),
    /// Show, turn on or turn off lingering for your user on Linux: the setting that keeps your
    /// service manager, and so a daemon started at boot, running while you are signed out.
    ///
    /// With no option it shows the setting and whether this command turned it on. `--enable` runs
    /// `loginctl enable-linger` for your own user, with no `sudo`, and records that it changed the
    /// setting from off to on; where the system refuses it changes nothing and prints the command
    /// for an administrator. `--disable` turns it off only where that record says this command
    /// turned it on, and otherwise changes nothing. Refused for root.
    Linger(LingerArguments),
    /// Show or choose how `kr new` starts this environment's control daemon when none is running.
    Startup(StartupArguments),
    /// Ask this installation's control daemon to stop, wait until it has ended, and say what that
    /// left. No session is stopped: its workers keep running, a local attach keeps working, and the
    /// next daemon finds the sessions again; paired devices' connections close until a daemon runs.
    /// The command refuses where `KR_SESSION` or `KR_ATTACHMENT` is set or a session's worker
    /// says the command runs inside its session; run it in a terminal that is not a KalaReach
    /// session, such as a window of another profile of your terminal program, or an SSH login. An
    /// interrupt after the request has left does not cancel the stop.
    Stop,
    /// Stop this installation's control daemon as `kr host stop` does, and start one the way `kr
    /// new` starts one, under the start that `kr host startup` shows. Where no daemon runs, it
    /// starts one. No session is stopped: its workers keep running, a local attach keeps working,
    /// and the new daemon finds the sessions again.
    ///
    /// Nothing is stopped where no start is chosen, where the program the start runs or its log
    /// cannot be used, or where the daemon was started with arguments, or with other values of the
    /// variables that name where it looks for files, than this command's start gives; the refusal
    /// says what differs, and `kr host stop` still works. The command refuses where `KR_SESSION` or `KR_ATTACHMENT` is set or a session's
    /// worker says the command runs inside its session; run it in a terminal that is not a
    /// KalaReach session, such as a window of another profile of your terminal program, or an SSH
    /// login. The refusal guards against an accident and is no boundary: code that runs as your
    /// account can end the daemon with the platform's own tools, so the command is for the host's
    /// local owner. An interrupt after the request has left does not cancel the stop.
    ///
    /// The standalone start gives the new daemon this shell's whole environment, and later
    /// sessions take their search path, home, user name, language, time zone, temporary folder
    /// and locale from it; a service manager gives its own.
    ///
    /// Exit 0: a control daemon answers after the old one ended (of another generation where the
    /// stopped generation was read) or where none ran, or a holder that did not answer gave way
    /// to a daemon, with nothing stopped or started; the result says what this command started or
    /// asked for, or that it started none, and not whether the daemon that answers is its start.
    /// Exit 3: the host is not set up for the restart, the daemon's launch differs from this
    /// command's start, the daemon could not be reached, or the request could not be made (nothing
    /// was stopped in each of these); or the start could not be set up (after the stop, or where
    /// no daemon ran, or where a holder gave way). Exit 8: the refusal inside a session, or the
    /// daemon's refusal of the host read or of the stop request, in the daemon's own words. Exit 1:
    /// every other failure, among them a daemon or a holder that does not answer or gives no whole
    /// answer, a daemon of another build, a start that failed after the stop, a daemon of the
    /// stopped generation that still answers, and an interrupt; the message says what was stopped
    /// and what was started. With `--json`, a result where a control daemon answers carries
    /// `stop`, `pid`, `unsettled`, `serving` (the process that the daemon's answer states, or
    /// null) and `launched` (what this command started or asked for, or null); a failure carries
    /// `ok` false, `code`, `message` and `exit_code` beside `stop`, `pid` and `unsettled`, no
    /// `serving`, and `launched` as well: null where the command started and asked for nothing,
    /// the kind of start that it started or asked for (with no process), or `unknown` where an
    /// interrupt came while the start ran and the command cannot tell whether its request left.
    /// A failure to find this installation's environment or the daemon's endpoint address
    /// carries `ok` false, `code`, `message` and `exit_code` only.
    ///
    /// The command reads what answers and says what it read and what it did; it gives no verdict
    /// of whose start the daemon that answers is. Where the exchange with the daemon does not
    /// complete, the command starts nothing more, waits up to 30 seconds for a whole one, and says
    /// what it could not read. On macOS, a `launchctl kickstart` that does not answer in time is
    /// reported with the line that the requested daemon may still start; a `launchctl bootstrap`
    /// that does not answer in time is reported
    /// as a failed start without that line.
    Restart,
    /// Show which network and services this host selects, join the service that publishes a
    /// description of itself, or leave it.
    Network(NetworkArguments),
    /// Show what session descriptions offer on this host, turn them on or off, and fetch or stop
    /// fetching the model's files.
    Descriptions(DescriptionsArguments),
    /// Bring this environment's journals that are older than this build migrates forward, once,
    /// while its control daemon is stopped.
    ImportJournals,
    /// Remove this environment's grants rows that this build cannot read and withdraw the live
    /// grants below them, while its control daemon is stopped, or put back the copy of the
    /// registry a repair made. Without `--apply` it lists what it would do and changes nothing.
    RepairGrants(RepairGrantsArguments),
    /// Put a first release into this user's store of releases and make it current. Run it as the
    /// unpacked release's own kr.
    Install(InstallArguments),
    /// Update this host to a newer release: its control daemons are handed over, and every live
    /// session goes on with the release it started from.
    Update(UpdateArguments),
    /// Go back to an older release this host keeps: its control daemons are handed over as an
    /// update hands them over, and every live session goes on with the release it started from.
    Rollback(RollbackArguments),
    /// Show the releases this host keeps, and which one is current.
    Versions,
    /// Show where this installation keeps its runtime files and its state.
    Paths,
    /// Show the machine group an environment records for itself, or take one owner-approved step
    /// that changes it.
    Machine(MachineArguments),
    /// Trust this host's clock again, as its owner.
    Clock(ClockArguments),
    /// Confirm, as the person at this machine, the policy this host holds after it found that
    /// policy restored from an earlier state.
    Policy(PolicyArguments),
}

/// `kr setup`.
#[derive(Args)]
pub struct SetupArguments {
    /// Skip one step: `check`, `path`, `shell`, `startup`, `network`, `login`, `start`, `boot`,
    /// `linger`, `power`, `agents`, `account` or `pair`. May be given more than once.
    #[arg(long = "skip", value_name = "STEP")]
    pub skip: Vec<String>,
    /// Show no opening and ask nothing, and stop before the sign-in and the pairing, which need a
    /// person at the keyboard. It runs the path, the shell, the standalone start, the network, the
    /// start of the daemon now and the agents. The login item, the boot start, lingering and the
    /// stay-awake setting stay off: a run at a terminal takes them. The terminal profile is no step
    /// of setup: `kr host terminal-profile install` adds it. The global `--json` needs it:
    /// `--json` alone is refused, and `--json --yes` does the steps and prints one document.
    #[arg(long)]
    pub yes: bool,
}

/// `kr host policy`.
///
/// A host that finds its authority feed holding a revision above its registry's knows the registry
/// was put back to an earlier state. From then on it refuses every grant but the owner's at this
/// machine, owner devices included, and it carries out again what the feed shows completed.
/// Catching up does not end the refusal: the person at this machine ends it by confirming the
/// policy the host holds, meaning the enrolments, the exclusive management and the bounds the
/// restored state brought back. The command shows what the host holds and confirms it.
#[derive(Args)]
pub struct PolicyArguments {
    /// Confirm the policy this host holds. Nothing in it changes: end what you do not want in force
    /// first, with `kr organisation withdraw`, `kr device revoke` and `kr share revoke`, which need
    /// no confirmation. Ending exclusive management takes an owner device's confirmation, which the
    /// wait refuses, or the terminal's when no owner device is left whose grant could confirm, so
    /// it comes after this command unless the terminal can end it. A host that is exclusively
    /// organisation-managed cannot withdraw its last enrolment until exclusive management has
    /// ended. A host that reads an authority feed refuses the confirmation until a scan of this run
    /// has read the feed through and written what it owes; run the
    /// command again once `kr doctor` no longer says so. It also refuses while a device or share
    /// that a request the feed holds names is live here: the refusal names them, and you revoke
    /// each at this machine with `kr device revoke` or `kr share revoke`. When they are every owner
    /// device, the refusal gives the steps that keep one. A host that cannot reach its feed is
    /// confirmed by taking `authority.origin` out of the configuration document and starting the
    /// daemon again once none of what its list names is live, but it then serves every device an
    /// owner revoked through the feed since the copy that the list does not name until you have
    /// revoked it at this machine: revoke those first.
    #[arg(long, required = true)]
    pub confirm: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr host clock`.
///
/// A host that finds its clock going backwards stops forgetting by it and stops deciding expiring
/// grants against it, and only its owner ends that. A host with no owner yet is confirmed at this
/// terminal; a host with one is confirmed on an owner device.
#[derive(Args)]
pub struct ClockArguments {
    /// Trust the host's clock again. The command shows the time the host reads, and asks the owner
    /// to confirm it is right.
    #[arg(long, required = true)]
    pub establish: bool,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr host machine`.
///
/// A machine group is a random grouping of environments that the owner approves. It grants
/// nothing, and each environment records its own and changes it only by its own step.
#[derive(Args)]
pub struct MachineArguments {
    /// The step to take. Without one, the group the environment records is shown.
    #[command(subcommand)]
    pub command: Option<MachineCommand>,
    /// The environment to act in: one of this host's own, by identifier, or one enrolled for a
    /// process bridge, by identifier or label. Without it, this installation's own. A merge over
    /// several environments takes the option once for each of them. `plan`, `finish` and `undo`
    /// act on the plan, which names its own environments, and take none.
    #[arg(long, global = true)]
    pub environment: Vec<String>,
}

/// One `kr host machine` step.
#[derive(Subcommand)]
pub enum MachineCommand {
    /// Move the environment into a group the owner names.
    Join(MachineJoinArguments),
    /// Take the environment's part in merging its group into another: one step here, or a plan
    /// over several environments that the client keeps until each has its result.
    Merge(MachineMergeArguments),
    /// Move the environment into a fresh group of its own.
    Split(MachineSplitArguments),
    /// Show the merge plan this client keeps, and what each step has come to.
    Plan,
    /// Send each step of the plan that has no result, and say what each came to. A step never
    /// sent is sent under its own action, and one already sent is sent again as it was composed. An
    /// environment that cannot be reached, or cannot yet say what it did, stays pending. A step an
    /// environment answers with an outcome it could not establish stops the command with that
    /// step's action and the record the environment shows; nothing new is sent for it unless
    /// `--after-unknown` names the action.
    Finish(MachineFinishArguments),
    /// Move each environment the plan moved back into the group it left, one step at a time. A
    /// step never sent is given up, and one that may have been taken has to be finished first.
    Undo,
}

/// `kr host machine join`.
#[derive(Args)]
pub struct MachineJoinArguments {
    /// The group to join, by identifier.
    pub group: String,
    /// The record this step is approved against: the group the environment is in and its revision,
    /// as `kr host machine` shows them, written `<group>@<revision>`.
    #[arg(long)]
    pub expect: String,
}

/// `kr host machine merge`.
#[derive(Args)]
pub struct MachineMergeArguments {
    /// The group the environment's group is merged into, by identifier.
    pub into: String,
    /// One step here: the record it is approved against, written `<group>@<revision>`.
    #[arg(long, conflicts_with = "from")]
    pub expect: Option<String>,
    /// A plan over the environments named with `--environment`: the group they are in now, which
    /// each of them has to report, by identifier.
    #[arg(long)]
    pub from: Option<String>,
}

/// `kr host machine finish`.
#[derive(Args)]
pub struct MachineFinishArguments {
    /// Send a step again as a new action after an environment answered the action with an outcome
    /// it could not establish.
    ///
    /// The command shows the earlier action and the environment's record on standard error and
    /// sends the step as a new action, which the environment takes only while its record is still
    /// the one the step was approved against. The new action names no earlier action. Without this,
    /// a step in that state is never sent again under a new action. An action whose environment
    /// refused it, and did not leave its outcome unknown, is not one this follows: nothing is sent
    /// for it.
    #[arg(long, value_name = "ACTION")]
    pub after_unknown: Option<String>,
}

/// `kr host machine split`.
#[derive(Args)]
pub struct MachineSplitArguments {
    /// The record this step is approved against, written `<group>@<revision>`.
    #[arg(long)]
    pub expect: String,
}

/// `kr host install`.
#[derive(Args)]
pub struct InstallArguments {
    /// The unpacked release to install. Without it, the release this kr is part of.
    pub release: Option<PathBuf>,
    /// The store to install into. Without it, this user's own.
    #[arg(long)]
    pub store: Option<PathBuf>,
}

/// `kr host update`.
#[derive(Args)]
pub struct UpdateArguments {
    /// The release archive to update to, `kalareach-<target>-<release>.tar.gz`. Without it, the
    /// update reads the release from the update channel this host's configuration document names,
    /// or, where it names none and this build holds the address of the tester update pointer, from
    /// the archive that the pointer names.
    #[arg(long)]
    pub archive: Option<PathBuf>,
    /// Check the release and what holds an update now, and change nothing.
    #[arg(long)]
    pub check: bool,
    /// Choose whether this host may switch itself to the releases an update channel publishes,
    /// instead of updating: `automatic` is chosen at a terminal outside every session, with the
    /// channel's address in `--source`, and is confirmed by a typed word; `manual` takes the choice
    /// out, and asks for neither.
    #[arg(
        long,
        value_name = "POLICY",
        value_parser = ["automatic", "manual"],
        conflicts_with_all = ["archive", "check"]
    )]
    pub policy: Option<String>,
    /// The update channel's address, for `--policy automatic`: an `https` address, or an `http`
    /// address on this machine, whose `metadata/` and `targets/` folders hold the channel.
    #[arg(long, requires = "policy")]
    pub source: Option<String>,
    /// Update as the automatic update does, for a scheduler of your own: read this host's policy
    /// first and do nothing, with success, unless it is `automatic`; take only a release that
    /// keeps what this host holds; say that nothing was done, with success, where the channel is
    /// out of reach or its metadata has expired, another update runs or waits, or another kr is
    /// the current release's. A release that is refused, a configuration document that cannot be
    /// used (`kr doctor` shows why) and an update that cannot be done exit 1, and a failure that
    /// has an exit of its own keeps it. Each run adds a line to `automatic-update.log` in the
    /// store.
    #[arg(long, conflicts_with_all = ["check", "policy"])]
    pub automatic: bool,
}

/// `kr host rollback`.
#[derive(Args)]
pub struct RollbackArguments {
    /// The release to go back to, `<version>+<commit12>`, as `kr host versions` lists it. Without
    /// it, the release this host was on before its last switch.
    #[arg(long)]
    pub to: Option<String>,
}

/// `kr host network`.
#[derive(Args)]
#[command(group(clap::ArgGroup::new("login_use").args(["join", "proxy_login"]).multiple(true)))]
pub struct NetworkArguments {
    /// Join a service: read the description it publishes of itself and write the relay map, the
    /// discovery servers and the service origins it names into this host's configuration document.
    /// Without it, what the document selects is shown and nothing is fetched. The settings apply
    /// when the control daemon next starts.
    #[arg(long, conflicts_with_all = ["clear", "proxy_login", "proxy_logout"])]
    pub join: bool,
    /// Store the login the proxy named in `network.proxy_url` asks for: the control daemon keeps it
    /// in its secret store and uses it from its next start. It is read from
    /// `--proxy-credential-file`.
    #[arg(
        long,
        conflicts_with_all = ["clear", "proxy_logout"],
        requires = "proxy_credential_file"
    )]
    pub proxy_login: bool,
    /// Remove the stored proxy login. The control daemon that is running keeps the login it
    /// started with.
    #[arg(long, conflicts_with = "clear")]
    pub proxy_logout: bool,
    /// The file that holds the proxy's login as one line, `user:password`. With `--join` it is
    /// given to that one request and kept nowhere.
    #[arg(long, requires = "login_use", value_name = "FILE")]
    pub proxy_credential_file: Option<std::path::PathBuf>,
    /// The origin of the service to join, instead of the KalaReach service: an `https` address with
    /// no path, or an `http` address on this machine. A service you run is verified with `--key`, or
    /// taken on the connection alone with `--unsigned`. A signature covers the origin it was made
    /// for, so name the service by the origin it is configured with.
    #[arg(long, requires = "join", value_name = "ORIGIN")]
    pub service: Option<String>,
    /// The public key a service you run signs its description with, as 43 characters of unpadded
    /// base64url. Its description is read only when it verifies under this key.
    #[arg(
        long,
        requires = "service",
        conflicts_with = "unsigned",
        value_name = "KEY",
        allow_hyphen_values = true
    )]
    pub key: Option<String>,
    /// Take the description of a service you run on the connection alone, with no signature. It is
    /// then as trustworthy as that connection and the service that answered it.
    #[arg(long, requires = "service")]
    pub unsigned: bool,
    /// Take the service's values for the settings a join writes even where this host's document
    /// holds others, which a join otherwise names and leaves alone.
    #[arg(long, requires = "join")]
    pub replace: bool,
    /// Take out the settings a join writes. The rest of the document stays as it is.
    #[arg(long)]
    pub clear: bool,
}

/// `kr host repair-grants`.
#[derive(Args)]
pub struct RepairGrantsArguments {
    /// Make the change. Without it, the command lists what it would do and changes nothing.
    #[arg(long)]
    pub apply: bool,
    /// Put back the copy of the registry that an earlier repair made, given as the path of the
    /// copy file the repair printed.
    #[arg(long, value_name = "COPY")]
    pub undo: Option<std::path::PathBuf>,
}

/// `kr host startup`.
#[derive(Args)]
pub struct StartupArguments {
    /// The way to choose: `service`, which writes this user's service manager a definition of the
    /// daemon that `kr new` then asks it to start, or `standalone`, which has `kr new` start the
    /// daemon itself, detached from the command. Without it, what is chosen is shown and nothing
    /// changes.
    #[arg(long)]
    pub set: Option<String>,
    /// Choose none, so that `kr new` finds no daemon and says what to set up. A service definition
    /// kr wrote is removed, and a daemon that is running keeps running.
    #[arg(long, conflicts_with = "set")]
    pub clear: bool,
    /// With `--set service`: also have the user's service manager start the daemon when that
    /// manager starts, which is at boot where lingering is on and at login otherwise. Linux only.
    /// It is refused for root, and where the host keeps its keys in the system's keyring or has
    /// not chosen where yet. `--clear`, or `--set service` without this, takes it back.
    #[arg(long, requires = "set")]
    pub boot: bool,
}

/// `kr host descriptions`.
#[derive(Args)]
pub struct DescriptionsArguments {
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
    /// Turn session descriptions on.
    #[arg(long, conflicts_with = "off")]
    pub on: bool,
    /// Turn session descriptions off. A fetch that is running is stopped.
    #[arg(long)]
    pub off: bool,
    /// Allow inference while this host is on battery (`on`), or stop it (`off`).
    #[arg(long, value_name = "on|off")]
    pub battery: Option<String>,
    /// Fetch the model's files. The size and where they come from are shown first by running this
    /// command without it, and nothing is fetched until it is given.
    #[arg(long, conflicts_with_all = ["off", "cancel"])]
    pub download: bool,
    /// Stop the fetch that is running, and remove what it wrote.
    #[arg(long)]
    pub cancel: bool,
}

/// `kr host terminal`.
#[derive(Args)]
pub struct TerminalArguments {
    /// The application to prefer, by its identifier. Without it, what this host has and what it
    /// prefers are shown and nothing changes.
    #[arg(long)]
    pub set: Option<String>,
    /// Go back to letting this host choose for itself.
    #[arg(long, conflicts_with = "set")]
    pub clear: bool,
}

/// `kr host terminal-profile`.
///
/// A profile named `KalaReach` in one terminal application's own profile mechanism, whose command
/// is `kr new --attach --or-shell` (Windows Terminal's is `kr new --attach --hold-on-failure`). A
/// window that opens it is a session, and a window where no session can be made is the person's
/// own shell, after one line that says why. It is offered apart from the startup entry `kr shell
/// install` writes, the headless host `kr host startup` chooses and the desktop host's login item:
/// installing one never installs another. An install makes the profile the application's default
/// where every gate holds (the host starts at sign-in, the shell has its startup entry, a trial
/// session of the shell qualified, and the earlier default starts the person's shell), and says the
/// first gate that fails; a removal puts the earlier default back first. Where the application is
/// running, the change waits for it to quit and `apply` makes it.
#[derive(Args)]
pub struct TerminalProfileArguments {
    /// What to do.
    #[command(subcommand)]
    pub command: TerminalProfileCommand,
}

/// One `kr host terminal-profile` step.
#[derive(Subcommand)]
pub enum TerminalProfileCommand {
    /// Show, for each terminal application this platform has a profile for, whether it is
    /// installed and whether the profile is, and what a window opened through it needs to find
    /// ready. Nothing is written.
    Status,
    /// Write the KalaReach profile into one terminal application and make it the application's
    /// default where every gate holds.
    Install(TerminalProfileInstall),
    /// Put the earlier default back, then take out the profiles this command wrote, and only what
    /// it wrote. Where an application is running, the removal waits for it to quit.
    Remove(TerminalProfileRemove),
    /// Make the change that waits for a terminal application to quit, where it has quit. The host
    /// runs this when an application ends; it works from the record alone, and makes the trial
    /// session first where it makes a default.
    Apply,
}

/// `kr host terminal-profile install`.
#[derive(Args)]
pub struct TerminalProfileInstall {
    /// The terminal application, by the identifier `kr host terminal` prints for it, or
    /// `ptyxis`.
    pub terminal: String,
    /// Show what would be written and write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// `kr host terminal-profile remove`.
#[derive(Args)]
pub struct TerminalProfileRemove {
    /// The terminal application whose profile is taken out. Without it, every profile this
    /// command wrote.
    pub terminal: Option<String>,
    /// Show what would be taken out and take out nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// `kr host login-item`.
#[derive(Args)]
pub struct LoginItemArguments {
    /// What to do.
    #[command(subcommand)]
    pub command: LoginItemCommand,
}

/// One `kr host login-item` step.
#[derive(Subcommand)]
pub enum LoginItemCommand {
    /// Show whether the login item is installed, without writing anything.
    Status,
    /// Write the login item, and record it.
    Install,
    /// Take out the login item kr wrote, and only that file.
    Remove,
    /// Start this installation's control daemon through the scheduled task that `kr host startup
    /// --set standalone` registers: the command a Windows login entry runs when you log in.
    ///
    /// It refuses, with nothing claimed or run, where the environment is not this installation's
    /// own, where the account's roots are not the ones this shell has, or where the document does
    /// not choose `standalone`. A daemon that already answers is left as it is. On macOS and Linux
    /// the login item starts the daemon itself and this command is refused.
    Start(LoginItemStart),
}

/// `kr host login-item start`.
#[derive(Args)]
pub struct LoginItemStart {
    /// The environment the entry was written for. Any environment but this installation's own is
    /// refused.
    #[arg(long)]
    pub environment: String,
}

/// `kr host linger`.
#[derive(Args)]
pub struct LingerArguments {
    /// Turn lingering on for your user, where it is off.
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Turn lingering off, only where this command turned it on.
    #[arg(long)]
    pub disable: bool,
}

/// `kr host power`.
#[derive(Args)]
pub struct PowerArguments {
    /// The choice to make: `off`, `mains_only` or `battery_too`. Without it, the current setting
    /// and what it is doing are shown and nothing changes.
    #[arg(long)]
    pub set: Option<String>,
}

/// `kr host desktop-checks`.
#[derive(Args)]
pub struct DesktopChecksArguments {
    /// The file the read check reads.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// The environment.
    #[command(flatten)]
    pub selector: EnvironmentSelector,
}

/// `kr host shell-mode`.
#[derive(Args)]
pub struct ShellModeArguments {
    /// The mode `kr new` creates a session in when it is not given `--shell-mode`: `managed` or
    /// `native_compat`. Without it, the mode in force and where it came from are shown and nothing
    /// changes.
    #[arg(long)]
    pub set: Option<String>,
    /// Remove the choice, so that the product default, `managed`, decides.
    #[arg(long, conflicts_with = "set")]
    pub clear: bool,
}

/// `kr host push-gateways`.
#[derive(Args)]
pub struct PushGatewaysArguments {
    /// The gateways to allow, each an `https` origin, or an `http` origin on a loopback address,
    /// with no path and no trailing slash. The list replaces the one in force. The official
    /// gateway is always allowed and is not listed. A gateway taken out of the list loses the
    /// credentials the host holds for it at once. Without it, the list in force is shown and
    /// nothing changes.
    #[arg(long, num_args = 1.., value_name = "ORIGIN")]
    pub set: Vec<String>,
    /// Remove the list, so that the official gateway is the only one. Credentials held for the
    /// gateways that were listed are let go of.
    #[arg(long, conflicts_with = "set")]
    pub clear: bool,
}

/// Which execution context a new session runs in.
#[derive(Args)]
#[group(multiple = false)]
pub struct Execution {
    /// Run in this host's current desktop. The session closes when that desktop's login ends.
    #[arg(long)]
    pub desktop: bool,
    /// Run in this host's headless user context, which is bound to no desktop and is given none
    /// of a desktop's handles.
    #[arg(long)]
    pub headless: bool,
}

/// `kr shell`.
#[derive(Args)]
pub struct ShellArguments {
    /// What to do.
    #[command(subcommand)]
    pub command: ShellCommand,
}

/// One `kr shell` operation.
#[derive(Subcommand)]
pub enum ShellCommand {
    /// Report the resolved executable, flags, version and integration mode.
    Status(ShellStatusArguments),
    /// Add the marked, guarded entry to this user's own startup configuration.
    Install(ShellInstallArguments),
    /// Delete the marked entry, and nothing else.
    Remove(ShellRemoveArguments),
}

/// `kr shell status`.
#[derive(Args)]
pub struct ShellStatusArguments {
    /// Report one shell rather than every installed package.
    #[arg(long)]
    pub shell: Option<String>,
}

/// `kr shell install`.
#[derive(Args)]
pub struct ShellInstallArguments {
    /// Install the entry for one shell rather than every installed package.
    #[arg(long)]
    pub shell: Option<String>,
    /// Offer the documented session-local bypass for a known auto-wrapper.
    ///
    /// It sets `NSH_NO_WRAP=1` inside KalaReach-created shells only, and changes no other setting.
    #[arg(long)]
    pub nsh_bypass: bool,
    /// Report what would change without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

/// `kr shell remove`.
#[derive(Args)]
pub struct ShellRemoveArguments {
    /// Remove the entry for one shell rather than every shell KalaReach qualifies.
    #[arg(long)]
    pub shell: Option<String>,
    /// Report what would change without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

/// `kr question`.
#[derive(Subcommand)]
pub enum QuestionCommand {
    /// List the questions waiting for an answer.
    List(QuestionListArguments),
    /// Show one question in full, including the application identity the host verified.
    Show(QuestionShowArguments),
    /// Answer one question.
    Answer(QuestionAnswerArguments),
    /// Withdraw one question without answering it.
    Cancel(QuestionCancelArguments),
    /// Show the answers kept on this device, and say of each whether it can still be sent. Nothing
    /// is sent.
    Drafts,
    /// Send one kept answer. Nothing else sends a kept answer.
    Send(QuestionShowArguments),
}

/// `kr question list`.
#[derive(Args)]
pub struct QuestionListArguments {
    /// One session, by display number or identifier. Every session by default.
    #[arg(long)]
    pub session: Option<String>,
    /// Include questions that have already been answered, cancelled or expired.
    #[arg(long)]
    pub include_resolved: bool,
}

/// `kr question show` and `kr question send`.
#[derive(Args)]
pub struct QuestionShowArguments {
    /// The question identifier.
    pub question: String,
}

/// `kr question cancel`.
#[derive(Args)]
pub struct QuestionCancelArguments {
    /// The question identifier.
    pub question: String,
    /// Make a later cancellation after an earlier one whose outcome the host could not establish.
    ///
    /// The command shows that earlier action's receipt and sends a new action that names it and the
    /// revision shown. Without this, the cancellation is sent once, and is never sent again.
    #[arg(long, value_name = "ACTION")]
    pub after_unknown: Option<String>,
}

/// How one question is answered. Exactly one of these is required.
#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct AnswerForm {
    /// Free text, for an `input` question.
    #[arg(long)]
    pub text: Option<String>,
    /// One of the listed choices, for a `select` question.
    #[arg(long)]
    pub choice: Option<String>,
    /// Yes, for a `confirm` question.
    #[arg(long)]
    pub yes: bool,
    /// No, for a `confirm` question.
    #[arg(long)]
    pub no: bool,
    /// Free text instead of the listed choices. Every select and confirm offers it, and it is
    /// never folded into a choice or into yes.
    #[arg(long)]
    pub other: Option<String>,
}

/// `kr question answer`.
#[derive(Args)]
pub struct QuestionAnswerArguments {
    /// The question identifier.
    pub question: String,
    /// The answer.
    #[command(flatten)]
    pub form: AnswerForm,
}

/// `kr skill`.
#[derive(Subcommand)]
pub enum SkillCommand {
    /// Install the skill and register the tool server.
    Install {
        /// Which installation.
        #[command(flatten)]
        arguments: SkillArguments,
        /// Respect user removals and interrupted reinstalls during setup.
        #[arg(long, hide = true)]
        from_setup: bool,
    },
    /// Report what is installed, and what no longer matches what was written.
    Status(SkillArguments),
    /// Undo recorded changes where safe. At user scope, block automatic reinstallation.
    Remove(SkillArguments),
}

/// `kr skill install`, `kr skill status` and `kr skill remove`.
#[derive(Args)]
pub struct SkillArguments {
    /// The agent: codex, claude-code, opencode, gemini-cli, kimi-code-cli or qoder-cli.
    #[arg(long)]
    pub agent: String,
    /// user or project.
    #[arg(long)]
    pub scope: String,
    /// The project directory, for project scope. The working directory by default.
    #[arg(long)]
    pub project_dir: Option<String>,
}

/// `kr agent-tools`.
#[derive(Args)]
pub struct AgentToolsArguments {
    /// Speak the Model Context Protocol over this process's standard input and output.
    #[arg(long)]
    pub stdio: bool,
}

/// `kr agent`.
#[derive(Args)]
pub struct AgentArguments {
    /// What to run.
    #[command(subcommand)]
    pub command: AgentCommand,
}

/// One `kr agent` operation.
#[derive(Subcommand)]
pub enum AgentCommand {
    /// Take one hook call from an agent, read from standard input.
    Hook(AgentHookArguments),
}

/// `kr agent hook`.
#[derive(Args)]
pub struct AgentHookArguments {
    /// The agent that makes the call.
    #[arg(value_enum)]
    pub agent: HookAgent,
}

/// An agent that calls `kr agent hook`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HookAgent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

/// How a new session is presented.
#[derive(Args)]
#[group(multiple = false)]
pub struct Presentation {
    /// Create and attach in this terminal. The default when input and output are terminals.
    #[arg(long)]
    pub attach: bool,
    /// Create a session and open an installed terminal application on it.
    #[arg(long)]
    pub terminal: bool,
    /// Create a session with no local terminal attachment.
    #[arg(long)]
    pub invisible: bool,
}

/// `kr new`.
#[derive(Args)]
pub struct NewArguments {
    /// How the session is presented. These are mutually exclusive.
    #[command(flatten)]
    pub presentation: Presentation,
    /// Which execution context the session runs in. These are mutually exclusive, and this host's
    /// own default is used when neither is given.
    #[command(flatten)]
    pub execution: Execution,
    /// The environment to create in: one of this host's own, by identifier, or an enrolled WSL
    /// distribution or container, by label or identifier. Creating in an enrolled environment
    /// starts it, and its control daemon, when it is stopped.
    #[arg(long)]
    pub environment: Option<String>,
    /// The working directory the root shell starts in. In an enrolled environment it is a path
    /// there, and the user's home there is used when it is absent.
    #[arg(long)]
    pub cwd: Option<String>,
    /// The shell to launch. The environment's configured default is used when this is absent.
    #[arg(long)]
    pub shell: Option<String>,
    /// The shell integration mode: `managed` or `native_compat`.
    ///
    /// `managed` launches a KalaReach-qualified shell package, with empty-prompt Ctrl-D and the
    /// fenced launch. `native_compat` launches the selected stock shell and claims neither, and is
    /// never an automatic fallback. When this is absent the host's own default is used: its
    /// configuration's choice (`kr host shell-mode`), and otherwise `managed`.
    #[arg(long)]
    pub shell_mode: Option<String>,
    /// The palette the session starts with: `light`, `dark`, or `probe` to adopt this terminal's
    /// own foreground and background. The profile default is used when this is absent, and an
    /// invisible session cannot probe because it has no terminal.
    #[arg(long)]
    pub palette: Option<String>,
    /// Which startup files the root shell reads: `host-default`, `interactive` or `login`.
    ///
    /// The host default is login startup on macOS and the interactive startup alone elsewhere,
    /// which is what section 7 states.
    #[arg(long, default_value = "host-default")]
    pub startup: String,
    /// The terminal application `--terminal` opens in, by its identifier.
    ///
    /// The host detects what is installed when this is absent. A named application this host does
    /// not have is `TERMINAL_UNAVAILABLE`, never a different one.
    #[arg(long)]
    pub terminal_app: Option<String>,
    /// Refuse `shell.launch` in this session.
    ///
    /// Everything else a managed session has stays: the editor fence, the empty-prompt end-of-file
    /// gesture and the attributed acceptance. What goes is the one operation that puts text the
    /// person did not type into their editor.
    #[arg(long)]
    pub no_fenced_launch: bool,
    /// Keep the window open when this command fails.
    ///
    /// The failure is printed as it always is, then the command waits for one key before it exits
    /// with the failure's status, so a window opened for this command alone (a terminal profile's)
    /// shows the error rather than closing on it. It waits only when standard input and standard
    /// output are terminals and the output is not `--json`.
    ///
    /// It holds on every ending except its shell's own exit (with any status), a close on request
    /// and a detach. So it holds when the session could not be created or attached, when a signal
    /// ended the shell, when the shell never started, when the worker went, when the desktop login
    /// ended or the host shut down, when the connection to the session ended, when another
    /// attachment took the input lease, and when input may not have reached the session. A detach
    /// is not a failure: the session goes on, and a detach of any origin (Ctrl-D at an empty root
    /// prompt, `kr detach` typed here, `kr detach --attachment` run elsewhere) ends the command at
    /// once, because the command cannot tell where a detach came from.
    #[arg(long)]
    pub hold_on_failure: bool,
    /// End in this account's own shell where no session can be made, after one line that says why.
    ///
    /// For a window whose command is this one alone (a terminal profile's): where this command
    /// cannot make or attach a session, the window is still a terminal. Every ending before the
    /// session exists is the shell, and so is a window that is already inside a session, in the
    /// background or run by root; a window that works says nothing before its first prompt. A
    /// failure after the session was made holds the window for a key as `--hold-on-failure`
    /// does. It takes the place of `--hold-on-failure` and works with `--attach` at a terminal on
    /// macOS and Linux; `--json` refuses it.
    #[arg(long, conflicts_with_all = ["terminal", "invisible"])]
    pub or_shell: bool,
}

impl NewArguments {
    /// Returns the launch profile this invocation asks for.
    ///
    /// # Errors
    ///
    /// Returns a usage failure when `--startup` names none of the three.
    pub fn launch_profile(&self) -> Result<kr_protocol::session::LaunchProfile, crate::CliError> {
        let startup = match self.startup.as_str() {
            "host-default" | "host_default" => kr_protocol::session::ShellStartup::HostDefault,
            "interactive" => kr_protocol::session::ShellStartup::Interactive,
            "login" => kr_protocol::session::ShellStartup::Login,
            _ => {
                return Err(crate::CliError::Usage(Shown::said(
                    "--startup takes host-default, interactive or login",
                )));
            }
        };
        Ok(kr_protocol::session::LaunchProfile {
            startup,
            fenced_launch: !self.no_fenced_launch,
            // Command integrations are configured for the environment rather than per invocation,
            // and a session inherits what that configuration enables.
            command_integrations: Vec::new(),
        })
    }
}

/// `kr attach`.
#[derive(Args)]
pub struct AttachArguments {
    /// The session, by display number or identifier.
    pub session: String,
    /// Do not probe the outer terminal's capabilities. The attachment then watches: the host
    /// changes nothing about this terminal's keyboard and will not let it type, because what its
    /// keys mean was never established.
    #[arg(long)]
    pub no_probe: bool,
    /// Take size ownership for this terminal. Ordinary attach never moves it.
    #[arg(long)]
    pub take_geometry: bool,
    /// Come back to the live screen as soon as the session writes something. Without this a window
    /// scrolled back with Shift and Page Up stays where it was put.
    #[arg(long)]
    pub follow_live: bool,
    /// The environment, when a display number is ambiguous: one of this host's own, by identifier,
    /// or an enrolled WSL distribution or container, by label or identifier, which attaching
    /// starts when it is stopped.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr detach`.
#[derive(Args)]
pub struct DetachArguments {
    /// The attachment to remove. Required outside the attachment's own context.
    #[arg(long)]
    pub attachment: Option<String>,
    /// The session, by display number or identifier.
    pub session: Option<String>,
}

/// `kr close`.
#[derive(Args)]
pub struct CloseArguments {
    /// The session, by display number or identifier. Defaults to the current session.
    pub session: Option<String>,
    /// The environment, when a display number is ambiguous.
    #[arg(long)]
    pub environment: Option<String>,
    /// Make a later close after an earlier one whose outcome the host could not establish.
    ///
    /// The command shows that earlier action's receipt and sends a new action that names it and the
    /// revision shown. Without this, the close is sent once, and is never sent again.
    #[arg(long, value_name = "ACTION")]
    pub after_unknown: Option<String>,
    /// Close every session of the environment that has no attachment and whose shell is at a prompt
    /// with nothing running under it, and has stood for a minute.
    ///
    /// A closed window and a Ctrl-D at an empty prompt each leave such a session. One line says how
    /// many were closed.
    #[arg(long, conflicts_with_all = ["session", "after_unknown"])]
    pub idle: bool,
}

/// `kr list`.
#[derive(Args)]
pub struct ListArguments {
    /// Include sessions that have already closed.
    #[arg(long)]
    pub include_closed: bool,
    /// Restrict the listing to one environment.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr export`.
#[derive(Args)]
pub struct ExportArguments {
    /// The closed session, by display number or identifier.
    pub session: String,
    /// The file to write. It is created new: an existing file, or a link to one, is refused and
    /// never replaced. Its mode is 0600 on Unix; on Windows it takes the access list of the folder
    /// it is in.
    #[arg(long)]
    pub output: PathBuf,
    /// The environment the session is in: one of this host's own, by identifier, or an enrolled
    /// WSL distribution or container, by label or identifier, which an export never starts.
    #[arg(long)]
    pub environment: Option<String>,
    /// The most retained output to read, in bytes. The start of what is retained is kept. The file
    /// holds at most 192 MiB whatever this is, and keeps the start of the output the same way. A
    /// session keeps at most 128 MiB, so 134217728 reads all of it.
    #[arg(long, default_value_t = crate::export::DEFAULT_MAX_BYTES)]
    pub max_bytes: u64,
    /// What to write: the semantic JSON document, or an asciicast recording that plays the output
    /// at the times it was written.
    #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
    pub format: ExportFormat,
}

/// What `kr export` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    /// One JSON document: the session, its closure, and the output as pieces with their cursors and
    /// the time each was written.
    Json,
    /// An asciicast v2 recording of the output, with the omissions declared in its header.
    Asciicast,
}

/// `kr status`.
#[derive(Args)]
pub struct StatusArguments {
    /// The session, by display number or identifier. Defaults to the current session.
    pub session: Option<String>,
    /// The environment, when a display number is ambiguous.
    #[arg(long)]
    pub environment: Option<String>,
}

/// `kr wait`.
#[derive(Args)]
pub struct WaitArguments {
    /// The session whose command to wait for, by display number or identifier. It is looked for in
    /// the environment this command runs in.
    pub session: String,
    /// How long to wait: a whole number and `s`, `m` or `h`, from `1s` to `24h`. Ten minutes when
    /// not given.
    #[arg(long, value_name = "TIME")]
    pub timeout: Option<String>,
}

/// `kr doctor`.
#[derive(Args)]
pub struct DoctorArguments {
    /// Print every check's evidence, including the checks that passed. Without it, only a check
    /// that did not pass shows its evidence.
    #[arg(long)]
    pub verbose: bool,
    /// Write a support bundle to this path: software versions, capabilities, the diagnostics and
    /// redacted errors, as one archive.
    #[arg(long, value_name = "PATH")]
    pub bundle: Option<PathBuf>,
    /// Add the content-bearing diagnostic export to the bundle: each session's shell, working
    /// directory and closure, with the credentials the rules find taken out and every private
    /// session left out. The command prints that content in full, with a digest, before it writes
    /// anything. At a terminal it then asks; anywhere else it needs `--preview` first and then
    /// `--confirm-content`.
    #[arg(long, requires = "bundle")]
    pub include_content: bool,
    /// Print the content export and its digest, and write nothing.
    #[arg(long, requires = "include_content", conflicts_with = "confirm_content")]
    pub preview: bool,
    /// Write the content export only when it has this digest, the one `--preview` printed. The
    /// command prints the content again as it writes, and refuses if it is not the same.
    #[arg(long, value_name = "DIGEST", requires = "include_content")]
    pub confirm_content: Option<String>,
    /// Leave this session out of the content export, by identifier. Repeat for more. Give the same
    /// ones to `--preview` and `--confirm-content`.
    #[arg(long, value_name = "SESSION", requires = "include_content")]
    pub exclude_session: Vec<String>,
}

impl Execution {
    /// Returns the execution context this command asked for, or none for the host's own default.
    ///
    /// The presentation is not an input. Where a session is shown and where its processes run are
    /// different questions, and `--invisible` answers only the first.
    #[must_use]
    pub const fn chosen(&self) -> Option<kr_protocol::identity::WorkerProfile> {
        if self.desktop {
            return Some(kr_protocol::identity::WorkerProfile::DesktopBound);
        }
        if self.headless {
            return Some(kr_protocol::identity::WorkerProfile::HeadlessUser);
        }
        None
    }
}

impl Presentation {
    /// Resolves the presentation, defaulting to attaching when this is a terminal.
    ///
    /// The three flags are mutually exclusive, and a command whose input and output are not
    /// terminals has to say which presentation it wants rather than being given one.
    ///
    /// # Errors
    ///
    /// Returns a usage failure when no presentation was given and none can be inferred.
    pub fn resolve(
        &self,
        stdio_is_terminal: bool,
    ) -> crate::error::Result<kr_protocol::session::Presentation> {
        if self.terminal {
            return Ok(kr_protocol::session::Presentation::Terminal);
        }
        if self.invisible {
            return Ok(kr_protocol::session::Presentation::Invisible);
        }
        if self.attach {
            return Ok(kr_protocol::session::Presentation::Attach);
        }
        if stdio_is_terminal {
            Ok(kr_protocol::session::Presentation::Attach)
        } else {
            Err(crate::error::CliError::Usage(Shown::said(
                "choose --attach, --terminal or --invisible: standard input and output are not terminals",
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    #[test]
    fn the_definitions_are_consistent() {
        Cli::command().debug_assert();
    }

    /// KR-REQ-07.50: the standard `--help` is answered by the command and by every subcommand at
    /// every depth, and `--version` by the command; each answer is a report that exits with zero,
    /// while a command line that is wrong exits with something else.
    #[test]
    fn help_and_version_are_answered_everywhere() {
        // Every command path the parser knows, from the command itself down.
        let mut paths: Vec<Vec<String>> = Vec::new();
        let mut waiting = vec![(vec!["kr".to_owned()], Cli::command())];
        while let Some((path, command)) = waiting.pop() {
            for subcommand in command.get_subcommands() {
                let mut deeper = path.clone();
                deeper.push(subcommand.get_name().to_owned());
                waiting.push((deeper, subcommand.clone()));
            }
            paths.push(path);
        }
        assert!(
            paths.len() > 8,
            "the walk reached the subcommands: {paths:?}"
        );
        for path in &paths {
            let mut asked = path.clone();
            asked.push("--help".to_owned());
            let Err(answer) = Cli::try_parse_from(&asked) else {
                panic!("help is a report, not a command");
            };
            assert_eq!(
                answer.kind(),
                clap::error::ErrorKind::DisplayHelp,
                "{asked:?}"
            );
            assert_eq!(answer.exit_code(), 0, "{asked:?}");
        }
        let Err(answer) = Cli::try_parse_from(["kr", "--version"]) else {
            panic!("a report");
        };
        assert_eq!(answer.kind(), clap::error::ErrorKind::DisplayVersion);
        assert_eq!(answer.exit_code(), 0);
        // A command line that is wrong is a failure, and exits with something other than zero.
        let Err(wrong) = Cli::try_parse_from(["kr", "new", "--no-such-option"]) else {
            panic!("refused");
        };
        assert_ne!(wrong.exit_code(), 0);
    }

    #[test]
    fn only_the_long_help_for_wait_explains_its_exit_code() {
        let note = "`kr wait` exits with 0 when it prints the status, even if the command failed.";
        let shows_note = |words: &[&str]| {
            let Err(answer) = Cli::try_parse_from(words.iter().copied()) else {
                panic!("expected help");
            };
            assert_eq!(answer.kind(), clap::error::ErrorKind::DisplayHelp);
            let help = crate::shown::help(&answer).expect("help");
            help.as_str()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains(note)
        };
        assert!(shows_note(&["kr", "wait", "--help"]));
        assert!(!shows_note(&["kr", "wait", "-h"]));
        assert!(!shows_note(&["kr", "--help"]));
        assert!(!shows_note(&["kr", "-h"]));
    }

    /// KR-REQ-07.50: `--json` is one option of the whole command line, so every subcommand has it.
    #[test]
    fn json_is_an_option_of_every_subcommand() {
        let command = Cli::command();
        let json = command
            .get_arguments()
            .find(|argument| argument.get_id() == "json")
            .expect("the command line has --json");
        assert!(json.is_global_set(), "and it is global");
        let names: Vec<&str> = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .collect();
        assert!(
            [
                "new", "attach", "detach", "close", "list", "status", "doctor"
            ]
            .iter()
            .all(|name| names.contains(name)),
            "{names:?}"
        );
    }

    #[test]
    fn every_command_has_its_documented_short_form() {
        for (long, short) in [
            ("new", "n"),
            ("attach", "a"),
            ("detach", "d"),
            ("close", "c"),
            ("list", "l"),
            ("status", "s"),
        ] {
            let parsed = Cli::try_parse_from(["kr", short, "1"])
                .or_else(|_| Cli::try_parse_from(["kr", short]))
                .unwrap_or_else(|error| panic!("{short} parses: {error}"));
            let full = Cli::try_parse_from(["kr", long, "1"])
                .or_else(|_| Cli::try_parse_from(["kr", long]))
                .unwrap_or_else(|error| panic!("{long} parses: {error}"));
            assert_eq!(
                std::mem::discriminant(&parsed.command),
                std::mem::discriminant(&full.command),
                "{short} is {long}"
            );
        }
    }

    /// KR-REQ-07.05: `--attach`, `--terminal` and `--invisible` exclude one another.
    #[test]
    fn the_presentation_flags_are_mutually_exclusive() {
        assert!(Cli::try_parse_from(["kr", "new", "--attach", "--terminal"]).is_err());
        assert!(Cli::try_parse_from(["kr", "new", "--attach", "--invisible"]).is_err());
        assert!(Cli::try_parse_from(["kr", "new", "--terminal", "--invisible"]).is_err());
        assert!(Cli::try_parse_from(["kr", "new", "--invisible"]).is_ok());
    }

    /// A service's public key is unpadded base64url, whose alphabet has `-`, so one key in
    /// sixty-four starts with it. `--key` takes it as its value and not as an option.
    #[test]
    fn a_public_key_that_starts_with_a_hyphen_is_the_value_of_key() {
        let key = format!("-{}", "A".repeat(42));
        let all = [
            "kr",
            "host",
            "network",
            "--join",
            "--service",
            "https://service.example.test",
            "--key",
            key.as_str(),
        ];
        assert!(Cli::try_parse_from(all).is_ok());
    }

    /// KR-REQ-07.50: a literal `--` ends option parsing, so what follows it is an argument even
    /// when it looks like an option.
    #[test]
    fn a_terminator_ends_option_parsing() {
        let parsed =
            Cli::try_parse_from(["kr", "attach", "--", "--not-an-option"]).expect("parses");
        let Command::Attach(arguments) = parsed.command else {
            panic!("attach");
        };
        assert_eq!(arguments.session, "--not-an-option");
    }

    /// KR-REQ-07.05: with standard input and output on a terminal the default is `--attach`, and
    /// without one a presentation has to be named.
    #[test]
    fn a_presentation_is_required_without_a_terminal() {
        let parsed = Cli::try_parse_from(["kr", "new"]).expect("parses");
        let Command::New(arguments) = parsed.command else {
            panic!("new");
        };
        assert!(arguments.presentation.resolve(false).is_err());
        assert_eq!(
            arguments.presentation.resolve(true).expect("defaults"),
            kr_protocol::session::Presentation::Attach
        );
    }

    /// KR-REQ-07.06: `--desktop` or `--headless` chooses where a session runs, apart from how it
    /// is presented, and a session runs in one of them.
    #[test]
    fn the_execution_context_is_chosen_separately_from_the_presentation() {
        let parsed = Cli::try_parse_from(["kr", "new", "--invisible"]).expect("parses");
        let Command::New(arguments) = parsed.command else {
            panic!("new");
        };
        assert!(
            arguments.execution.chosen().is_none(),
            "an invisible session takes this host's own execution context, not a headless one"
        );

        let parsed =
            Cli::try_parse_from(["kr", "new", "--invisible", "--desktop"]).expect("parses");
        let Command::New(arguments) = parsed.command else {
            panic!("new");
        };
        assert_eq!(
            arguments.execution.chosen(),
            Some(kr_protocol::identity::WorkerProfile::DesktopBound),
            "the two flags are about different things and combine"
        );
        assert_eq!(
            arguments
                .presentation
                .resolve(false)
                .expect("a presentation was given"),
            kr_protocol::session::Presentation::Invisible
        );

        assert!(
            Cli::try_parse_from(["kr", "new", "--desktop", "--headless"]).is_err(),
            "a session runs in one execution context"
        );
    }

    #[test]
    fn the_power_setting_is_shown_without_an_argument_and_changed_with_one() {
        let parsed = Cli::try_parse_from(["kr", "host", "power"]).expect("parses");
        let Command::Host(arguments) = parsed.command else {
            panic!("host");
        };
        let HostCommand::Power(power) = arguments.command else {
            panic!("power");
        };
        assert!(power.set.is_none(), "showing the setting changes nothing");

        let parsed =
            Cli::try_parse_from(["kr", "host", "power", "--set", "mains_only"]).expect("parses");
        let Command::Host(arguments) = parsed.command else {
            panic!("host");
        };
        let HostCommand::Power(power) = arguments.command else {
            panic!("power");
        };
        assert_eq!(power.set.as_deref(), Some("mains_only"));
    }

    /// KR-REQ-07.12: how the control daemon is started is shown with no argument, chosen with
    /// `--set` and cleared with `--clear`, and the last two are not one request.
    #[test]
    fn the_startup_is_shown_set_and_cleared() {
        let startup = |arguments: &[&str]| {
            let parsed = Cli::try_parse_from(arguments).expect("parses");
            let Command::Host(arguments) = parsed.command else {
                panic!("host");
            };
            let HostCommand::Startup(startup) = arguments.command else {
                panic!("startup");
            };
            startup
        };
        let shown = startup(&["kr", "host", "startup"]);
        assert!(
            shown.set.is_none() && !shown.clear,
            "showing it changes nothing"
        );
        let chosen = startup(&["kr", "host", "startup", "--set", "standalone"]);
        assert_eq!(chosen.set.as_deref(), Some("standalone"));
        assert!(startup(&["kr", "host", "startup", "--clear"]).clear);
        assert!(
            Cli::try_parse_from(["kr", "host", "startup", "--set", "standalone", "--clear"])
                .is_err(),
            "choosing one and clearing it are not one request"
        );
    }

    /// `kr host terminal` with no option changes nothing, `--set` names a terminal, `--clear`
    /// clears the preference, and naming one while clearing it is not one request.
    #[test]
    fn the_terminal_preference_is_shown_set_and_cleared() {
        let parsed = Cli::try_parse_from(["kr", "host", "terminal"]).expect("parses");
        let Command::Host(arguments) = parsed.command else {
            panic!("host");
        };
        let HostCommand::Terminal(terminal) = arguments.command else {
            panic!("terminal");
        };
        assert!(terminal.set.is_none() && !terminal.clear);

        let parsed =
            Cli::try_parse_from(["kr", "host", "terminal", "--set", "iterm2"]).expect("parses");
        let Command::Host(arguments) = parsed.command else {
            panic!("host");
        };
        let HostCommand::Terminal(terminal) = arguments.command else {
            panic!("terminal");
        };
        assert_eq!(terminal.set.as_deref(), Some("iterm2"));

        let parsed = Cli::try_parse_from(["kr", "host", "terminal", "--clear"]).expect("parses");
        let Command::Host(arguments) = parsed.command else {
            panic!("host");
        };
        let HostCommand::Terminal(terminal) = arguments.command else {
            panic!("terminal");
        };
        assert!(terminal.clear && terminal.set.is_none());

        assert!(
            Cli::try_parse_from(["kr", "host", "terminal", "--set", "iterm2", "--clear"]).is_err(),
            "naming one and clearing it are not one request"
        );
    }

    /// KR-REQ-07.06: `--environment`, `--cwd` and `--shell` select the environment, the working
    /// directory and the shell of the session, each taken as given, alongside the execution
    /// context and the presentation.
    #[test]
    fn the_environment_directory_and_shell_are_selected_on_the_command_line() {
        let environment = "01234567-89ab-4def-8123-456789abcdef";
        let parsed = Cli::try_parse_from([
            "kr",
            "new",
            "--invisible",
            "--headless",
            "--environment",
            environment,
            "--cwd",
            "/srv/a directory; with $(punctuation)",
            "--shell",
            "zsh",
        ])
        .expect("parses");
        let Command::New(arguments) = parsed.command else {
            panic!("new");
        };
        assert_eq!(arguments.environment.as_deref(), Some(environment));
        assert_eq!(
            arguments.cwd.as_deref(),
            Some("/srv/a directory; with $(punctuation)"),
            "a path is one argument, never text to be interpreted"
        );
        assert_eq!(arguments.shell.as_deref(), Some("zsh"));
        assert_eq!(
            arguments.execution.chosen(),
            Some(kr_protocol::identity::WorkerProfile::HeadlessUser)
        );
        assert_eq!(
            arguments
                .presentation
                .resolve(false)
                .expect("a presentation was given"),
            kr_protocol::session::Presentation::Invisible
        );
    }

    /// A person at a terminal, who is not in a session and is not root.
    const PERSON: Surroundings = Surroundings {
        at_a_terminal: true,
        in_the_background: false,
        in_a_session: false,
        as_root: false,
    };

    /// The words of a run whose line is `kr` and then `line`.
    fn typed(line: &[&str]) -> Vec<std::ffi::OsString> {
        std::iter::once("kr")
            .chain(line.iter().copied())
            .map(std::ffi::OsString::from)
            .collect()
    }

    fn read(line: &[&str], here: Surroundings) -> Result<Vec<std::ffi::OsString>, &'static str> {
        parser_words(typed(line), here)
    }

    /// A bare `kr` reads as the line of `kr new` where a person is at a terminal, so a person starts
    /// a session by typing `kr`. Anywhere else it is a line that lacks a command, and no other line
    /// reads as anything but what it says: `kr --json` alone is refused. The first word is not
    /// read, so a line of one word is rewritten whatever that word is, an empty one included.
    #[test]
    fn a_bare_kr_is_kr_new_at_a_terminal_and_a_missing_command_anywhere_else() {
        let matches =
            |words: Vec<std::ffi::OsString>| Cli::command().try_get_matches_from(words).ok();

        // At a terminal the parsed value of `kr` is the parsed value of `kr new`.
        let bare = read(&[], PERSON).expect("a bare kr at a terminal is read");
        assert_eq!(bare, ["kr", "new"]);
        assert!(
            matches(bare.clone()).is_some(),
            "a bare kr at a terminal parses"
        );
        assert_eq!(matches(bare.clone()), matches(typed(&["new"])));
        assert!(matches!(
            Cli::try_parse_from(bare).map(|cli| cli.command),
            Ok(Command::New(_))
        ));
        for first in ["", "kalareach", "list"] {
            let renamed = parser_words([std::ffi::OsString::from(first)], PERSON)
                .expect("a line of one word is read");
            assert_eq!(renamed, [first, "new"]);
            assert!(
                matches!(
                    Cli::try_parse_from(renamed).map(|cli| cli.command),
                    Ok(Command::New(_))
                ),
                "a first word of {first:?} is not read"
            );
        }

        // Where a person is not at a terminal it is the line that lacks a command it always was,
        // and the parser itself still asks for one.
        let away = Surroundings {
            at_a_terminal: false,
            ..PERSON
        };
        assert_eq!(read(&[], away).expect("read as typed"), ["kr"]);
        assert!(Cli::try_parse_from(typed(&[])).is_err());

        // No other line is read differently, at a terminal or away from one.
        let lines: [&[&str]; 4] = [
            &["--json"],
            &["list"],
            &["new", "--invisible"],
            &["--version"],
        ];
        for line in lines {
            for here in [PERSON, away] {
                assert_eq!(
                    read(line, here).expect("read as typed"),
                    typed(line),
                    "kr {}",
                    line.join(" ")
                );
            }
        }
        assert!(
            Cli::try_parse_from(read(&["--json"], PERSON).expect("read as typed")).is_err(),
            "kr --json alone is still refused at a terminal"
        );

        // `kr ""` is a line of two words, the second of them empty: it is no bare line, so it is read
        // as typed at a terminal and away from one, and the parser refuses it.
        for here in [PERSON, away] {
            let line = read(&[""], here).expect("read as typed");
            assert_eq!(line, typed(&[""]), "an empty word is not a missing command");
            assert!(
                Cli::try_parse_from(line).is_err(),
                "kr with one empty word is refused"
            );
        }
    }

    /// The bare form refuses inside a session and for the root account, with one sentence that names
    /// `kr new`; the explicit `kr new` and every line away from a terminal are read as before.
    #[test]
    fn a_bare_kr_inside_a_session_or_as_root_is_refused_and_kr_new_is_not() {
        let inside = Surroundings {
            in_a_session: true,
            ..PERSON
        };
        let root = Surroundings {
            as_root: true,
            ..PERSON
        };
        assert_eq!(
            read(&[], inside),
            Err("You are in a KalaReach session. To start another one, run `kr new`.")
        );
        assert_eq!(
            read(&[], root),
            Err("`kr` alone starts no session for the root account. Run `kr new` if you mean it.")
        );
        assert_eq!(
            read(
                &[],
                Surroundings {
                    as_root: true,
                    ..inside
                }
            ),
            read(&[], inside),
            "in a session and root is refused for the session"
        );

        for here in [inside, root] {
            assert_eq!(
                read(&["new"], here).expect("read as typed"),
                typed(&["new"]),
                "kr new is read as typed"
            );
            let away = Surroundings {
                at_a_terminal: false,
                ..here
            };
            assert_eq!(
                read(&[], away).expect("read as typed"),
                typed(&[]),
                "away from a terminal the line is the usage mistake it always was"
            );
        }
    }

    /// Only an answer that another process group holds the terminal's foreground stops the bare form:
    /// where the question itself fails, the terminal is not the process's controlling terminal and
    /// job control cannot stop an attachment there.
    #[cfg(unix)]
    #[test]
    fn a_bare_kr_in_the_background_of_its_terminal_is_a_missing_command() {
        use rustix::process::Pid;

        let own = Pid::from_raw(4242).expect("a process group");
        let other = Pid::from_raw(4243).expect("a process group");
        assert!(!another_group_holds_the_foreground(Ok(own), own));
        assert!(another_group_holds_the_foreground(Ok(other), own));
        assert!(!another_group_holds_the_foreground(
            Err(rustix::io::Errno::NOTTY),
            own
        ));

        let background = Surroundings {
            in_the_background: true,
            ..PERSON
        };
        assert_eq!(
            read(&[], background).expect("read as typed"),
            typed(&[]),
            "kr in the background of its terminal is the line that lacks a command"
        );
    }

    /// The handover to the store's release passes the words the parser took, not a second reading:
    /// a bare `kr` that a person puts into the background while the release is admitted is handed
    /// over as `kr new`, as the parser read it, because the terminal is not asked again.
    #[test]
    fn the_words_the_parser_took_are_the_words_the_handover_passes() {
        let cell = std::sync::OnceLock::new();
        let asked = std::cell::Cell::new(0_usize);
        let in_the_foreground = || {
            asked.set(asked.get() + 1);
            parser_words(typed(&[]), PERSON)
        };
        let in_the_background = || {
            asked.set(asked.get() + 1);
            parser_words(
                typed(&[]),
                Surroundings {
                    in_the_background: true,
                    ..PERSON
                },
            )
        };

        let parsed = held_words(&cell, in_the_foreground);
        assert_eq!(parsed, Ok(typed(&["new"])), "the parser read kr new");
        let handed = held_words(&cell, in_the_background);
        assert_eq!(
            handed, parsed,
            "the handover passes the words that were read"
        );
        assert_eq!(asked.get(), 1, "the terminal was asked once");
    }

    /// KR-REQ-07.50: `--json` is accepted before and after the subcommand.
    #[test]
    fn json_is_available_on_every_command() {
        let parsed = Cli::try_parse_from(["kr", "list", "--json"]).expect("parses");
        assert!(parsed.json);
        let parsed = Cli::try_parse_from(["kr", "--json", "doctor"]).expect("parses");
        assert!(parsed.json);
    }
}
