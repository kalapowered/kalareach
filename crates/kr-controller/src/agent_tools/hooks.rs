//! The hook elements an agent's settings carry, so that the host learns that an agent waits.
//!
//! An agent runs a command at its own events. This host adds ONE element for each event of the
//! agent's table (`CLAUDE_CODE_EVENTS`, `CODEX_EVENTS`) to the person's settings file for that
//! agent (`settings.json` of Claude Code, `hooks.json` of Codex), and each element runs `kr agent hook`
//! through one fixed shell line (`COMMAND_FORM`). The line names the absolute stable path of `kr`,
//! discards what the program prints, prints the fixed text `{}` and exits 0, whatever the program
//! did and also where it is not there or is an older release that does not know the subcommand,
//! so that no agent reads a failure or a word of this host as a request to block, allow or answer
//! what it was doing. The line is a stable interface: it lives in the person's own file, so a
//! later release finds its older elements by the digest it recorded and replaces them in place.
//!
//! What an element is: a command that the agent runs with the agent's own rights, at each of its
//! events. An update or a rollback changes the program that the line runs, with no new consent from
//! the person, and code under the same account that can replace that program or edit the settings
//! file decides what the hook does.
//!
//! The settings file is the person's. An operation reads it once, makes every edit on that text,
//! notes what it is about to write in the record, and replaces the file only if the file is still
//! exactly the bytes it read (same file, same owner, same mode): a save by the agent or the person
//! in between makes it read and plan again, three times at most, and then it writes nothing. Every
//! other hook, matcher and time limit in the file is kept byte for byte, and so is the file's access
//! mode. Every refusal of this layer stops the hooks alone: no element is written, changed or
//! removed, and the words say what was not written and why. A refusal is made for a link, a file
//! that is not a regular file or is larger than the limit, a file that cannot be read, that
//! carries an access control list or another owner, or that is not a JSON document this host can
//! edit exactly; for an element that runs `kr agent hook` and that this host did not write, for
//! more than one element that equals one this host wrote, and for a program path that another
//! account could replace.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use kr_ipc::install::{Program, Store};
use kr_protocol::scalars::Digest256;
use kr_protocol::skill::{AgentTarget, AgentToolsParams, ChangeOperation, InstallScope};
use serde_json::Value;

use super::{
    ControllerError, InstallationRecord, Installer, PRIVATE, Result, digest_of, display,
    guard_access_controls, merge, names_path, same_target, under,
};
use crate::catalogue::files::{WriteFailure, write_atomically_reporting};
use crate::catalogue::native_bridge::json;

/// The events whose hook this host installs for Claude Code, each with the time limit, in seconds,
/// that its element carries: the session's end is cut at 1 second and every other event at 5.
///
/// This is the one place that names the hooked events, and it holds exactly the events that the
/// hook command maps to a state: a notice is not one, so no hook runs for it. Codex gets a table
/// of its own.
///
/// A live run of the agent drove `PermissionRequest`, `PostToolUse`, `UserPromptSubmit`, `Stop`,
/// `Interrupt` and `SessionEnd`. The five marked `not driven` are events the agent lists but that
/// no run has made fire yet.
const CLAUDE_CODE_EVENTS: &[(&str, u32)] = &[
    ("PermissionRequest", 5),
    // Not driven.
    ("PermissionDenied", 5),
    ("PostToolUse", 5),
    // Not driven.
    ("PostToolUseFailure", 5),
    // Not driven.
    ("Elicitation", 5),
    // Not driven.
    ("ElicitationResult", 5),
    ("UserPromptSubmit", 5),
    ("Stop", 5),
    ("Interrupt", 5),
    // Not driven.
    ("StopFailure", 5),
    ("SessionEnd", 1),
];

/// The events whose hook this host installs for Codex, each with its time limit in seconds. A live
/// run of the agent drove all five. Codex sends no notice and no session end.
const CODEX_EVENTS: &[(&str, u32)] = &[
    ("PermissionRequest", 5),
    ("PostToolUse", 5),
    ("UserPromptSubmit", 5),
    ("Stop", 5),
    ("Interrupt", 5),
];

/// The names of the events whose hook this host installs for `agent` at the user scope, in the
/// order of its table, on every system. The cases that hold the table to the hook command's own
/// table read it.
#[cfg(feature = "testing")]
#[must_use]
pub fn hooked_events(agent: AgentTarget) -> Vec<&'static str> {
    let table: &[(&str, u32)] = match agent {
        AgentTarget::ClaudeCode => CLAUDE_CODE_EVENTS,
        AgentTarget::Codex => CODEX_EVENTS,
        _ => &[],
    };
    table.iter().map(|(name, _)| *name).collect()
}

/// What the person does after an installation wrote or changed Codex's hook elements: Codex runs a
/// new or changed hook only after the person trusts it. It is a thing to do and not a gap of the
/// installation: the trust is Codex's own record, and this host does not read it.
const CODEX_TRUST: &str = "Codex runs new or changed hooks only after you trust them: start \
                           Codex once, review them at 'Hooks need review', and then choose \
                           'Trust all and continue'; a later change of the hook line asks for that \
                           trust again";

/// What the hook layer tells the person after an installation: what is not finished, and what the
/// person does next. A refusal of the layer is the first; the trust that Codex asks for is the
/// second, because the installation is complete without it.
#[derive(Debug, Default)]
pub(super) struct HookNotes {
    pub(super) unresolved: Vec<String>,
    pub(super) next_steps: Vec<String>,
}

/// The line each element runs, with the absolute path of `kr` and the agent's word filled in.
///
/// An absolute shell path, the absolute stable path of `kr`, no word taken from the environment.
/// The program's output and error stream go to `/dev/null`, so nothing it prints reaches the agent:
/// an agent reads what a hook prints at a prompt's submit as context and at a permission request,
/// an elicitation and a turn's end as an answer. The line prints the fixed text `{}` itself, with
/// its own error stream closed, and ends with `exit 0` whatever the program did. This text is
/// written into files this host does not own.
const COMMAND_FORM: &str =
    "/bin/sh -c \"'{program}' agent hook {agent} >/dev/null 2>&1; echo '{}' 2>/dev/null; exit 0\"";

/// The characters a program path may hold in the line: none that a shell reads as more than itself.
const PATH_CHARACTERS: &str = "/._+@ -";

/// What an entry says of the members that its element made.
const NEW_ARRAY: &str = " (new array)";
const NEW_OBJECT_AND_ARRAY: &str = " (new hooks object and array)";

/// The largest settings file this host reads, in bytes. The limit is enforced during the read.
const SETTINGS_LIMIT: u64 = 4 * 1024 * 1024;

/// How many times an operation starts again from its read when the file changed under it.
const ATTEMPTS: usize = 3;

/// What follows a refusal of the hooks where no element of this host stands in the file: what is
/// not there, and what the person can do. Where earlier elements stand, `HOOKS_UNCHANGED` says
/// that they keep running.
const HOOKS_UNWRITTEN: &str = "no hook element is written, so the phone hears nothing of this \
                               agent's waits, until this is changed and `kr skill install` runs again";

/// What follows a refusal of the hooks where elements of this host already stand: they stay and
/// run, and nothing is changed or added.
const HOOKS_UNCHANGED: &str = "the hook elements this host wrote there stand and keep running, \
                               and none is changed or added until this is changed and `kr skill \
                               install` runs again";

/// The settings file that holds an agent's hook elements and the events hooked in it.
#[derive(Clone, Debug)]
pub(super) struct HookDocument {
    pub(super) path: PathBuf,
    pub(super) events: &'static [(&'static str, u32)],
    /// The agent's word in the line.
    pub(super) agent: &'static str,
}

/// Returns where the hook elements of `agent` go, and which events, or `None` where this host
/// writes none: every other agent, a project's settings (a file other people share must not name a
/// path of this machine) and every system but a Unix one.
pub(super) fn document_for(
    home: &Path,
    agent: AgentTarget,
    scope: InstallScope,
) -> Option<HookDocument> {
    if cfg!(not(unix)) {
        return None;
    }
    match (agent, scope) {
        (AgentTarget::ClaudeCode, InstallScope::User) => Some(HookDocument {
            path: under(home, &[".claude", "settings.json"]),
            events: CLAUDE_CODE_EVENTS,
            agent: "claude-code",
        }),
        // Codex keeps its user configuration, and so its hooks, in `~/.codex`.
        (AgentTarget::Codex, InstallScope::User) => Some(HookDocument {
            path: under(home, &[".codex", "hooks.json"]),
            events: CODEX_EVENTS,
            agent: "codex",
        }),
        _ => None,
    }
}

/// The name an entry gives an event: `hooks.<event>`, and what the element made when it was added.
fn entry_name(event: &str, created: usize) -> String {
    let made = match created {
        0 => "",
        1 => NEW_ARRAY,
        _ => NEW_OBJECT_AND_ARRAY,
    };
    format!("hooks.{event}{made}")
}

/// Returns the event and the count of members made, when `entry` names a hook element.
pub(super) fn parse_entry(entry: &str) -> Option<(&str, usize)> {
    let rest = entry.strip_prefix("hooks.")?;
    for (suffix, created) in [(NEW_OBJECT_AND_ARRAY, 2), (NEW_ARRAY, 1)] {
        if let Some(event) = rest.strip_suffix(suffix) {
            return Some((event, created));
        }
    }
    Some((rest, 0))
}

/// Returns true when the operation is a hook element of this host's.
pub(super) fn is_hook_operation(operation: &ChangeOperation) -> bool {
    matches!(operation, ChangeOperation::AddConfigurationEntry { entry, .. } if parse_entry(entry).is_some())
}

/// Returns the event and the count of members made, when the operation is a hook element for the
/// document at `path`.
fn hook_of<'a>(operation: &'a ChangeOperation, path: &Path) -> Option<(&'a str, usize)> {
    match operation {
        ChangeOperation::AddConfigurationEntry {
            path: held, entry, ..
        } if names_path(held, path) => parse_entry(entry),
        _ => None,
    }
}

/// Returns true when a command line runs `kr agent hook`, in whatever shell form it is written.
fn runs_agent_hook(command: &str) -> bool {
    let words: Vec<&str> = command
        .split(|character: char| character.is_whitespace() || matches!(character, '\'' | '"'))
        .filter(|word| !word.is_empty())
        .collect();
    words.windows(3).any(|window| {
        let program = window[0].rsplit(['/', '\\']).next().unwrap_or(window[0]);
        matches!(program, "kr" | "kr.exe") && window[1] == "agent" && window[2] == "hook"
    })
}

/// Returns true when an element of a hook array runs `kr agent hook`.
pub(super) fn element_runs_agent_hook(element: &Value) -> bool {
    let direct = element.get("command").and_then(Value::as_str);
    let nested = element
        .get("hooks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|hook| hook.get("command").and_then(Value::as_str));
    direct.into_iter().chain(nested).any(runs_agent_hook)
}

/// What stops an operation of this layer: a refusal, which stops the hooks alone and carries its
/// words, or a failure of the host's own, which stops the operation.
enum Stop {
    Refused(String),
    Failed(ControllerError),
}

impl From<ControllerError> for Stop {
    fn from(error: ControllerError) -> Self {
        Self::Failed(error)
    }
}

type Step<T> = std::result::Result<T, Stop>;

/// The refusal of a settings file, in words that name it.
fn refusal(path: &Path, why: &str) -> Stop {
    Stop::Refused(format!("{} {why}", display(path)))
}

/// The refusal of a settings file that this host cannot edit exactly.
fn inexact(path: &Path, reason: &str) -> Stop {
    refusal(
        path,
        &format!("is not a document this host can edit exactly: {reason}"),
    )
}

/// Reads a refusal of the write itself as one of this layer, and every other error as a failure.
fn refusal_of(error: ControllerError) -> Stop {
    match error {
        ControllerError::PermissionDenied { detail } => Stop::Refused(detail),
        other => Stop::Failed(other),
    }
}

/// Reads an error of the file system on a hook file: a refusal of access is a result of the hooks
/// alone, and every other error is a failure of the host's own.
fn hook_io(path: &Path, error: std::io::Error) -> ControllerError {
    if access_refused(&error) {
        ControllerError::PermissionDenied {
            detail: format!("{} cannot be changed: {}", display(path), error.kind()),
        }
    } else {
        super::storage(error)
    }
}

/// Returns true when the file system refused this account access, whatever the file.
fn access_refused(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Reads the failure of the shared write of a settings file. A refusal of a check around the
/// replacement is read as one of this layer. A step of the file system that failed is read by its
/// own error: a folder that does not let this account add a file is found by taking the step that
/// the write took, and a refusal of access at any step, as the replacement of a file that the system
/// marks as not changeable gives, stops the hooks alone, with words. Any other failure stays one of
/// the host's own. A failure to make the folder durable after the replacement is always a failure:
/// the file holds the new bytes, so the folder is not asked, and the caller keeps its notes.
fn write_refusal(path: &Path, failure: WriteFailure) -> Stop {
    let (error, access) = match failure {
        WriteFailure::Unsynced(error) => return Stop::Failed(error),
        WriteFailure::Checked(error) if !matches!(error, ControllerError::Storage { .. }) => {
            return refusal_of(error);
        }
        WriteFailure::Checked(error) => (error, None),
        WriteFailure::System(error) => {
            let refused = access_refused(&error).then(|| error.kind());
            (super::storage(error), refused)
        }
    };
    if let Some(why) = folder_refusal(path) {
        return Stop::Refused(why);
    }
    match access {
        Some(kind) => Stop::Refused(format!(
            "{} cannot be replaced: the system does not let this account replace it ({kind})",
            display(path)
        )),
        None => Stop::Failed(error),
    }
}

/// Returns why the folder of a settings file does not let this account add a file to it, or `None`
/// where it does.
fn folder_refusal(path: &Path) -> Option<String> {
    let parent = path.parent()?;
    let probe = parent.join(format!(".probe.{}.kalareach", kr_ipc::new_uuid()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            None
        }
        Err(error) if access_refused(&error) => Some(format!(
            "{} cannot be written: {} does not let this account add a file to it ({})",
            display(path),
            display(parent),
            error.kind()
        )),
        Err(_) => None,
    }
}

/// The words of a refusal as the install result carries them, where no element stands.
fn not_written(why: &str) -> String {
    format!("{why}; {HOOKS_UNWRITTEN}")
}

/// The words of a refusal of the hooks and what follows from it: where elements that this host
/// wrote stand in the document they keep running and are left as they are, and where none stands
/// the phone hears nothing of the agent's waits.
fn refusal_words(record: &InstallationRecord, path: &Path, why: &str) -> String {
    if record
        .manifest
        .operations
        .iter()
        .any(|operation| hook_of(operation, path).is_some())
    {
        format!("{why}; {HOOKS_UNCHANGED}")
    } else {
        not_written(why)
    }
}

/// A settings file as it was read: its text and which file it was.
struct Snapshot {
    text: String,
    identity: [u64; 5],
}

/// Which file a handle names, who owns it and its mode, so that a file saved over by a rename is
/// told from the one that was read.
fn identity_of(metadata: &std::fs::Metadata) -> [u64; 5] {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        [
            metadata.dev(),
            metadata.ino(),
            u64::from(metadata.uid()),
            u64::from(metadata.gid()),
            u64::from(metadata.mode()),
        ]
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        [0; 5]
    }
}

// Each hook file lives directly under the agent's directory.
fn check_hook_parent(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(info) if info.is_dir() && !super::directory_link(&info) => {}
        Ok(_) => {
            return Err(ControllerError::PermissionDenied {
                detail: format!("{} is not a regular directory", display(parent)),
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(hook_io(path, error)),
    }
    Ok(())
}

/// Reads a settings file for a change: `None` when there is none, and a refusal, with words and
/// nothing touched, for a link, a file that is not a regular file, one over the limit, one that
/// cannot be read, one with a byte order mark and a document that is not JSON this host can edit
/// exactly. The file is opened without following a link or waiting for a writer, and at most the
/// limit is read.
fn read_settings(path: &Path) -> Step<Option<Snapshot>> {
    check_hook_parent(path).map_err(refusal_of)?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(refusal(
                path,
                "is a link, and this host does not write through a link",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(refusal(
                path,
                &format!("cannot be examined ({})", error.kind()),
            ));
        }
    }
    let mut file = match kr_ipc::install::open_regular_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Err(refusal(
                path,
                "is not a regular file, and this host reads and writes only a regular file",
            ));
        }
        Err(error) => {
            return Err(refusal(path, &format!("cannot be read ({})", error.kind())));
        }
    };
    let unreadable =
        |error: std::io::Error| refusal(path, &format!("cannot be read ({})", error.kind()));
    let identity = identity_of(&file.metadata().map_err(unreadable)?);
    let mut bytes = Vec::new();
    (&mut file)
        .take(SETTINGS_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if u64::try_from(bytes.len()).is_ok_and(|length| length > SETTINGS_LIMIT) {
        return Err(refusal(path, "is larger than 4 MiB"));
    }
    let text = String::from_utf8(bytes).map_err(|_| refusal(path, "is not valid UTF-8"))?;
    if text.starts_with('\u{feff}') {
        return Err(refusal(
            path,
            "starts with a byte order mark, which this host does not edit through",
        ));
    }
    json::Document::read(&text).map_err(|reason| inexact(path, &reason))?;
    check_access(path).map_err(|error| Stop::Refused(access_words(path, error)))?;
    Ok(Some(Snapshot { text, identity }))
}

/// Refuses a settings file whose protection the replacement could not carry across: an access
/// list, or an owner or group that the new file would not have. The read and the last look before
/// the replacement run this same check, so a protection that appeared in between is refused too.
fn check_access(path: &Path) -> Result<()> {
    #[cfg(test)]
    if let Some(answer) = SEAMS.with(|seams| seams.borrow().access.as_ref().map(|seam| seam(path)))
    {
        return answer;
    }
    guard_access_controls(path, ACCESS_REMEDY)
}

/// The words of a refusal where the access state of a settings file says no or cannot be read. The
/// read and the last look before the replacement map an error of the check the same way: it is a
/// refusal of the hooks alone, never a failure of the whole command.
fn access_words(path: &Path, error: ControllerError) -> String {
    match error {
        ControllerError::PermissionDenied { detail } => detail,
        other => format!("{}: {other}", display(path)),
    }
}

/// What the person can do about an access control that stops the hooks: it says no more than that,
/// so that the words of an install, a status and a removal each add their own consequence once.
const ACCESS_REMEDY: &str = "restore the file's own access, or leave it as it is";

/// A step that a case puts into the writer: it is given the path and may end the step with an error.
#[cfg(test)]
pub(super) type Seam = Box<dyn Fn(&Path) -> Result<()>>;

/// A step that a case puts into the writer, with no answer of its own: it is given the path.
#[cfg(test)]
pub(super) type Between = Box<dyn Fn(&Path)>;

/// What a case may put between two steps of the writer. It exists in a test build only.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Seams {
    /// Called first in the last look with the path; an error ends the look with that error.
    pub(super) before: Option<Seam>,
    /// Stands for the access check of a settings file, at the read and at the last look: its
    /// answer is the check's.
    pub(super) access: Option<Seam>,
    /// Called in the last look after the file was compared and before the path is looked at once
    /// more, with the path: it is where a case puts a new file at the path.
    pub(super) between: Option<Between>,
    /// Stands for a step of the file system that fails at the replacement: the error it answers is
    /// the one that the shared write would report, and nothing is written.
    pub(super) replacement: Option<Box<dyn Fn() -> std::io::Error>>,
    /// Called when the shared write has failed, before the failure is read, with the path: it is
    /// where a case changes the folder after the replacement was made.
    pub(super) failed: Option<Between>,
}

#[cfg(test)]
thread_local! {
    pub(super) static SEAMS: std::cell::RefCell<Seams> = std::cell::RefCell::new(Seams::default());
}

/// Returns true when the file is no longer what was read: other bytes, another file, another owner
/// or mode, or a file where there was none. A link or a file that is not a regular file now is a
/// refusal, and so is an access control that the read's own check refuses. This is the last look
/// before a rename or a deletion; the path is looked at by its identity once more after the file
/// was compared, directly before the caller acts.
fn superseded(path: &Path, read: Option<&Snapshot>) -> Result<bool> {
    #[cfg(test)]
    SEAMS.with(|seams| {
        seams
            .borrow()
            .before
            .as_ref()
            .map_or(Ok(()), |before| before(path))
    })?;
    let changed_to = |why: &str| ControllerError::PermissionDenied {
        detail: format!("{} {why}", display(path)),
    };
    check_hook_parent(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(changed_to(
                "is a link now, and this host does not write through a link",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(read.is_some()),
        Err(error) => return Err(hook_io(path, error)),
    }
    let Some(read) = read else {
        return Ok(true);
    };
    // The protection is looked at as the read looked at it: an access list or an owner that
    // appeared since would be lost in the replacement. A failure to read it is mapped as the read
    // maps it: a refusal of the hooks alone.
    check_access(path).map_err(|error| ControllerError::PermissionDenied {
        detail: access_words(path, error),
    })?;
    let mut file = match kr_ipc::install::open_regular_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Err(changed_to("is not a regular file now"));
        }
        Err(error) => return Err(hook_io(path, error)),
    };
    let held = identity_of(&file.metadata().map_err(|error| hook_io(path, error))?);
    if held != read.identity {
        return Ok(true);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(SETTINGS_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| hook_io(path, error))?;
    if bytes != read.text.as_bytes() {
        return Ok(true);
    }
    #[cfg(test)]
    SEAMS.with(|seams| {
        if let Some(between) = seams.borrow().between.as_ref() {
            between(path);
        }
    });
    check_hook_parent(path)?;
    // The file that was compared is the one the path names now: a program may have put a new file
    // at the path since the path was opened, and the replacement would destroy it. Another
    // attempt reads the path again.
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(changed_to(
            "is a link now, and this host does not write through a link",
        )),
        Ok(metadata) => Ok(identity_of(&metadata)[..2] != held[..2]),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(hook_io(path, error)),
    }
}

/// What a replacement of the settings file did.
#[derive(Debug, PartialEq, Eq)]
enum Replaced {
    Done,
    /// The file was not what was read, so nothing was written.
    Superseded,
}

/// Writes `edited` over the settings file that was read as `read`, only if the file is still
/// exactly that.
fn replace_settings(path: &Path, read: Option<&Snapshot>, edited: &str) -> Step<Replaced> {
    if read.is_none()
        && let Some(parent) = path.parent()
    {
        std::fs::create_dir_all(parent).map_err(|error| refusal_of(hook_io(path, error)))?;
    }
    #[cfg(test)]
    if let Some(error) =
        SEAMS.with(|seams| seams.borrow().replacement.as_ref().map(|fails| fails()))
    {
        return Err(write_refusal(path, WriteFailure::System(error)));
    }
    let written =
        write_atomically_reporting(path, edited.as_bytes(), PRIVATE, &|| superseded(path, read))
            .map_err(|failure| {
                #[cfg(test)]
                SEAMS.with(|seams| {
                    if let Some(failed) = seams.borrow().failed.as_ref() {
                        failed(path);
                    }
                });
                write_refusal(path, failure)
            })?;
    Ok(if written {
        Replaced::Done
    } else {
        Replaced::Superseded
    })
}

/// Gives the file just written the access mode the file it replaced had, or the mode a new
/// settings file is created with, and reads it back: the process's creation mask narrows what the
/// copy was created with. Returns the words for why the mode could not be kept, or nothing. A file
/// that is not what was written is somebody else's save and is left as it is. This is this layer's
/// own step after its write: the shared write only creates the copy with the mode it asks for.
fn keep_mode(path: &Path, read: Option<&Snapshot>, edited: &str) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let wanted = read.map_or(PRIVATE, |read| {
            u32::try_from(read.identity[4] & 0o777).unwrap_or(PRIVATE)
        });
        let unkept = |why: &str| {
            Some(format!(
                "{} was written, but its access mode could not be kept ({why})",
                display(path)
            ))
        };
        let Ok(mut file) = kr_ipc::install::open_regular_file(path) else {
            return unkept("it cannot be opened to check it");
        };
        let mut bytes = Vec::new();
        if (&mut file)
            .take(SETTINGS_LIMIT + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes != edited.as_bytes()
        {
            return None;
        }
        let held = |file: &std::fs::File| {
            file.metadata()
                .ok()
                .map(|metadata| metadata.permissions().mode() & 0o777)
        };
        if held(&file) == Some(wanted) {
            return None;
        }
        if file
            .set_permissions(std::fs::Permissions::from_mode(wanted))
            .is_err()
        {
            return unkept("the file system refused to set it");
        }
        match held(&file) {
            Some(now) if now == wanted => None,
            Some(now) => unkept(&format!("it reads {now:o} and not {wanted:o}")),
            None => unkept("it cannot be read back"),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, read, edited);
        None
    }
}

/// Deletes the settings file that was read as `read`, only if it is still exactly that.
fn remove_settings_file(path: &Path, read: &Snapshot) -> Step<Replaced> {
    if superseded(path, Some(read)).map_err(refusal_of)? {
        return Ok(Replaced::Superseded);
    }
    std::fs::remove_file(path).map_err(|error| refusal_of(hook_io(path, error)))?;
    if let Some(parent) = path.parent() {
        super::sync_directory(parent, kr_flush::NameKind::File)?;
    }
    Ok(Replaced::Done)
}

/// One element of an event's array: what it says and its canonical digest.
struct Found {
    value: Value,
    digest: Digest256,
}

/// Returns the elements of the array `hooks.<event>` of a parsed settings document, in order:
/// none when it is not there, and a refusal when `hooks` is not an object or the event's value is
/// not an array.
fn elements_of(path: &Path, document: &Value, event: &str) -> Step<Vec<Found>> {
    let Some(hooks) = document.get("hooks") else {
        return Ok(Vec::new());
    };
    let Some(hooks) = hooks.as_object() else {
        return Err(refusal(path, "has a `hooks` member that is not an object"));
    };
    let Some(array) = hooks.get(event) else {
        return Ok(Vec::new());
    };
    let Some(array) = array.as_array() else {
        return Err(refusal(
            path,
            &format!("has something other than an array under hooks.{event}"),
        ));
    };
    Ok(array
        .iter()
        .map(|value| Found {
            digest: digest_of(value.to_string().as_bytes()),
            value: value.clone(),
        })
        .collect())
}

/// What the record says of one event's element: its digest and the members it made.
#[derive(Clone, Copy)]
struct Claim {
    digest: Digest256,
    created: usize,
}

/// What a record holds about one event of one document: the element it recorded, and the element
/// that an installation was in the middle of writing when it stopped (a pending note).
#[derive(Clone, Copy, Default)]
struct Claims {
    recorded: Option<Claim>,
    noted: Option<Claim>,
}

impl Claims {
    /// Returns true when this digest is one that a record or a note names.
    fn names(&self, digest: &Digest256) -> bool {
        [self.recorded, self.noted]
            .into_iter()
            .flatten()
            .any(|claim| claim.digest == *digest)
    }

    /// The members the element made, as far as the record and the note say: the larger count.
    fn made(&self) -> usize {
        [self.recorded, self.noted]
            .into_iter()
            .flatten()
            .map(|claim| claim.created)
            .max()
            .unwrap_or(0)
    }
}

fn claims_of(record: &InstallationRecord, path: &Path, event: &str) -> Claims {
    let find = |operations: &[ChangeOperation]| {
        operations.iter().find_map(|operation| match operation {
            ChangeOperation::AddConfigurationEntry { digest, .. } => hook_of(operation, path)
                .filter(|(held, _)| *held == event)
                .map(|(_, created)| Claim {
                    digest: *digest,
                    created,
                }),
            _ => None,
        })
    };
    Claims {
        recorded: find(&record.manifest.operations),
        noted: find(&record.pending),
    }
}

/// The events that a record or a note holds an element for, in the order it holds them.
fn claimed_events(record: &InstallationRecord, path: &Path) -> Vec<String> {
    let mut events: Vec<String> = Vec::new();
    for operation in record.manifest.operations.iter().chain(&record.pending) {
        if let Some((event, _)) = hook_of(operation, path)
            && !events.iter().any(|held| held == event)
        {
            events.push(event.to_owned());
        }
    }
    events
}

/// Returns the one element of an event that a record or a note names, with its position and the
/// members it made. A refusal when more than one element equals a named one: this host does not
/// pick between them.
fn standing_element(
    path: &Path,
    event: &str,
    found: &[Found],
    claims: &Claims,
) -> Step<Option<(usize, usize, Digest256)>> {
    let mut matches = found
        .iter()
        .enumerate()
        .filter(|(_, element)| claims.names(&element.digest));
    let Some((index, element)) = matches.next() else {
        return Ok(None);
    };
    let more = matches.count();
    if more > 0 {
        return Err(refusal(
            path,
            &format!(
                "holds {} elements under hooks.{event} that equal ones this host wrote, and this \
                 host does not pick between them; remove the copies you did not make",
                more + 1
            ),
        ));
    }
    // A note whose element stands says how far the interrupted write got, and the larger of its
    // count and the record's keeps what either made.
    let created = if claims
        .noted
        .is_some_and(|noted| noted.digest == element.digest)
    {
        claims.made()
    } else {
        claims.recorded.map_or(0, |recorded| recorded.created)
    };
    Ok(Some((index, created, element.digest)))
}

/// One element this host writes: its event, its text and its canonical digest.
struct Wanted {
    event: &'static str,
    element: String,
    digest: Digest256,
}

/// Returns the text of the element for one event, and its canonical digest.
pub(super) fn element_for(program: &str, agent: &str, seconds: u32) -> (String, Digest256) {
    let command = COMMAND_FORM
        .replace("{program}", program)
        .replace("{agent}", agent);
    let element = serde_json::json!({
        "hooks": [{ "type": "command", "command": command, "timeout": seconds }]
    });
    let text = element.to_string();
    let digest = digest_of(text.as_bytes());
    (text, digest)
}

fn wanted_elements(program: &str, document: &HookDocument) -> Vec<Wanted> {
    document
        .events
        .iter()
        .map(|&(event, seconds)| {
            let (element, digest) = element_for(program, document.agent, seconds);
            Wanted {
                event,
                element,
                digest,
            }
        })
        .collect()
}

/// A settings file this host creates, holding the element of the first event.
fn new_document(path: &Path, wanted: &Wanted) -> Step<String> {
    let element: Value =
        serde_json::from_str(&wanted.element).map_err(|error| inexact(path, &error.to_string()))?;
    let document = serde_json::json!({ "hooks": { (wanted.event): [element] } });
    let pretty = serde_json::to_string_pretty(&document)
        .map_err(|error| Stop::Failed(ControllerError::InvalidArgument(error.to_string())))?;
    Ok(format!("{pretty}\n"))
}

/// Refuses an element of the document that runs `kr agent hook` and that no record or note names:
/// one this host did not write, or one it wrote and somebody changed. An event that the table has
/// left is looked at when its element is retired.
fn refuse_foreign(
    path: &Path,
    document: &Value,
    record: &InstallationRecord,
    hooked: &dyn Fn(&str) -> bool,
) -> Step<()> {
    let Some(hooks) = document.get("hooks").and_then(Value::as_object) else {
        return Ok(());
    };
    for event in hooks.keys() {
        let claims = claims_of(record, path, event);
        if claims.recorded.is_some() && !hooked(event) {
            continue;
        }
        // A value that is not an array holds no element; the events this host writes are checked
        // for their type where it writes them.
        let Ok(found) = elements_of(path, document, event) else {
            continue;
        };
        for element in found {
            if element_runs_agent_hook(&element.value) && !claims.names(&element.digest) {
                let words = if claims.recorded.is_some() {
                    format!(
                        "has a hook for {event} that runs `kr agent hook`, that this host wrote and \
                         that has been changed since; restore it or remove it by hand"
                    )
                } else {
                    format!(
                        "already has a hook for {event} that runs `kr agent hook` and that this \
                         host did not write; remove it by hand"
                    )
                };
                return Err(refusal(path, &words));
            }
        }
    }
    Ok(())
}

/// Returns true when the array `hooks.<event>` of the text is there and has no element.
fn array_is_empty(path: &Path, text: &str, event: &str) -> Step<bool> {
    let spans =
        json::elements_at(text, &["hooks", event]).map_err(|reason| inexact(path, &reason))?;
    Ok(spans.is_some_and(|spans| spans.is_empty()))
}

/// Returns true when the `hooks` member of the text is an object with no member.
fn hooks_object_is_empty(path: &Path, text: &str) -> Step<bool> {
    let document = json::Document::read(text).map_err(|reason| inexact(path, &reason))?;
    let member = document
        .value_at(text, &["hooks"])
        .map_err(|reason| inexact(path, &reason))?;
    Ok(member
        .and_then(|member| serde_json::from_str::<Value>(member).ok())
        .and_then(|member| member.as_object().map(serde_json::Map::is_empty))
        .unwrap_or(false))
}

/// Takes the arrays and the `hooks` object that a record says an element made out of the text,
/// each only while it is empty: the ownership of a container does not depend on which element is
/// removed last.
fn tidy_containers(path: &Path, mut text: String, made: &[(String, usize)]) -> Step<String> {
    for (event, created) in made {
        if *created >= 1 && array_is_empty(path, &text, event)? {
            text = json::remove(&text, &["hooks", event], 0)
                .map_err(|reason| inexact(path, &reason))?;
        }
    }
    if made.iter().any(|(_, created)| *created >= 2) && hooks_object_is_empty(path, &text)? {
        text = json::remove(&text, &["hooks"], 0).map_err(|reason| inexact(path, &reason))?;
    }
    Ok(text)
}

/// What an installation will do to the settings file and to the record.
struct InstallPlan {
    /// The text the file holds once the plan is carried out.
    edited: String,
    /// Every element the record should hold for the document afterwards.
    operations: Vec<ChangeOperation>,
    /// The elements that the edit writes or replaces; each is noted before the file is replaced.
    written: Vec<ChangeOperation>,
    /// The events whose recorded element the plan retires.
    retired: Vec<String>,
    /// The elements that stand, that only a note names and that the plan replaces or retires: they
    /// are recorded before anything takes their place.
    recovered: Vec<ChangeOperation>,
    /// What the person should read.
    lines: Vec<String>,
}

/// Drops each note of a hook element of this document whose element the text does not show: the
/// write it noted did not happen, so it claims nothing.
fn resolve_notes(record: &mut InstallationRecord, path: &Path, text: Option<&str>) {
    let parsed: Value = text
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    record.pending.retain(|note| {
        let ChangeOperation::AddConfigurationEntry { digest, .. } = note else {
            return true;
        };
        let Some((event, _)) = hook_of(note, path) else {
            return true;
        };
        elements_of(path, &parsed, event)
            .is_ok_and(|found| found.iter().any(|element| element.digest == *digest))
    });
}

/// Returns true when a note whose element stands says that this host made the document.
fn noted_the_file(record: &InstallationRecord, path: &Path) -> bool {
    record.pending.iter().any(|note| {
        matches!(
            note,
            ChangeOperation::AddConfigurationEntry {
                created_document: true,
                ..
            }
        ) && hook_of(note, path).is_some()
    })
}

/// Plans the whole installation on the text that was read: every element, every retirement and
/// every adoption of a note, with no write.
fn plan_install(
    path: &Path,
    text: Option<&str>,
    table: &[Wanted],
    record: &InstallationRecord,
    created_document: bool,
) -> Step<InstallPlan> {
    let parsed: Value = match text {
        Some(text) => {
            serde_json::from_str(text).map_err(|error| inexact(path, &error.to_string()))?
        }
        None => Value::Null,
    };
    // Every event that stands is checked for its shape, the events this host does not hook too:
    // a value of the wrong shape stops the hooks, with words that name the event.
    if let Some(events) = parsed.get("hooks").and_then(Value::as_object) {
        for event in events.keys() {
            elements_of(path, &parsed, event)?;
        }
    }
    refuse_foreign(path, &parsed, record, &|event| {
        table.iter().any(|wanted| wanted.event == event)
    })?;
    let hooks_stand = parsed.get("hooks").is_some();
    let operation =
        |event: &str, digest: Digest256, created: usize| ChangeOperation::AddConfigurationEntry {
            path: display(path),
            entry: entry_name(event, created),
            digest,
            created_document,
        };
    let mut current = text.map(str::to_owned);
    let mut plan = InstallPlan {
        edited: String::new(),
        operations: Vec::new(),
        written: Vec::new(),
        retired: Vec::new(),
        recovered: Vec::new(),
        lines: Vec::new(),
    };
    for wanted in table {
        let claims = claims_of(record, path, wanted.event);
        let found = elements_of(path, &parsed, wanted.event)?;
        let element_path = ["hooks", wanted.event];
        match standing_element(path, wanted.event, &found, &claims)? {
            Some((_, created, digest)) if digest == wanted.digest => {
                plan.operations
                    .push(operation(wanted.event, wanted.digest, created));
            }
            Some((index, created, standing)) => {
                let before = current.as_deref().unwrap_or_default();
                current = Some(
                    json::replace_element(before, &element_path, index, &wanted.element)
                        .map_err(|reason| inexact(path, &reason))?,
                );
                if claims.recorded.is_none_or(|held| held.digest != standing) {
                    plan.recovered
                        .push(operation(wanted.event, standing, created));
                }
                let planned = operation(wanted.event, wanted.digest, created);
                plan.written.push(planned.clone());
                plan.operations.push(planned);
            }
            None => {
                let (edited, made) = match current.take() {
                    None => (new_document(path, wanted)?, 2),
                    Some(before) => {
                        let pushed = json::push_element(&before, &element_path, &wanted.element)
                            .map_err(|reason| inexact(path, &reason))?;
                        (pushed.text, pushed.created)
                    }
                };
                current = Some(edited);
                // What an earlier element of this event made stays made while the `hooks` object
                // stands: the person may have emptied or deleted the array this host put it in.
                let created = if hooks_stand {
                    made.max(claims.made())
                } else {
                    made
                };
                let planned = operation(wanted.event, wanted.digest, created);
                plan.written.push(planned.clone());
                plan.operations.push(planned);
            }
        }
    }
    // An event that the table no longer holds: its recorded element is taken out when it is
    // unchanged and named when it was changed.
    let mut left: Vec<(String, usize)> = Vec::new();
    for event in claimed_events(record, path)
        .into_iter()
        .filter(|event| !table.iter().any(|wanted| wanted.event == event))
    {
        let claims = claims_of(record, path, &event);
        let found = elements_of(path, &parsed, &event)?;
        match standing_element(path, &event, &found, &claims)? {
            Some((index, created, standing)) => {
                let before = current.as_deref().unwrap_or_default();
                current = Some(
                    json::remove_element(before, &["hooks", &event], index)
                        .map_err(|reason| inexact(path, &reason))?,
                );
                if claims.recorded.is_none_or(|held| held.digest != standing) {
                    plan.recovered.push(operation(&event, standing, created));
                }
                left.push((event.clone(), created));
                plan.retired.push(event);
            }
            None if found
                .iter()
                .any(|element| element_runs_agent_hook(&element.value)) =>
            {
                plan.lines.push(format!(
                    "hooks.{event} in {} is no longer hooked by this release and was changed after \
                     this host wrote it, so it stays; remove it by hand",
                    display(path)
                ));
                if let Some(recorded) = claims.recorded {
                    plan.operations
                        .push(operation(&event, recorded.digest, recorded.created));
                }
            }
            None => {
                left.push((event.clone(), claims.made()));
                plan.retired.push(event);
            }
        }
    }
    let mut edited = current.unwrap_or_default();
    if !left.is_empty() {
        edited = tidy_containers(path, edited, &left)?;
        // The `hooks` object that a retired element made belongs to the elements that remain.
        if left.iter().any(|(_, created)| *created >= 2)
            && let Some(first) = plan.operations.iter().position(|planned| {
                matches!(planned, ChangeOperation::AddConfigurationEntry { entry, .. }
                    if parse_entry(entry).is_some_and(|(_, created)| created >= 1))
            })
            && let ChangeOperation::AddConfigurationEntry { entry, digest, .. } =
                plan.operations[first].clone()
            && let Some((event, _)) = parse_entry(&entry)
        {
            plan.operations[first] = operation(event, digest, 2);
            if let Some(written) = plan
                .written
                .iter_mut()
                .find(|written| same_target(written, &plan.operations[first]))
            {
                *written = plan.operations[first].clone();
            }
        }
    }
    // What is written is known to hold each element once, where it was put.
    let check: Value =
        serde_json::from_str(&edited).map_err(|error| inexact(path, &error.to_string()))?;
    for wanted in table {
        let held = elements_of(path, &check, wanted.event)?
            .iter()
            .filter(|element| element.digest == wanted.digest)
            .count();
        if held != 1 {
            return Err(inexact(
                path,
                &format!("could not place the hook for {} exactly once", wanted.event),
            ));
        }
    }
    plan.edited = edited;
    // The file this host writes must be one it reads: a file just under the limit that grows past
    // it with the elements would be refused by every later status and removal. The plan holds the
    // test, so that an installation and a status give the same refusal.
    if u64::try_from(plan.edited.len()).is_ok_and(|length| length > SETTINGS_LIMIT) {
        return Err(refusal(
            path,
            "would be larger than 4 MiB with the hook elements added, and this host does not \
             read a file of that size",
        ));
    }
    Ok(plan)
}

/// Returns true when the record holds a note for a hook element of this document.
fn is_hook_note(note: &ChangeOperation, path: &Path) -> bool {
    hook_of(note, path).is_some()
}

impl Installer {
    /// Returns the absolute path of `kr` the lines name, or the words for why this host writes no
    /// element: a path that is not absolute, one with a character that a shell reads as more than
    /// itself, one that is not the stable path of an installed release (`<store>/current/bin/kr`),
    /// and one that another account could replace, because the line runs inside every tool call of
    /// the person's agent. A line never carries the bare name, which the person's path would
    /// resolve to anything.
    pub(super) fn hook_program(&self) -> std::result::Result<&str, String> {
        let program = self.executable.as_str();
        if !Path::new(program).is_absolute() {
            return Err(format!(
                "this host has no absolute path for `kr` (it has `{program}`), and a hook line \
                 never names the bare command"
            ));
        }
        if !program.chars().all(|character| {
            character.is_ascii_alphanumeric() || PATH_CHARACTERS.contains(character)
        }) {
            return Err(format!(
                "the path of `kr` ({program}) holds a character that a shell reads as more than \
                 itself"
            ));
        }
        if Store::of_stable_path(Path::new(program), Program::Kr).is_none() {
            return Err(format!(
                "this `kr` ({program}) is not an installed release of a store, so its path is not \
                 one that an update keeps valid"
            ));
        }
        only_the_person_can_write(Path::new(program), &self.home)?;
        Ok(program)
    }

    /// Adds the element of each hooked event to the settings file, or brings an element of an
    /// earlier release up to this release's form in its place, and returns what the person should
    /// read: the words of a refusal, which stops the hooks alone, or nothing.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written or a file cannot be.
    pub(super) fn install_hooks(
        &self,
        params: &AgentToolsParams,
        document: &HookDocument,
        record: &mut InstallationRecord,
    ) -> Result<HookNotes> {
        match self.write_hooks(params, document, record) {
            Ok(notes) => Ok(notes),
            Err(Stop::Refused(why)) => Ok(HookNotes {
                unresolved: vec![refusal_words(record, document.path.as_path(), &why)],
                next_steps: Vec::new(),
            }),
            Err(Stop::Failed(error)) => Err(error),
        }
    }

    fn write_hooks(
        &self,
        params: &AgentToolsParams,
        document: &HookDocument,
        record: &mut InstallationRecord,
    ) -> Step<HookNotes> {
        let program = self.hook_program().map_err(Stop::Refused)?;
        let table = wanted_elements(program, document);
        let path = document.path.as_path();
        // The notes this run has made, whose writes may not have happened.
        let mut noted: Vec<ChangeOperation> = Vec::new();
        for _ in 0..ATTEMPTS {
            match self.write_attempt(params, document, record, &table, &mut noted) {
                Ok(Some(notes)) => return Ok(notes),
                Ok(None) => {}
                // A refusal means the file was not replaced, so each note this run made is dropped
                // and the record says so, as it does after a write.
                Err(Stop::Refused(why)) => {
                    if !noted.is_empty() {
                        record
                            .pending
                            .retain(|note| !noted.iter().any(|made| same_target(note, made)));
                        self.write(params, record)?;
                    }
                    return Err(Stop::Refused(why));
                }
                Err(failed) => return Err(failed),
            }
        }
        record.pending.retain(|note| !is_hook_note(note, path));
        self.write(params, record)?;
        Err(refusal(
            path,
            "changed under this host each of the three times it read it, so nothing was written",
        ))
    }

    /// One read, one plan and one replacement of the settings file. `None` when the file was saved
    /// since it was read, so that nothing was written and the next attempt reads it again.
    fn write_attempt(
        &self,
        params: &AgentToolsParams,
        document: &HookDocument,
        record: &mut InstallationRecord,
        table: &[Wanted],
        noted: &mut Vec<ChangeOperation>,
    ) -> Step<Option<HookNotes>> {
        let path = document.path.as_path();
        let read = read_settings(path)?;
        let before = (record.manifest.operations.clone(), record.pending.clone());
        // A note counts where the file shows its element: one whose write did not happen claims
        // nothing, and one whose element stands says whether the file was this host's to make.
        resolve_notes(record, path, read.as_ref().map(|read| read.text.as_str()));
        let created_document =
            self.created_document(record, path) || noted_the_file(record, path) || read.is_none();
        let plan = plan_install(
            path,
            read.as_ref().map(|read| read.text.as_str()),
            table,
            record,
            created_document,
        )?;
        let changes_file = read.as_ref().is_none_or(|read| read.text != plan.edited);
        // An older element that stands and that only a note names is recorded before the
        // replacement that takes its place is noted: a second stop then leaves it owned.
        for recovered in &plan.recovered {
            merge(&mut record.manifest.operations, recovered.clone());
        }
        // What the record says before the file changes: the elements that already stand are
        // recorded, the ones about to be written are noted, and every note this plan resolved
        // is gone.
        record.pending.retain(|note| !is_hook_note(note, path));
        for planned in &plan.operations {
            if plan.written.iter().any(|made| same_target(made, planned)) {
                merge(&mut record.pending, planned.clone());
            } else {
                merge(&mut record.manifest.operations, planned.clone());
            }
        }
        if !changes_file {
            retire(record, path, &plan.retired);
            if (&record.manifest.operations, &record.pending) != (&before.0, &before.1) {
                self.write(params, record)?;
            }
            return Ok(Some(HookNotes {
                unresolved: plan.lines,
                next_steps: Vec::new(),
            }));
        }
        noted.extend(plan.written.iter().cloned());
        self.write(params, record)?;
        if replace_settings(path, read.as_ref(), &plan.edited)? != Replaced::Done {
            return Ok(None);
        }
        for planned in &plan.written {
            record.pending.retain(|made| !same_target(made, planned));
            merge(&mut record.manifest.operations, planned.clone());
        }
        retire(record, path, &plan.retired);
        self.write(params, record)?;
        let mode_line = keep_mode(path, read.as_ref(), &plan.edited);
        let mut notes = HookNotes {
            unresolved: plan.lines,
            next_steps: Vec::new(),
        };
        notes.unresolved.extend(mode_line);
        if document.agent == "codex" && !plan.written.is_empty() {
            notes.next_steps.push(CODEX_TRUST.to_owned());
        }
        Ok(Some(notes))
    }

    /// Removes the recorded, unchanged hook elements, and returns the elements removed and one line
    /// for each that stays, with its reason. Nothing is changed for an event whose value is not as
    /// recorded, and a removal never stops half way through its own list.
    ///
    /// # Errors
    ///
    /// Returns an error when a file cannot be written.
    pub(super) fn remove_hooks(
        &self,
        record: &InstallationRecord,
    ) -> Result<(Vec<ChangeOperation>, Vec<String>)> {
        let operations: Vec<&ChangeOperation> = record
            .manifest
            .operations
            .iter()
            .rev()
            .filter(|operation| is_hook_operation(operation))
            .collect();
        let mut paths: Vec<&str> = Vec::new();
        for operation in &operations {
            if !paths.contains(&operation.path()) {
                paths.push(operation.path());
            }
        }
        let mut removed = Vec::new();
        let mut retained = Vec::new();
        for path in paths {
            let group: Vec<&ChangeOperation> = operations
                .iter()
                .copied()
                .filter(|operation| operation.path() == path)
                .collect();
            match remove_hooks_from(Path::new(path), &group) {
                Ok((gone, stays)) => {
                    removed.extend(gone);
                    retained.extend(stays);
                }
                Err(Stop::Refused(why)) => {
                    for operation in group {
                        if let ChangeOperation::AddConfigurationEntry { entry, .. } = operation
                            && let Some((event, _)) = parse_entry(entry)
                        {
                            retained.push(format!(
                                "hooks.{event} in {path}: {why}; no record of it is kept after \
                                 this removal, so remove it by hand from {path}"
                            ));
                        }
                    }
                }
                Err(Stop::Failed(error)) => return Err(error),
            }
        }
        Ok((removed, retained))
    }

    /// Says what no longer matches for the recorded hook elements, in the words a person reads.
    /// Each settings file is read once.
    ///
    /// # Errors
    ///
    /// Returns an error when a file cannot be examined for a reason of the host's own.
    pub(super) fn hooks_drift(&self, record: &InstallationRecord) -> Result<Vec<String>> {
        let manifest = &record.manifest;
        let table = document_for(&self.home, manifest.agent, manifest.scope);
        let mut drift = Vec::new();
        let mut paths: Vec<&str> = Vec::new();
        for operation in &manifest.operations {
            if is_hook_operation(operation) && !paths.contains(&operation.path()) {
                paths.push(operation.path());
            }
        }
        for path in paths {
            let settings = Path::new(path);
            let read = match read_settings(settings) {
                Ok(read) => read,
                Err(Stop::Refused(why)) => {
                    drift.push(format!("the hook elements cannot be checked: {why}"));
                    continue;
                }
                Err(Stop::Failed(error)) => return Err(error),
            };
            let document: Option<Value> = read
                .as_ref()
                .and_then(|read| serde_json::from_str(&read.text).ok());
            // An element that runs the hook command and that no record names may have appeared
            // after the installation: the digests below still match once, so it is looked for here.
            if let (Some(document), Some(table)) = (document.as_ref(), table.as_ref())
                && let Err(Stop::Refused(why)) =
                    refuse_foreign(settings, document, record, &|event| {
                        table.events.iter().any(|(held, _)| *held == event)
                    })
            {
                drift.push(format!(
                    "the hook elements are not as this host wrote them: {why}"
                ));
            }
            for operation in &manifest.operations {
                let ChangeOperation::AddConfigurationEntry { digest, .. } = operation else {
                    continue;
                };
                let Some((event, _)) = hook_of(operation, settings) else {
                    continue;
                };
                let name = format!("hooks.{event}");
                let Some(document) = document.as_ref() else {
                    drift.push(format!("{name} is missing from {path}"));
                    continue;
                };
                match elements_of(settings, document, event) {
                    Err(Stop::Refused(why)) => {
                        drift.push(format!("{name} cannot be checked: {why}"))
                    }
                    Err(Stop::Failed(error)) => return Err(error),
                    Ok(found) => {
                        let held = found
                            .iter()
                            .filter(|element| element.digest == *digest)
                            .count();
                        if held == 0 {
                            drift.push(
                                if found
                                    .iter()
                                    .any(|element| element_runs_agent_hook(&element.value))
                                {
                                    format!("{name} in {path} has changed")
                                } else {
                                    format!("{name} is missing from {path}")
                                },
                            );
                        } else if held > 1 {
                            drift.push(format!("{name} in {path} is there {held} times"));
                        }
                    }
                }
            }
        }
        Ok(drift)
    }

    /// Says which hook elements this release would write that the record does not hold as this
    /// release writes them, and why this host writes none where it cannot: nothing for an agent
    /// whose settings this host does not hook.
    pub(super) fn hook_gaps(&self, record: &InstallationRecord) -> Vec<String> {
        let manifest = &record.manifest;
        let Some(document) = document_for(&self.home, manifest.agent, manifest.scope) else {
            return Vec::new();
        };
        let path = document.path.as_path();
        let program = match self.hook_program() {
            Ok(program) => program,
            Err(why) => return vec![refusal_words(record, path, &why)],
        };
        let recorded: Vec<(&str, Digest256)> = manifest
            .operations
            .iter()
            .filter_map(|operation| match operation {
                ChangeOperation::AddConfigurationEntry { digest, .. } => {
                    hook_of(operation, path).map(|(event, _)| (event, *digest))
                }
                _ => None,
            })
            .collect();
        if recorded.is_empty() {
            // The read and the plan an installation would make, with no write: the refusal that
            // stopped the elements is the reason, in its own words, while it stands.
            let refused = read_settings(path).and_then(|read| {
                plan_install(
                    path,
                    read.as_ref().map(|read| read.text.as_str()),
                    &wanted_elements(program, &document),
                    record,
                    false,
                )
            });
            return vec![match refused {
                Err(Stop::Refused(why)) => format!(
                    "no hook element is installed in {}, and this host cannot write them: {why}",
                    display(path)
                ),
                _ => format!(
                    "no hook element is installed in {}, so the phone hears nothing of this \
                     agent's waits; `kr skill install` writes them",
                    display(path)
                ),
            }];
        }
        let mut gaps = Vec::new();
        for wanted in wanted_elements(program, &document) {
            match recorded.iter().find(|(event, _)| *event == wanted.event) {
                None => gaps.push(format!(
                    "hooks.{} is not installed in {}",
                    wanted.event,
                    display(path)
                )),
                Some((_, held)) if *held != wanted.digest => gaps.push(format!(
                    "hooks.{} in {} was written by an earlier release",
                    wanted.event,
                    display(path)
                )),
                Some(_) => {}
            }
        }
        for (event, _) in &recorded {
            if !document.events.iter().any(|(held, _)| held == event) {
                gaps.push(format!(
                    "hooks.{event} in {} is no longer hooked by this release; the next \
                     installation takes it out where it is unchanged, and an element that was \
                     changed stays until you remove it",
                    display(path)
                ));
            }
        }
        gaps
    }
}

/// Takes the retired events' elements out of the record.
fn retire(record: &mut InstallationRecord, path: &Path, retired: &[String]) {
    record.manifest.operations.retain(|operation| {
        !hook_of(operation, path).is_some_and(|(event, _)| retired.iter().any(|gone| gone == event))
    });
}

/// Removes the recorded hook elements of one settings file in one edit.
fn remove_hooks_from(
    path: &Path,
    group: &[&ChangeOperation],
) -> Step<(Vec<ChangeOperation>, Vec<String>)> {
    for _ in 0..ATTEMPTS {
        let Some(read) = read_settings(path)? else {
            let stays = group
                .iter()
                .filter_map(|operation| removal_line(operation, "it is already gone"))
                .collect();
            return Ok((Vec::new(), stays));
        };
        let plan = plan_removal(path, &read.text, group)?;
        if plan.edited == read.text {
            return Ok((plan.removed, plan.stays));
        }
        let outcome = if plan.delete_file {
            remove_settings_file(path, &read)?
        } else {
            replace_settings(path, Some(&read), &plan.edited)?
        };
        if outcome == Replaced::Done {
            let mut stays = plan.stays;
            if !plan.delete_file {
                stays.extend(keep_mode(path, Some(&read), &plan.edited));
            }
            return Ok((plan.removed, stays));
        }
    }
    Err(refusal(
        path,
        "changed under this host each of the three times it read it, so nothing was removed",
    ))
}

/// The line that says why one recorded element stays.
fn removal_line(operation: &ChangeOperation, reason: &str) -> Option<String> {
    let ChangeOperation::AddConfigurationEntry { path, entry, .. } = operation else {
        return None;
    };
    let (event, _) = parse_entry(entry)?;
    Some(format!("hooks.{event} in {path}: {reason}"))
}

/// What a removal will do to one settings file.
struct RemovalPlan {
    edited: String,
    removed: Vec<ChangeOperation>,
    stays: Vec<String>,
    /// The file is one this host created and nothing is left in it.
    delete_file: bool,
}

/// Plans the removal of every recorded element on the text that was read: each element that is
/// there once and unchanged goes, each other stays with its reason, and the arrays and the `hooks`
/// object that the record says were made go when they are empty. Nothing is written.
fn plan_removal(path: &Path, text: &str, group: &[&ChangeOperation]) -> Step<RemovalPlan> {
    let parsed: Value =
        serde_json::from_str(text).map_err(|error| inexact(path, &error.to_string()))?;
    let mut edited = text.to_owned();
    let mut removed = Vec::new();
    let mut stays = Vec::new();
    let mut made: Vec<(String, usize)> = Vec::new();
    let mut created_document = false;
    for operation in group {
        let ChangeOperation::AddConfigurationEntry {
            entry,
            digest,
            created_document: made_the_file,
            ..
        } = operation
        else {
            continue;
        };
        let Some((event, created)) = parse_entry(entry) else {
            continue;
        };
        created_document |= *made_the_file;
        let found = match elements_of(path, &parsed, event) {
            Ok(found) => found,
            Err(Stop::Refused(why)) => {
                stays.extend(removal_line(operation, &why));
                continue;
            }
            Err(other) => return Err(other),
        };
        let positions: Vec<usize> = found
            .iter()
            .enumerate()
            .filter(|(_, element)| element.digest == *digest)
            .map(|(index, _)| index)
            .collect();
        match positions.as_slice() {
            [] => {
                let changed = found
                    .iter()
                    .any(|element| element_runs_agent_hook(&element.value));
                stays.extend(removal_line(
                    operation,
                    if changed {
                        "it was changed after this host wrote it"
                    } else {
                        "it is already gone"
                    },
                ));
                // A missing element no longer proves ownership of its containers.
            }
            [index] => {
                edited = json::remove_element(&edited, &["hooks", event], *index)
                    .map_err(|reason| inexact(path, &reason))?;
                removed.push((*operation).clone());
                made.push((event.to_owned(), created));
            }
            many => stays.extend(removal_line(
                operation,
                &format!(
                    "{} elements equal the one this host wrote, and this host does not pick \
                     between them",
                    many.len()
                ),
            )),
        }
    }
    edited = tidy_containers(path, edited, &made)?;
    let delete_file = created_document
        && edited != text
        && json::Document::read(&edited).is_ok_and(|document| document.is_empty());
    Ok(RemovalPlan {
        edited,
        removed,
        stays,
        delete_file,
    })
}

/// Returns why a program, or a folder above it up to the person's home or the root, could be
/// replaced by an account other than the person's, or `Ok` when only the person (or the
/// superuser) can write each of them. The line runs inside every tool call of the agent.
///
/// Each step is judged by its mode and its owner. No access list is read: on macOS the folders
/// that hold the store (`Library` and `Library/Application Support`) carry one entry from the
/// system, so a test for any list would refuse every installation. A list that lets another
/// account write a step is not seen.
#[cfg(unix)]
fn only_the_person_can_write(program: &Path, home: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;

    let person = rustix::process::geteuid().as_raw();
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let home_places = [home.to_path_buf(), canonical(home)];
    let starts = [program.to_path_buf(), canonical(program)];
    for start in &starts {
        let mut place = Some(start.as_path());
        while let Some(item) = place {
            if home_places.iter().any(|home| home == item) {
                break;
            }
            let metadata = std::fs::metadata(item).map_err(|error| {
                format!(
                    "{} cannot be examined ({}), so this host cannot tell who can replace the \
                     program",
                    display(item),
                    error.kind()
                )
            })?;
            if metadata.mode() & 0o022 != 0 {
                return Err(format!(
                    "{} can be written by a group or by others, so another account could replace \
                     the program that every hook runs",
                    display(item)
                ));
            }
            if metadata.uid() != person && metadata.uid() != 0 {
                return Err(format!(
                    "{} belongs to an account that is neither the person's nor the superuser's, so \
                     it could replace the program that every hook runs",
                    display(item)
                ));
            }
            place = item.parent();
        }
    }
    Ok(())
}

/// A system that is not a Unix one writes no hook element.
#[cfg(not(unix))]
fn only_the_person_can_write(_program: &Path, _home: &Path) -> std::result::Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the case's own, made fresh.
    fn folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("kr-hooks-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&folder).expect("a folder");
        folder
    }

    /// The seam is the module's own: the read, the plan and the replacement are three calls, so the
    /// case saves the file between the read and the replacement as the agent can.
    #[test]
    fn a_file_saved_after_it_was_read_is_not_put_back_to_what_was_read() {
        let folder = folder();
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\"a\": 1}\n").expect("writes");
        let read = read_settings(&path).ok().flatten().expect("a file");
        // The agent saves in between.
        std::fs::write(&path, "{\"a\": 2, \"newer\": true}\n").expect("saves");
        let outcome = replace_settings(&path, Some(&read), "{\"a\": 1, \"hooks\": {}}\n").ok();
        assert_eq!(
            outcome,
            Some(Replaced::Superseded),
            "the replacement is not made"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("reads"),
            "{\"a\": 2, \"newer\": true}\n",
            "the newer bytes stay"
        );
        assert_eq!(
            std::fs::read_dir(&folder).expect("lists").count(),
            1,
            "no copy is left beside it"
        );
        // A file that is still what was read is replaced.
        let read = read_settings(&path).ok().flatten().expect("a file");
        let outcome = replace_settings(&path, Some(&read), "{\"a\": 3}\n").ok();
        assert_eq!(outcome, Some(Replaced::Done));
        assert_eq!(
            std::fs::read_to_string(&path).expect("reads"),
            "{\"a\": 3}\n"
        );
        // A file made where there was none is not replaced either.
        let other = folder.join("other.json");
        let outcome = replace_settings(&other, None, "{}\n").ok();
        assert_eq!(outcome, Some(Replaced::Done));
        std::fs::write(&other, "{\"theirs\": 1}\n").expect("saves");
        let outcome = replace_settings(&other, None, "{\"ours\": 1}\n").ok();
        assert_eq!(outcome, Some(Replaced::Superseded));
        assert_eq!(
            std::fs::read_to_string(&other).expect("reads"),
            "{\"theirs\": 1}\n"
        );
        std::fs::remove_dir_all(&folder).expect("cleans up");
    }

    /// A file this host made is deleted only when it is still the bytes that were read.
    #[test]
    fn a_file_saved_after_it_was_read_is_not_deleted() {
        let folder = folder();
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\n}\n").expect("writes");
        let read = read_settings(&path).ok().flatten().expect("a file");
        std::fs::write(&path, "{\"theirs\": 1}\n").expect("saves");
        let outcome = remove_settings_file(&path, &read).ok();
        assert_eq!(outcome, Some(Replaced::Superseded));
        assert!(path.is_file(), "the newer file is not deleted");
        let read = read_settings(&path).ok().flatten().expect("a file");
        assert_eq!(
            remove_settings_file(&path, &read).ok(),
            Some(Replaced::Done)
        );
        assert!(!path.exists());
        std::fs::remove_dir_all(&folder).expect("cleans up");
    }

    /// Empties the seams of the writer when a case ends, even by a failed assertion.
    struct SeamsReset;

    impl Drop for SeamsReset {
        fn drop(&mut self) {
            SEAMS.with(|seams| *seams.borrow_mut() = Seams::default());
        }
    }

    /// The last look runs the read's own access check. Here the check is a seam that passes at the
    /// read and refuses at the last look, as it does for a protection put on the file in between.
    #[test]
    fn a_protection_that_appeared_after_the_read_stops_the_replacement() {
        let folder = folder();
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\"a\": 1}\n").expect("writes");
        let _reset = SeamsReset;
        let calls = std::rc::Rc::new(std::cell::Cell::new(0_usize));
        let counted = std::rc::Rc::clone(&calls);
        SEAMS.with(|seams| {
            seams.borrow_mut().access = Some(Box::new(move |path: &Path| {
                counted.set(counted.get() + 1);
                if counted.get() < 2 {
                    return Ok(());
                }
                Err(ControllerError::PermissionDenied {
                    detail: format!("{} has an access list now", display(path)),
                })
            }));
        });
        let read = read_settings(&path).ok().flatten().expect("a file");
        assert_eq!(calls.get(), 1, "the read ran the check once");
        let outcome = replace_settings(&path, Some(&read), "{\"a\": 1, \"hooks\": {}}\n");
        assert!(
            matches!(&outcome, Err(Stop::Refused(words)) if words.contains("access list")),
            "the replacement is refused with the check's words"
        );
        assert_eq!(calls.get(), 2, "the last look ran the same check");
        assert_eq!(
            std::fs::read_to_string(&path).expect("reads"),
            "{\"a\": 1}\n",
            "the file is as it was"
        );
        // A check that cannot be read at the last look is a refusal of the hooks alone too.
        let later = std::rc::Rc::new(std::cell::Cell::new(0_usize));
        let counted = std::rc::Rc::clone(&later);
        SEAMS.with(|seams| {
            seams.borrow_mut().access = Some(Box::new(move |_: &Path| {
                counted.set(counted.get() + 1);
                if counted.get() < 2 {
                    return Ok(());
                }
                Err(ControllerError::Storage {
                    operation: "read the access state",
                    detail: "cannot tell".to_owned(),
                })
            }));
        });
        let read = read_settings(&path).ok().flatten().expect("a file");
        let outcome = replace_settings(&path, Some(&read), "{\"a\": 1, \"hooks\": {}}\n");
        assert!(
            matches!(&outcome, Err(Stop::Refused(words)) if words.contains("cannot tell")),
            "an access state that cannot be read at the last look stops the hooks alone"
        );
        assert_eq!(
            std::fs::read_dir(&folder).expect("lists").count(),
            1,
            "no copy is left beside it"
        );
        std::fs::remove_dir_all(&folder).expect("cleans up");
    }

    /// Where an access list can be set with the system's own call: a list put on the file after
    /// the read stops the replacement. This platform's case has not been run on the build host.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_access_list_set_after_the_read_stops_the_replacement() {
        /// The list that the case put on the file, taken off when this is dropped.
        struct Lifted(PathBuf);

        impl Drop for Lifted {
            fn drop(&mut self) {
                let _ = exacl::setfacl(&[&self.0], &[], None);
            }
        }

        let folder = folder();
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\"a\": 1}\n").expect("writes");
        let lifted = Lifted(path.clone());
        let _reset = SeamsReset;
        SEAMS.with(|seams| {
            seams.borrow_mut().before = Some(Box::new(|path: &Path| {
                exacl::setfacl(
                    &[path],
                    &[exacl::AclEntry::deny_group(
                        "everyone",
                        exacl::Perm::DELETE,
                        None,
                    )],
                    None,
                )
                .expect("restricts the file");
                Ok(())
            }));
        });
        let read = read_settings(&path).ok().flatten().expect("a file");
        let outcome = replace_settings(&path, Some(&read), "{\"a\": 1, \"hooks\": {}}\n");
        assert!(
            matches!(&outcome, Err(Stop::Refused(words)) if words.contains("access-control list")),
            "the replacement is refused"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("reads"),
            "{\"a\": 1}\n",
            "the file is as it was"
        );
        drop(lifted);
        std::fs::remove_dir_all(&folder).expect("cleans up");
    }

    /// The path is looked at by its identity once more after the file was compared: a new file put
    /// at the path in between is not replaced, and the next attempt reads it.
    #[cfg(unix)]
    #[test]
    fn a_file_put_at_the_path_after_the_comparison_is_not_replaced() {
        let folder = folder();
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\"a\": 1}\n").expect("writes");
        let _reset = SeamsReset;
        SEAMS.with(|seams| {
            seams.borrow_mut().between = Some(Box::new(|path: &Path| {
                let beside = path.with_extension("theirs");
                std::fs::write(&beside, "{\"theirs\": 1}\n").expect("writes");
                std::fs::rename(&beside, path).expect("puts it at the path");
            }));
        });
        let read = read_settings(&path).ok().flatten().expect("a file");
        let outcome = replace_settings(&path, Some(&read), "{\"ours\": 1}\n").ok();
        assert_eq!(
            outcome,
            Some(Replaced::Superseded),
            "the replacement is not made"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("reads"),
            "{\"theirs\": 1}\n",
            "the new file stays"
        );
        assert_eq!(
            std::fs::read_dir(&folder).expect("lists").count(),
            1,
            "no copy is left beside it"
        );
        std::fs::remove_dir_all(&folder).expect("cleans up");
    }
}
