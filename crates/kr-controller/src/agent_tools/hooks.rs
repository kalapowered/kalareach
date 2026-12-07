//! The hook elements an agent's settings carry, so that the host learns that an agent waits.
//!
//! An agent runs a command at its own events. This host adds ONE element for each event of
//! `CLAUDE_CODE_EVENTS` to the person's settings file, and each element runs `kr agent hook`
//! through one fixed shell line (`COMMAND_FORM`). The line names the absolute stable path of `kr`,
//! discards what the program prints, prints the fixed text `{}` and exits 0, whatever the program
//! did and also where it is not there or is an older release that does not know the subcommand,
//! so that no agent reads a failure or a word of this host as a request to block, allow or answer
//! what it was doing. The line is a stable interface: it lives in the person's
//! own file, so a later release finds its older elements by the digest it recorded and replaces
//! them in place.
//!
//! What an element is: a command that the agent runs with the agent's own rights, at each of its
//! events. An update or a rollback changes the program that the line runs, with no new consent from
//! the person, and code under the same account that can replace that program or edit the settings
//! file decides what the hook does.
//!
//! The settings file is the person's. Every other hook, matcher and time limit in it is kept byte
//! for byte, and so is the file's access mode. This host refuses, with the file untouched, a file
//! that is a link, that it cannot read or that is not a JSON document it can edit exactly, and
//! an element that runs `kr agent hook` and that this host did not write.

use std::path::{Path, PathBuf};

use kr_protocol::scalars::Digest256;
use kr_protocol::skill::{
    AgentTarget, AgentToolsParams, ChangeManifest, ChangeOperation, InstallScope,
};
use serde_json::Value;

use super::{
    CONFIGURATION_BY_HAND, ControllerError, InstallationRecord, Installer, PRIVATE, Removal,
    Result, digest_of, display, guard_access_controls, names_path, not_exact, under,
    write_atomically,
};
use crate::catalogue::native_bridge::json;

/// The events whose hook this host installs for Claude Code, each with the time limit, in seconds,
/// that its element carries: the session's end is cut at 1 second and every other event at 5.
///
/// This is the one place that names the hooked events. Codex gets a row of its own when a hook of
/// its settings is shown to fire at an approval request.
const CLAUDE_CODE_EVENTS: &[(&str, u32)] = &[
    ("PermissionRequest", 5),
    ("PermissionDenied", 5),
    ("PostToolUse", 5),
    ("PostToolUseFailure", 5),
    ("Elicitation", 5),
    ("ElicitationResult", 5),
    ("UserPromptSubmit", 5),
    ("Stop", 5),
    ("Interrupt", 5),
    ("StopFailure", 5),
    ("Notification", 5),
    ("SessionEnd", 1),
];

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
fn element_runs_agent_hook(element: &Value) -> bool {
    let direct = element.get("command").and_then(Value::as_str);
    let nested = element
        .get("hooks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|hook| hook.get("command").and_then(Value::as_str));
    direct.into_iter().chain(nested).any(runs_agent_hook)
}

/// One element of an event's array: where it is, what it says and its canonical digest.
struct Found {
    value: Value,
    digest: Digest256,
}

/// The refusal of a settings file this host will not write through.
fn refused(path: &Path, why: &str) -> ControllerError {
    ControllerError::PermissionDenied {
        detail: format!("{} {why}; {CONFIGURATION_BY_HAND}", display(path)),
    }
}

/// Reads a settings file for a change: `None` when there is none, and a refusal, with words and
/// nothing touched, for a link, a file that cannot be read and a document that is not JSON this
/// host can edit exactly.
fn read_settings(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(refused(
                path,
                "is a link, and this host does not write through a link",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(refused(
                path,
                &format!("cannot be examined ({})", error.kind()),
            ));
        }
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| refused(path, &format!("cannot be read ({})", error.kind())))?;
    json::Document::read(&text).map_err(|reason| not_exact(path, &reason))?;
    Ok(Some(text))
}

/// Returns the elements of the array `hooks.<event>`, in order, when it is there.
fn elements(path: &Path, text: &str, event: &str) -> Result<Vec<Found>> {
    let spans = json::elements_at(text, &["hooks", event])
        .map_err(|reason| not_exact(path, &reason))?
        .unwrap_or_default();
    spans
        .into_iter()
        .map(|span| {
            let value: Value = serde_json::from_str(&text[span])
                .map_err(|error| not_exact(path, &error.to_string()))?;
            let digest = digest_of(value.to_string().as_bytes());
            Ok(Found { value, digest })
        })
        .collect()
}

/// Returns the names of the events that the document hooks, in its order.
fn hooked_events(path: &Path, text: &str) -> Result<Vec<String>> {
    let document: Value =
        serde_json::from_str(text).map_err(|error| not_exact(path, &error.to_string()))?;
    Ok(document
        .get("hooks")
        .and_then(Value::as_object)
        .map(|hooks| hooks.keys().cloned().collect())
        .unwrap_or_default())
}

impl Installer {
    /// Returns the absolute path of `kr` the lines name, or `None` where this host writes no
    /// element: a path that is not absolute, or one with a character that a shell reads as more
    /// than itself. A line never carries the bare name, which the person's path would resolve to
    /// anything.
    fn hook_program(&self) -> Option<&str> {
        let program = self.executable.as_str();
        (Path::new(program).is_absolute()
            && program.chars().all(|character| {
                character.is_ascii_alphanumeric() || PATH_CHARACTERS.contains(character)
            }))
        .then_some(program)
    }

    /// Returns the text of the element for one event, and its canonical digest.
    pub(super) fn hook_element(
        &self,
        document: &HookDocument,
        seconds: u32,
    ) -> Option<(String, Digest256)> {
        let program = self.hook_program()?;
        let command = COMMAND_FORM
            .replace("{program}", program)
            .replace("{agent}", document.agent);
        let element = serde_json::json!({
            "hooks": [{ "type": "command", "command": command, "timeout": seconds }]
        });
        let text = element.to_string();
        let digest = digest_of(text.as_bytes());
        Some((text, digest))
    }

    /// Refuses, before anything is written, what the hook elements of an installation could not be
    /// written through: a settings file that is a link, that cannot be read or that is not JSON
    /// this host edits exactly, and an element that runs `kr agent hook` and that this host did
    /// not write.
    pub(super) fn check_hooks(
        &self,
        document: &HookDocument,
        recorded: Option<&InstallationRecord>,
    ) -> Result<()> {
        let path = document.path.as_path();
        let Some(text) = read_settings(path)? else {
            return Ok(());
        };
        guard_access_controls(path, CONFIGURATION_BY_HAND)?;
        for (event, _) in document.events {
            elements(path, &text, event)?;
        }
        for event in hooked_events(path, &text)? {
            for found in elements(path, &text, &event)? {
                if element_runs_agent_hook(&found.value)
                    && !owns(recorded, path, &event, &found.digest)
                {
                    return Err(ControllerError::PermissionDenied {
                        detail: format!(
                            "{} already has a hook for {event} that runs `kr agent hook` and that \
                             this host did not write; remove it before installing",
                            display(path)
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// Adds the element of each hooked event to the settings file, or brings an element of an
    /// earlier release up to this release's form in its place.
    pub(super) fn install_hooks(
        &self,
        params: &AgentToolsParams,
        document: &HookDocument,
        record: &mut InstallationRecord,
    ) -> Result<()> {
        // Where this host has no absolute path for `kr` it writes no element: a line never
        // carries the bare name, which the person's path would resolve to anything.
        if self.hook_program().is_none() {
            return Ok(());
        }
        let path = document.path.as_path();
        for &(event, seconds) in document.events {
            let Some((element, digest)) = self.hook_element(document, seconds) else {
                return Ok(());
            };
            let text = read_settings(path)?;
            let recorded = recorded_element(record, path, event);
            let present = match (&text, &recorded) {
                (Some(text), Some((recorded_digest, _))) => elements(path, text, event)?
                    .iter()
                    .position(|found| found.digest == *recorded_digest),
                _ => None,
            };
            if present.is_some() && recorded.as_ref().is_some_and(|(held, _)| *held == digest) {
                continue;
            }
            // The edited text, how many members the element made, and whether this host made the
            // document.
            let element_path = ["hooks", event];
            let (edited, created) = match (&text, present) {
                (Some(text), Some(index)) => {
                    let created = recorded.as_ref().map_or(0, |(_, created)| *created);
                    (
                        json::replace_element(text, &element_path, index, &element)
                            .map_err(|reason| not_exact(path, &reason))?,
                        created,
                    )
                }
                (Some(text), None) => {
                    let pushed = json::push_element(text, &element_path, &element)
                        .map_err(|reason| not_exact(path, &reason))?;
                    (pushed.text, pushed.created)
                }
                (None, _) => {
                    let value: Value = serde_json::from_str(&element)
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                    let created = serde_json::json!({ "hooks": { event: [value] } });
                    let pretty = serde_json::to_string_pretty(&created)
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                    (format!("{pretty}\n"), 2)
                }
            };
            let created_document = self.created_document(record, path) || text.is_none();
            if text.is_none()
                && let Some(parent) = path.parent()
            {
                std::fs::create_dir_all(parent).map_err(super::storage)?;
            }
            let planned = ChangeOperation::AddConfigurationEntry {
                path: display(path),
                entry: entry_name(event, created),
                digest,
                created_document,
            };
            self.confirm_existing(params, record, &planned)?;
            self.begin(params, record, planned.clone())?;
            write_atomically(path, edited.as_bytes(), PRIVATE)?;
            let written = std::fs::read_to_string(path).map_err(super::storage)?;
            if !elements(path, &written, event)?
                .iter()
                .any(|found| found.digest == digest)
            {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} did not keep the hook for {event}",
                    display(path)
                )));
            }
            // The element is written and read back, so the record may stop naming the one it
            // replaced: dropped earlier, a stop in between would leave an element nobody claims.
            record.manifest.operations.retain(|operation| {
                !matches!(operation, ChangeOperation::AddConfigurationEntry { path: held, entry, .. }
                    if names_path(held, path)
                        && parse_entry(entry).is_some_and(|(held_event, _)| held_event == event))
            });
            self.finish(params, record, planned)?;
        }
        Ok(())
    }

    /// Refuses, before a removal changes anything, a settings file it could not edit.
    pub(super) fn hook_removable(&self, path: &Path) -> Result<()> {
        read_settings(path).map(|_| ())
    }

    /// Returns whether an element with this digest is in the array of an event, for the pending
    /// notes of an installation that stopped.
    pub(super) fn hook_element_present(
        &self,
        path: &Path,
        event: &str,
        digest: &Digest256,
    ) -> Result<bool> {
        let Some(text) = read_settings(path)? else {
            return Ok(false);
        };
        Ok(elements(path, &text, event)?
            .iter()
            .any(|found| found.digest == *digest))
    }

    /// Removes one hook element, when it is still the one that was written.
    pub(super) fn remove_hook_element(
        &self,
        path: &Path,
        entry: &str,
        digest: Digest256,
        created_document: bool,
    ) -> Result<Removal> {
        let Some((event, created)) = parse_entry(entry) else {
            return Ok(Removal::Kept("it is not a hook element".to_owned()));
        };
        let Some(text) = read_settings(path)? else {
            return Ok(Removal::Kept("it is already gone".to_owned()));
        };
        let found = elements(path, &text, event)?;
        let Some(index) = found.iter().position(|found| found.digest == digest) else {
            return Ok(Removal::Kept(
                if found
                    .iter()
                    .any(|found| element_runs_agent_hook(&found.value))
                {
                    "it has changed since it was installed"
                } else {
                    "it is already gone"
                }
                .to_owned(),
            ));
        };
        let edited = json::remove_element(&text, &["hooks", event], index, created)
            .map_err(|reason| not_exact(path, &reason))?;
        let empty = json::Document::read(&edited).is_ok_and(|document| document.is_empty());
        if created_document && empty {
            std::fs::remove_file(path).map_err(super::storage)?;
            if let Some(parent) = path.parent() {
                super::sync_directory(parent, kr_flush::NameKind::File)?;
            }
            return Ok(Removal::Removed);
        }
        write_atomically(path, edited.as_bytes(), PRIVATE)?;
        Ok(Removal::Removed)
    }

    /// Says what no longer matches for one recorded hook element, or `None` when it is as written.
    pub(super) fn hook_drift(
        &self,
        path: &Path,
        entry: &str,
        digest: &Digest256,
    ) -> Result<Option<String>> {
        let Some((event, _)) = parse_entry(entry) else {
            return Ok(None);
        };
        let name = format!("hooks.{event}");
        let Some(text) = read_settings(path)? else {
            return Ok(Some(format!("{name} is missing from {}", display(path))));
        };
        let found = elements(path, &text, event)?;
        if found.iter().any(|found| found.digest == *digest) {
            return Ok(None);
        }
        Ok(Some(
            if found
                .iter()
                .any(|found| element_runs_agent_hook(&found.value))
            {
                format!("{name} in {} has changed", display(path))
            } else {
                format!("{name} is missing from {}", display(path))
            },
        ))
    }

    /// Says which hook elements this release would write that the record does not hold as this
    /// release writes them: none for an agent whose settings this host does not hook.
    pub(super) fn hook_gaps(&self, manifest: &ChangeManifest) -> Vec<String> {
        let Some(document) = document_for(&self.home, manifest.agent, manifest.scope) else {
            return Vec::new();
        };
        if self.hook_program().is_none() {
            return Vec::new();
        }
        let mut gaps = Vec::new();
        for &(event, seconds) in document.events {
            let Some((_, planned)) = self.hook_element(&document, seconds) else {
                continue;
            };
            let held = manifest
                .operations
                .iter()
                .find_map(|operation| match operation {
                    ChangeOperation::AddConfigurationEntry {
                        path,
                        entry,
                        digest,
                        ..
                    } if names_path(path, &document.path)
                        && parse_entry(entry).is_some_and(|(held, _)| held == event) =>
                    {
                        Some(*digest)
                    }
                    _ => None,
                });
            match held {
                None => gaps.push(format!(
                    "hooks.{event} is not installed in {}",
                    display(&document.path)
                )),
                Some(held) if held != planned => gaps.push(format!(
                    "hooks.{event} in {} was written by an earlier release",
                    display(&document.path)
                )),
                Some(_) => {}
            }
        }
        gaps
    }
}

/// Returns the digest and the made-count the record holds for one event's element.
fn recorded_element(
    record: &InstallationRecord,
    path: &Path,
    event: &str,
) -> Option<(Digest256, usize)> {
    record
        .manifest
        .operations
        .iter()
        .find_map(|operation| match operation {
            ChangeOperation::AddConfigurationEntry {
                path: held,
                entry,
                digest,
                ..
            } if names_path(held, path) => parse_entry(entry)
                .filter(|(held_event, _)| *held_event == event)
                .map(|(_, created)| (*digest, created)),
            _ => None,
        })
}

/// Returns true when a record of this host wrote the element with this digest under this event: as
/// a recorded change, or as a change it was in the middle of when an installation stopped.
fn owns(
    recorded: Option<&InstallationRecord>,
    path: &Path,
    event: &str,
    digest: &Digest256,
) -> bool {
    recorded.is_some_and(|record| {
        record
            .manifest
            .operations
            .iter()
            .chain(record.pending.iter())
            .any(|operation| {
                matches!(
                    operation,
                    ChangeOperation::AddConfigurationEntry { path: held, entry, digest: held_digest, .. }
                        if names_path(held, path)
                            && held_digest == digest
                            && parse_entry(entry).is_some_and(|(held_event, _)| held_event == event)
                )
            })
    })
}
