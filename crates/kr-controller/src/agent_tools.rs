//! Installing the contact skill, and undoing exactly what was installed.
//!
//! Section 11 asks for an installation recipe with exact files, hashes, version requirements and
//! removal operations, and for unrelated settings to be preserved. Three rules make that real
//! rather than hoped for.
//!
//! * **Every change is recorded with the digest of what it wrote.** The record is kept in this
//!   host's own state directory, not in the agent's, so an agent that rewrites its configuration
//!   cannot lose it. A removal undoes what the record owns, taking files and server entries before
//!   the directories that held them and a deeper directory before a shallower one, and stops at
//!   anything whose digest no longer matches, because a changed file is somebody's edit.
//! * **An entry is guarded rather than assumed.** An installation refuses to replace a server
//!   entry it did not write. That is what keeps an unrelated `kalareach` entry somebody else
//!   created from being overwritten and then removed.
//! * **The agent's file keeps what is not this host's.** A TOML configuration is edited in place
//!   with a format-preserving editor, so ordering and comments survive. A JSON configuration is
//!   read with the place of every member, and the entry is spliced into it and out of it with every
//!   byte that was there kept ([`json`]). A JSON document that names a member twice in any object
//!   is refused before anything is written: which of the two a reader keeps is the reader's choice,
//!   and a rewrite would keep one of the person's settings and lose the other.
//!
//! The skill files are compiled into this binary, so an installation needs nothing else on disk
//! and the digests it records are build-time facts.

use std::path::{Path, PathBuf};

use kr_flush::NameKind;
use kr_protocol::envelope::ParamsValue;
use kr_protocol::ids::{ActionId, ActorId};
use kr_protocol::scalars::{Digest256, Nullable};
use kr_protocol::skill::{
    AgentTarget, AgentToolsInstallResult, AgentToolsInstallUserResult, AgentToolsParams,
    AgentToolsRemoveResult, AgentToolsStatusResult, ChangeManifest, ChangeOperation, InstallIntent,
    InstallScope, InstalledFile, SERVER_NAME, SKILL_NAME, UnfinishedInstallation,
};
use kr_worker::broker::image::FileIdentity;
use serde_json::{Value, json};

use crate::catalogue::files::{
    PRIVATE, READABLE, WriteFailure, create_directory_durably, create_private_directory_durably,
    digest_of, display, guard_access_controls, hex, home_directory, missing_ancestors, storage,
    sync_directory, write_atomically, write_atomically_reporting,
};
use crate::catalogue::native_bridge::json;
use crate::error::{ControllerError, Result};
use crate::given::Recorded;

mod hooks;
mod leftovers;

/// The events hooked for an agent, for the cases that hold them to the hook command's table.
#[cfg(feature = "testing")]
pub use hooks::hooked_events;

/// The skill instructions, compiled in.
pub const SKILL_MD: &str = include_str!("../../../skills/kalareach-contact/SKILL.md");

/// The tool reference, compiled in.
pub const TOOLS_MD: &str = include_str!("../../../skills/kalareach-contact/TOOLS.md");

/// The versioned installation manifest, compiled in.
pub const MANIFEST_JSON: &str = include_str!("../../../skills/kalareach-contact/manifest.json");

/// The version this build installs.
pub const SKILL_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The arguments the tool server is launched with.
pub const ENTRY_ARGS: &[&str] = &["agent-tools", "--stdio"];

/// The variable an installation tells the tool server its client's deadline through.
///
/// The server cannot see a deadline the client never sends, and guessing one would either cut a
/// wait short or run past what the client allows. The installation knows: it is the side that
/// writes the deadline into the agent's configuration, so it writes the same number into the
/// environment the agent launches the server with.
pub const DEADLINE_VARIABLE: &str = "KR_TOOL_DEADLINE_MS";

/// What a person does where this host will not rewrite an agent's configuration document.
const CONFIGURATION_BY_HAND: &str = "add or remove the server with the agent's own command instead";

/// Where one agent keeps its skills and its tool-server configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Layout {
    /// The directory the skill package is written into.
    skills: PathBuf,
    /// The configuration document the server entry is added to, when there is one at this scope.
    configuration: Option<Configuration>,
}

/// One configuration document and how an entry is written into it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Configuration {
    path: PathBuf,
    format: Format,
    /// True when more than one agent reads this document.
    ///
    /// A project's `.mcp.json` is the shared case. Everything written into one has to be the same
    /// whichever agent's installation wrote it, because they are all reading one entry: an
    /// agent-specific field there would make the second installation rewrite the first's entry and
    /// leave its record describing something that is no longer in the file.
    shared: bool,
}

/// How one agent's configuration document is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    /// `[mcp_servers.<name>]` in a TOML document, edited in place.
    CodexToml,
    /// `mcpServers.<name>` with a command and its arguments.
    JsonCommandArgs,
    /// `mcp.<name>` with one command array and an enabled flag.
    JsonLocalCommandList,
}

impl Format {
    /// Returns the top-level key this document holds servers under, in its own spelling.
    const fn key(self) -> &'static str {
        match self {
            Self::CodexToml => "mcp_servers",
            Self::JsonLocalCommandList => "mcp",
            Self::JsonCommandArgs => "mcpServers",
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteStage {
    Manifest,
    Receipt,
    Promotion,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum WriteFault {
    Before(WriteStage),
    Flush(WriteStage),
}

#[cfg(test)]
impl Installer {
    fn before_write(&self, stage: WriteStage) -> Result<Option<kr_flush::testing::RefusedFlushes>> {
        match self.fault {
            Some(WriteFault::Before(fail)) if stage == fail => {
                Err(storage(std::io::Error::other("refused write")))
            }
            Some(WriteFault::Flush(fail)) if stage == fail => {
                let directory = if stage == WriteStage::Receipt {
                    self.records.join("actions")
                } else {
                    self.records.clone()
                };
                Ok(Some(kr_flush::testing::refuse_flushes_of(directory)))
            }
            _ => Ok(None),
        }
    }
}

/// Installs, inspects and removes the contact skill for one agent.
#[derive(Clone, Debug)]
pub struct Installer {
    /// The operating-system user's home directory, which every user-scope layout hangs off.
    home: PathBuf,
    /// Where this host records what it installed.
    records: PathBuf,
    /// The command an agent runs to reach the tools.
    executable: String,
    #[cfg(test)]
    after_server_open: Option<fn(&Path)>,
    #[cfg(test)]
    before_server_commit: Option<fn(&Path)>,
    #[cfg(test)]
    after_server_commit: Option<fn(&Path)>,
    #[cfg(test)]
    before_skill_write: Option<fn(&Path)>,
    #[cfg(test)]
    before_journal_write: Option<fn(&Path, InstallationState)>,
    #[cfg(test)]
    before_migration: Option<fn(&Path)>,
    #[cfg(test)]
    fault: Option<WriteFault>,
}

impl Installer {
    /// Builds an installer for this host.
    #[must_use]
    pub fn new(home: PathBuf, records: PathBuf, executable: String) -> Self {
        Self {
            home,
            records,
            executable,
            #[cfg(test)]
            after_server_open: None,
            #[cfg(test)]
            before_server_commit: None,
            #[cfg(test)]
            after_server_commit: None,
            #[cfg(test)]
            before_skill_write: None,
            #[cfg(test)]
            before_journal_write: None,
            #[cfg(test)]
            before_migration: None,
            #[cfg(test)]
            fault: None,
        }
    }

    /// Builds an installer from this process's own surroundings.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when this user has no home directory, which is
    /// where every agent keeps its configuration.
    pub fn discover(state_dir: &Path) -> Result<Self> {
        let home = home_directory().ok_or_else(|| {
            ControllerError::InvalidArgument(
                "this user has no home directory, so no agent configuration can be found"
                    .to_owned(),
            )
        })?;
        Ok(Self::new(
            home,
            state_dir.join("agent-tools"),
            entry_command(),
        ))
    }

    /// Installs the skill and registers the tool server.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the scope needs a project directory that
    /// was not given, and [`ControllerError::PermissionDenied`] when a server entry under this
    /// name exists and was not written by this host.
    pub fn install(&self, params: &AgentToolsParams) -> Result<AgentToolsInstallResult> {
        let layout = self.layout(params)?;
        let InstallationWrites { documents, server } =
            self.check_before_writing(params, &layout, self.recorded(params)?.as_ref())?;
        // A record an earlier build named differently is carried onto the name this one gives it,
        // here rather than in a read, so it happens once and under this mutation's own lock.
        self.migrate_records(params)?;
        let existing = self.recorded(params)?;
        if let Some(existing) = existing.as_ref()
            && existing.is_complete()
            && self.drift(existing)?.is_empty()
        {
            return Ok(AgentToolsInstallResult {
                manifest: existing.manifest.clone(),
                already_installed: true,
                unresolved: Vec::new(),
                next_steps: Vec::new(),
            });
        }
        let protected = existing.as_ref().is_some_and(InstallationRecord::protected);
        let superseded_removals = existing
            .as_ref()
            .and_then(|record| record.superseded_removals);
        let version = existing
            .as_ref()
            .map_or(InstallationRecord::WITH_HOOKS, |prior| prior.version);
        let root = layout.skills.clone();
        // What this host already did keeps its place. An installation that repairs one file must
        // not drop the claim it holds on the others or on its configuration entry, because a claim
        // it drops is a claim it will later refuse to replace and will not remove.
        let (previous, carried) = existing.map_or_else(
            || {
                (
                    ChangeManifest {
                        skill_version: SKILL_VERSION.to_owned(),
                        agent: params.agent,
                        scope: params.scope,
                        root: display(&root),
                        entry_point: self.entry_point(),
                        operations: Vec::new(),
                    },
                    Vec::new(),
                )
            },
            // Whatever an earlier attempt was in the middle of stays unresolved until something
            // resolves it. A repair that quietly dropped the note would leave a change nobody can
            // account for and a record that says everything is accounted for.
            |existing| (existing.manifest, existing.pending),
        );
        let mut record = InstallationRecord {
            version,
            superseded_removals,
            state: if protected {
                InstallationState::Reinstalling
            } else {
                InstallationState::Installing
            },
            manifest: previous,
            pending: carried,
        };
        record.manifest.skill_version = SKILL_VERSION.to_owned();
        record.manifest.root = display(&root);
        record.manifest.entry_point = self.entry_point();

        // Each change is noted before it happens and recorded after it. A crash between the two
        // leaves the note, which says the change may or may not have happened: a removal reports
        // it rather than undoing something this host may never have written.
        for directory in missing_ancestors(&root) {
            let operation = ChangeOperation::CreateDirectory {
                path: display(&directory),
            };
            self.begin(params, &mut record, operation.clone())?;
            self.settle_directory(params, &mut record, &directory, operation)?;
        }
        for document in documents {
            self.write_skill(params, &mut record, document)?;
        }
        // A note about a directory this run did not create resolves to nothing: the directory is
        // either there, in which case something else made it and this host does not claim it, or
        // it is not, in which case there is nothing to claim. Either way a removal would leave it,
        // so the note says nothing a reader needs and is dropped rather than carried for ever.
        record
            .pending
            .retain(|noted| !matches!(noted, ChangeOperation::CreateDirectory { .. }));
        self.write(params, &record)?;
        if let Some((configuration, before)) = server {
            // The directory the document lives in is part of the installation when this host has
            // to create it, so it is recorded like any other change.
            if let Some(parent) = configuration.path.parent() {
                for directory in missing_ancestors(parent) {
                    let operation = ChangeOperation::CreateDirectory {
                        path: display(&directory),
                    };
                    self.begin(params, &mut record, operation.clone())?;
                    self.settle_directory(params, &mut record, &directory, operation)?;
                }
            }
            self.write_entry(params, &mut record, configuration, before)?;
        }
        // The hook elements of the agent's own settings, where this host writes any. A refusal of
        // this layer stops the hooks alone: it comes back as words for the person, and the
        // installation above stands as it is where no hook is asked for.
        let hook_notes = match hooks::document_for(&self.home, params.agent, params.scope) {
            Some(document) => self.install_hooks(params, &document, &mut record)?,
            None => hooks::HookNotes::default(),
        };
        // What this run could not account for. Every change it made resolved its own note, and a
        // note about a directory was dropped above, so anything still here belongs to an earlier
        // attempt and names something this installation no longer touches. It is reported, and the
        // record stays open, because claiming an installation finished while something it may have
        // written is unaccounted for is the claim this whole record exists to avoid.
        let mut unresolved: Vec<String> = record
            .pending
            .iter()
            .map(|operation| {
                format!(
                    "{} may or may not have been written by an earlier attempt; this host does \
                     not claim it, `kr skill remove` will not undo it, and it has to be looked at \
                     by hand",
                    operation.path()
                )
            })
            .collect();
        // A protected reinstall stays protected until the explicit action has settled.
        if !protected && unresolved.is_empty() {
            record.state = InstallationState::Installed;
        }
        #[cfg(test)]
        let _fault = self.before_write(WriteStage::Manifest)?;
        self.write(params, &record)?;
        unresolved.extend(hook_notes.unresolved);
        if protected && unresolved.is_empty() {
            unresolved.extend(self.drift(&record)?);
        }
        Ok(AgentToolsInstallResult {
            manifest: record.manifest,
            already_installed: false,
            unresolved,
            next_steps: hook_notes.next_steps,
        })
    }

    fn write_skill(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        document: SkillWrite,
    ) -> Result<()> {
        let SkillWrite {
            path,
            contents,
            before,
        } = document;
        let operation = ChangeOperation::WriteFile {
            path: display(&path),
            digest: digest_of(contents.as_bytes()),
            replaced_digest: Nullable(before.digest()),
        };
        // Only the file seen at preflight can confirm an earlier note. A missing file ends
        // the earlier claim, even if a new file later appears with the same bytes.
        if before == SkillFile::Missing {
            record
                .manifest
                .operations
                .retain(|op| !same_target(op, &operation));
        } else {
            self.confirm_existing(params, record, &operation, before.digest())?;
        }
        self.begin(params, record, operation.clone())?;
        #[cfg(test)]
        if let Some(before_write) = self.before_skill_write {
            before_write(&path);
        }
        // The shared writer repeats this check before each rename, including a retry on Windows.
        let changed = || {
            self.check_parents(params, &path)?;
            if before != SkillFile::Missing
                && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            {
                guard_access_controls(&path, SKILL_ACCESS_REMEDY)?;
            }
            Ok(SkillFile::read(&path)? != before)
        };
        let error = match write_atomically_reporting(&path, contents.as_bytes(), READABLE, &changed)
        {
            Ok(true) => return self.finish(params, record, operation),
            // The rename happened. Leave the note for recovery even if the flush failed.
            Err(WriteFailure::Unsynced(error)) => return Err(error),
            Err(WriteFailure::System(error)) => storage(error),
            Err(WriteFailure::Checked(error)) => error,
            Ok(false) => {
                record
                    .manifest
                    .operations
                    .retain(|op| !same_target(op, &operation));
                ControllerError::PermissionDenied {
                    detail: format!("{} changed during installation", display(&path)),
                }
            }
        };
        // No replacement happened. The next install must never use this attempt's note
        // to claim a file that appeared while the write was pending.
        record.pending.retain(|op| !same_target(op, &operation));
        self.write(params, record)?;
        Err(error)
    }

    /// Records a directory this installation created, or forgets one it did not.
    ///
    /// A directory that was already there when the call ran belongs to whatever made it. Claiming
    /// it would let a later removal delete somebody else's, so the note is simply dropped.
    fn settle_directory(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        directory: &Path,
        operation: ChangeOperation,
    ) -> Result<()> {
        self.check_parents(params, directory)?;
        if create_directory_durably(directory)? {
            self.finish(params, record, operation)
        } else {
            record
                .pending
                .retain(|noted| !same_target(noted, &operation));
            self.write(params, record)
        }
    }

    /// Confirms what an earlier attempt left where this one is about to write.
    ///
    /// A note says this host was writing something to that place and could not confirm it. Where
    /// what is there is exactly what the note names, preflight has already decided it is this
    /// host's own unfinished work, and recording that is what keeps the claim: the note is about to
    /// be replaced by one for the new content, and the evidence for what is on disk now would go
    /// with it. Confirming first means a replacement that fails half way leaves a record that still
    /// accounts for what is there.
    fn confirm_existing(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        planned: &ChangeOperation,
        present: Option<Digest256>,
    ) -> Result<()> {
        let Some(noted) = record
            .pending
            .iter()
            .find(|noted| same_target(noted, planned))
            .cloned()
        else {
            return Ok(());
        };
        let holds = match &noted {
            ChangeOperation::WriteFile { digest, .. }
            | ChangeOperation::AddConfigurationEntry { digest, .. } => present == Some(*digest),
            ChangeOperation::CreateDirectory { .. } => false,
        };
        if !holds {
            return Ok(());
        }
        record.pending.retain(|noted| !same_target(noted, planned));
        merge(&mut record.manifest.operations, noted);
        self.write(params, record)
    }

    /// Notes a change this installation is about to make.
    fn begin(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        operation: ChangeOperation,
    ) -> Result<()> {
        merge(&mut record.pending, operation);
        self.write(params, record)
    }

    /// Records a change this installation has made.
    fn finish(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        operation: ChangeOperation,
    ) -> Result<()> {
        // The note this change left is resolved, and only that one: a note some earlier attempt
        // left about a different target is still unresolved.
        record
            .pending
            .retain(|noted| !same_target(noted, &operation));
        merge(&mut record.manifest.operations, operation);
        self.write(params, record)
    }

    /// Returns whether a recorded entry says this host created the document it is in.
    fn created_document(&self, record: &InstallationRecord, path: &Path) -> bool {
        record.manifest.operations.iter().any(|operation| {
            matches!(
                operation,
                ChangeOperation::AddConfigurationEntry {
                    path: recorded,
                    created_document: true,
                    ..
                } if names_path(recorded, path)
            )
        })
    }

    /// Returns the digest the configuration entry will have once it is written.
    ///
    /// The plan carries it so a removal after an interrupted installation can tell the entry this
    /// host wrote from one somebody else put there.
    fn planned_entry_digest(&self, configuration: &Configuration, agent: AgentTarget) -> Digest256 {
        let declaring = (!configuration.shared).then_some(agent);
        if configuration.format == Format::CodexToml {
            let mut entry = toml_edit::Table::new();
            entry["command"] = toml_edit::value(self.executable.clone());
            let mut args = toml_edit::Array::new();
            for argument in ENTRY_ARGS {
                args.push(*argument);
            }
            entry["args"] = toml_edit::value(args);
            if let Some((field, seconds)) = declaring.and_then(deadline_field)
                && let Some(seconds) = seconds.as_i64()
            {
                entry[field] = toml_edit::value(seconds);
            }
            if let Some(milliseconds) = declaring.and_then(deadline_milliseconds) {
                let mut environment = toml_edit::InlineTable::new();
                environment.insert(DEADLINE_VARIABLE, milliseconds.to_string().into());
                entry["env"] = toml_edit::value(environment);
            }
            return digest_of(toml_edit::Item::Table(entry).to_string().trim().as_bytes());
        }
        digest_of(
            self.entry_value(configuration.format, declaring)
                .to_string()
                .as_bytes(),
        )
    }

    /// Reports what is installed, and what no longer matches what was written.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read.
    pub fn status(&self, params: &AgentToolsParams) -> Result<AgentToolsStatusResult> {
        let layout = self.layout(params)?;
        let recorded = self.recorded(params)?;
        let Some(record) = recorded
            .as_ref()
            .filter(|record| record.state != InstallationState::Removed)
        else {
            let mut drift = Vec::new();
            if let Some(removed) = recorded.as_ref() {
                drift.extend(self.unclaimed_changes(params, &layout, removed));
            } else if params.scope == InstallScope::User
                && self.removal_evidence(params.agent)?.choice.is_some()
            {
                drift.push("The installation journal is missing. Check files and hooks by hand. Status cannot confirm what remains.".to_owned());
            }
            return Ok(AgentToolsStatusResult {
                agent: params.agent,
                scope: params.scope,
                root: display(&layout.skills),
                installed: false,
                skill_version: Nullable::null(),
                files: Vec::new(),
                drift,
                removal: Vec::new(),
            });
        };
        let manifest = &record.manifest;
        let mut files = Vec::new();
        for operation in &manifest.operations {
            if let ChangeOperation::WriteFile { path, digest, .. } = operation {
                files.push(InstalledFile {
                    path: path.clone(),
                    expected_digest: *digest,
                    actual_digest: Nullable(SkillFile::read(Path::new(path))?.digest()),
                });
            }
        }
        let mut drift = self.drift(record)?;
        if params.scope == InstallScope::User
            && !record.protected()
            && self
                .removal_evidence(params.agent)?
                .protection(Some(record))
                .is_some()
        {
            drift.push(format!(
                "A removal conflicts with this installation. Check files and hooks. Run `kr skill remove --agent {agent} --scope user` to keep it off or `kr skill install --agent {agent} --scope user` to reinstall.",
                agent = params.agent
            ));
        }
        if record.state == InstallationState::Removing {
            drift.extend(self.unclaimed_changes(params, &layout, record));
            drift.push(format!(
                "removal stopped before it finished. Check remaining files and hooks by hand. Run `kr skill remove --agent {} --scope user` again",
                params.agent
            ));
        } else if record.state == InstallationState::Reinstalling {
            drift.push(format!(
                "reinstallation is unconfirmed. Run `kr skill install --agent {} --scope user` again",
                params.agent
            ));
        } else if !record.is_complete() {
            drift.push(format!(
                "an installation of {} at {} scope was begun and did not finish; `kr skill \
                 remove --agent {} --scope {}` undoes what it recorded",
                params.agent, params.scope, params.agent, params.scope
            ));
        }
        drift.extend(record.pending_warnings());
        Ok(AgentToolsStatusResult {
            agent: params.agent,
            scope: params.scope,
            root: manifest.root.clone(),
            installed: record.is_complete(),
            skill_version: Nullable::some(manifest.skill_version.clone()),
            files,
            drift,
            // The order a removal would actually use, so what this reports is what would happen.
            removal: removal_order(&manifest.operations)
                .into_iter()
                .cloned()
                .collect(),
        })
    }

    /// Undoes exactly what an installation recorded.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read or a file cannot be removed.
    pub fn remove(&self, params: &AgentToolsParams) -> Result<AgentToolsRemoveResult> {
        // The record is read, and read as valid, before anything is moved: a record this build
        // does not understand must not change its name on the way to being refused.
        let layout = self.layout(params)?;
        let mut journal = self.removal_journal(params)?;
        let read = journal
            .as_ref()
            .map(|(path, bytes)| self.parse_at(params, path, bytes))
            .transpose()?;
        let read = self.removable_from(params, read)?;
        let mut retained = Vec::new();
        let Some(mut record) = read.filter(|record| record.state != InstallationState::Removed)
        else {
            if params.scope == InstallScope::User {
                retained.extend(self.finish_user_removal(params, &layout, &mut journal)?);
                self.migrate_records(params)?;
            }
            if retained.is_empty() {
                retained.push(format!(
                    "this host has no record of installing {SKILL_NAME} for {} at {} scope",
                    params.agent, params.scope
                ));
            }
            return Ok(AgentToolsRemoveResult {
                agent: params.agent,
                scope: params.scope,
                removed: Vec::new(),
                retained,
            });
        };
        if params.scope == InstallScope::User {
            record.state = InstallationState::Removing;
            record.superseded_removals = None;
            record.version = InstallationRecord::VERSION;
            self.replace_journal(params, &mut journal, &record)?;
            self.migrate_records(params)?;
            if let Some((path, _)) = &mut journal {
                *path = self.record_path(params);
            }
        }
        let mut removed = Vec::new();
        retained.extend(record.pending_warnings());
        // What was recorded, in the order a removal can actually carry out: the files and the
        // configuration entries first, then the directories, deepest first. Record order is the
        // order the installation wrote things, and a repair can put a directory after the files
        // inside it, which reversed would try to remove a directory that is not empty yet.
        // The hook elements first, the last one written first, all in one edit of their file that
        // is checked, before it is written, against every recorded element.
        // Relinquish a claim before its undo. A crash after unlink, even before
        // the directory flush, must never give us a claim on a replacement.
        let mut remaining = record.clone();
        if remaining
            .manifest
            .operations
            .iter()
            .any(hooks::is_hook_operation)
        {
            remaining
                .manifest
                .operations
                .retain(|op| !hooks::is_hook_operation(op));
            self.replace_journal(params, &mut journal, &remaining)?;
            for operation in record
                .manifest
                .operations
                .iter()
                .filter(|op| hooks::is_hook_operation(op))
            {
                self.check_parents(params, Path::new(operation.path()))?;
            }
            let (gone, stays) = self.remove_hooks(&record)?;
            removed.extend(gone);
            retained.extend(stays);
        }
        for operation in removal_order(&record.manifest.operations) {
            if hooks::is_hook_operation(operation) {
                continue;
            }
            let path = Path::new(operation.path());
            self.check_parents(params, path)?;
            let mut retire = || {
                if params.scope == InstallScope::User {
                    remaining.manifest.operations.retain(|op| op != operation);
                    self.replace_journal(params, &mut journal, &remaining)?;
                }
                self.check_parents(params, path)
            };
            match operation {
                ChangeOperation::WriteFile { path, digest, .. } => {
                    let file = SkillFile::read(Path::new(path))?;
                    retire()?;
                    match SkillFile::read(Path::new(path))? {
                        SkillFile::Missing => retained.push(format!("{path} is already gone")),
                        // Somebody edited it after this host wrote it. That edit is theirs, and a
                        // removal that deleted it would be deleting their work.
                        found if found.digest() != Some(*digest) || file != found => {
                            retained.push(format!("{path} has changed since it was installed"));
                        }
                        _ => {
                            std::fs::remove_file(path).map_err(storage)?;
                            if let Some(parent) = Path::new(path).parent() {
                                sync_directory(parent, NameKind::File)?;
                            }
                            removed.push(operation.clone());
                        }
                    }
                }
                ChangeOperation::AddConfigurationEntry {
                    path,
                    entry,
                    digest,
                    created_document,
                } => {
                    let server = self.server_document(Path::new(path))?;
                    retire()?;
                    match self.remove_entry(
                        Path::new(path),
                        entry_key(entry),
                        *digest,
                        *created_document,
                        params,
                        server,
                    )? {
                        Removal::Removed => removed.push(operation.clone()),
                        Removal::Kept(reason) => {
                            retained.push(format!("{entry} in {path}: {reason}"));
                        }
                        Removal::Changed(before) => {
                            // No undo happened. A save elsewhere in the same
                            // document leaves this entry available for a retry.
                            let path = Path::new(path);
                            if params.scope == InstallScope::User
                                && self.same_server_entry(
                                    path,
                                    &before,
                                    entry_key(entry),
                                    digest,
                                )?
                            {
                                remaining.manifest.operations.push(operation.clone());
                                self.replace_journal(params, &mut journal, &remaining)?;
                            }
                            return Err(configuration_changed(path));
                        }
                    }
                }
                ChangeOperation::CreateDirectory { path } => {
                    let directory = directory_identity(Path::new(path))?;
                    retire()?;
                    if directory.is_none() || directory_identity(Path::new(path))? != directory {
                        retained.push(format!("{path} is gone or has changed"));
                        continue;
                    }
                    match std::fs::remove_dir(path) {
                        Ok(()) => {
                            if let Some(parent) = Path::new(path).parent() {
                                sync_directory(parent, NameKind::Directory)?;
                            }
                            removed.push(operation.clone());
                        }
                        Err(_) => retained.push(format!("{path} is not empty")),
                    }
                }
            }
        }
        if params.scope == InstallScope::User {
            retained.extend(self.finish_user_removal(params, &layout, &mut journal)?);
        } else if let Some((path, _)) = &journal {
            if self.removal_journal(params)? != journal {
                return Err(changed_record(path));
            }
            std::fs::remove_file(path).map_err(storage)?;
            sync_directory(&self.records, NameKind::File)?;
        }
        Ok(AgentToolsRemoveResult {
            agent: params.agent,
            scope: params.scope,
            removed,
            retained,
        })
    }

    fn finish_user_removal(
        &self,
        params: &AgentToolsParams,
        layout: &Layout,
        journal: &mut Option<(PathBuf, Vec<u8>)>,
    ) -> Result<Vec<String>> {
        let removed = self.removed_record(params)?;
        self.replace_journal(params, journal, &removed)?;
        // A foreign hook can share the file we just edited. Inspect the final
        // layout with no claims left, before the caller saves the receipt.
        Ok(self.unclaimed_changes(params, layout, &removed))
    }

    fn removal_journal(&self, params: &AgentToolsParams) -> Result<Option<(PathBuf, Vec<u8>)>> {
        self.record_source(params)?
            .map(|path| {
                let bytes = std::fs::read(&path).map_err(storage)?;
                Ok((path, bytes))
            })
            .transpose()
    }

    // Compare both the selected name and its exact contents, including on a
    // Windows retry. A competing record invalidates the remaining undos.
    fn replace_journal(
        &self,
        params: &AgentToolsParams,
        previous: &mut Option<(PathBuf, Vec<u8>)>,
        record: &InstallationRecord,
    ) -> Result<()> {
        use crate::catalogue::files::write_atomically_unless;

        create_private_directory_durably(&self.records)?;
        let path = previous
            .as_ref()
            .map_or_else(|| self.record_path(params), |(path, _)| path.clone());
        let bytes = record.bytes()?;
        let changed = || {
            #[cfg(test)]
            if let Some(before) = self.before_journal_write {
                before(&path, record.state);
            }
            Ok(self.removal_journal(params)? != *previous)
        };
        if !write_atomically_unless(&path, &bytes, PRIVATE, &changed)? {
            return Err(changed_record(&path));
        }
        *previous = Some((path, bytes));
        Ok(())
    }

    fn removed_record(&self, params: &AgentToolsParams) -> Result<InstallationRecord> {
        Ok(InstallationRecord {
            version: InstallationRecord::VERSION,
            superseded_removals: None,
            state: InstallationState::Removed,
            manifest: ChangeManifest {
                agent: params.agent,
                scope: params.scope,
                root: display(&self.layout(params)?.skills),
                skill_version: SKILL_VERSION.to_owned(),
                entry_point: Vec::new(),
                operations: Vec::new(),
            },
            pending: Vec::new(),
        })
    }

    /// Returns what no longer matches the record, in the words a person reads.
    fn drift(&self, record: &InstallationRecord) -> Result<Vec<String>> {
        let manifest = &record.manifest;
        let mut drift = Vec::new();
        for operation in &manifest.operations {
            match operation {
                ChangeOperation::WriteFile { path, digest, .. } => {
                    match SkillFile::read(Path::new(path))? {
                        SkillFile::Missing => drift.push(format!("{path} is missing")),
                        found if found.digest() != Some(*digest) => {
                            drift.push(format!("{path} has changed since it was installed"));
                        }
                        _ => {}
                    }
                }
                // The hook elements are read together, from one read of their file, below.
                ChangeOperation::AddConfigurationEntry { entry, .. }
                    if hooks::parse_entry(entry).is_some() => {}
                ChangeOperation::AddConfigurationEntry {
                    path,
                    entry,
                    digest,
                    ..
                } => match self.entry_digest_under(Path::new(path), entry_key(entry))? {
                    None => drift.push(format!("{entry} is missing from {path}")),
                    Some(found) if found != *digest => {
                        drift.push(format!("{entry} in {path} has changed"));
                    }
                    Some(_) => {}
                },
                ChangeOperation::CreateDirectory { path } => {
                    if !Path::new(path).is_dir() {
                        drift.push(format!("{path} is missing"));
                    }
                }
            }
        }
        drift.extend(self.hooks_drift(record)?);
        if manifest.skill_version != SKILL_VERSION {
            drift.push(format!(
                "version {} is installed and this host carries {SKILL_VERSION}",
                manifest.skill_version
            ));
        }
        if record.state != InstallationState::Removing {
            drift.extend(self.hook_gaps(record));
        }
        Ok(drift)
    }

    /// Returns the command an agent runs to reach the tools.
    fn entry_point(&self) -> Vec<String> {
        let mut entry = vec![self.executable.clone()];
        entry.extend(ENTRY_ARGS.iter().map(|argument| (*argument).to_owned()));
        entry
    }

    /// Only a claim that predates this attempt can authorise replacement.
    fn write_entry(
        &self,
        params: &AgentToolsParams,
        record: &mut InstallationRecord,
        configuration: &Configuration,
        mut before: ServerDocument,
    ) -> Result<()> {
        let path = &configuration.path;
        let key = configuration.format.key();
        let present = Self::entry_digest(path, key, before.text.as_deref())?;
        let digest = self.planned_entry_digest(configuration, params.agent);
        let mut operation = ChangeOperation::AddConfigurationEntry {
            path: display(path),
            entry: format!("{key}.{SERVER_NAME}"),
            digest,
            created_document: before.text.is_none(),
        };
        if present.is_none() {
            // A missing entry ends any old claim, even if an identical entry appears later.
            record
                .manifest
                .operations
                .retain(|op| !same_target(op, &operation));
            record.pending.retain(|op| !same_target(op, &operation));
            self.write(params, record)?;
        } else {
            self.confirm_existing(params, record, &operation, present)?;
            if let ChangeOperation::AddConfigurationEntry {
                created_document, ..
            } = &mut operation
            {
                *created_document = self.created_document(record, path);
            }
        }
        // Installation may have created missing directories since preflight.
        let parents = self.server_parents(path)?;
        if !parents.starts_with(&before.parents) {
            return Err(configuration_changed(path));
        }
        before.parents = parents;
        let declaring = (!configuration.shared).then_some(params.agent);
        let text = before.text.as_deref();
        let edited = match configuration.format {
            Format::CodexToml => {
                Some(self.toml_entry(path, declaring, text.unwrap_or_default())?)
            }
            format => self.json_entry(path, format, declaring, text)?,
        };
        // A shared entry that needs no change still has to be the file we inspected.
        before.verify(self, path)?;
        let Some(edited) = edited else {
            if present != Some(digest) {
                return Err(configuration_changed(path));
            }
            return self.finish(params, record, operation);
        };
        self.begin(params, record, operation.clone())?;
        let changed = || self.server_changed(path, &before);
        let failure = match write_atomically_reporting(path, edited.as_bytes(), PRIVATE, &changed) {
            Ok(true) => {
                #[cfg(test)]
                if let Some(after) = self.after_server_commit {
                    after(path);
                }
                // A save after the rename cannot supply the digest we claim.
                let written = self.server_document(path);
                match written {
                    Ok(found)
                        if found.parents == before.parents
                            && found.text.as_deref() == Some(edited.as_str())
                            && Self::entry_digest(path, key, found.text.as_deref())?
                                == Some(digest) =>
                    {
                        return self.finish(params, record, operation);
                    }
                    Ok(_) => configuration_changed(path),
                    Err(error) => error,
                }
            }
            // The rename happened. Keep the note until recovery accounts for it.
            Err(WriteFailure::Unsynced(error)) => return Err(error),
            Err(WriteFailure::Checked(error)) => error,
            Err(WriteFailure::System(error)) => storage(error),
            Ok(false) => configuration_changed(path),
        };
        record.pending.retain(|op| !same_target(op, &operation));
        self.write(params, record)?;
        Err(failure)
    }

    fn toml_entry(&self, path: &Path, agent: Option<AgentTarget>, text: &str) -> Result<String> {
        let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| {
            ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
        })?;
        let servers = document
            .entry("mcp_servers")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let table = servers.as_table_mut().ok_or_else(|| {
            ControllerError::InvalidArgument(format!(
                "{} holds something other than a table of servers",
                display(path)
            ))
        })?;
        table.set_implicit(true);
        let mut entry = toml_edit::Table::new();
        entry["command"] = toml_edit::value(self.executable.clone());
        let mut args = toml_edit::Array::new();
        for argument in ENTRY_ARGS {
            args.push(*argument);
        }
        entry["args"] = toml_edit::value(args);
        if let Some((field, seconds)) = agent.and_then(deadline_field)
            && let Some(seconds) = seconds.as_i64()
        {
            entry[field] = toml_edit::value(seconds);
        }
        if let Some(milliseconds) = agent.and_then(deadline_milliseconds) {
            let mut environment = toml_edit::InlineTable::new();
            environment.insert(DEADLINE_VARIABLE, milliseconds.to_string().into());
            entry["env"] = toml_edit::value(environment);
        }
        table.insert(SERVER_NAME, toml_edit::Item::Table(entry));
        Ok(document.to_string())
    }

    /// Splices one member into a JSON document, or returns None for an unchanged entry.
    fn json_entry(
        &self,
        path: &Path,
        format: Format,
        agent: Option<AgentTarget>,
        original: Option<&str>,
    ) -> Result<Option<String>> {
        let key = format.key();
        let members = [key, SERVER_NAME];
        let value = self.entry_value(format, agent);
        let entry = value.to_string();
        let edited = match original {
            // A document this host creates holds the entry and the container on the way to it.
            None => {
                let text = serde_json::to_string_pretty(&json!({ key: { SERVER_NAME: value } }))
                    .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                Some(format!("{text}\n"))
            }
            Some(text) => {
                let document =
                    json::Document::read(text).map_err(|reason| not_exact(path, &reason))?;
                let present = document
                    .value_at(text, &members)
                    .map_err(|_| not_servers(key, path))?;
                match present {
                    None => Some(
                        json::insert(text, &members, &entry)
                            .map_err(|reason| not_exact(path, &reason))?
                            .text,
                    ),
                    Some(present) => {
                        let unchanged = serde_json::from_str::<Value>(present)
                            .is_ok_and(|present| present == value);
                        (!unchanged)
                            .then(|| json::replace(text, &members, &entry))
                            .transpose()
                            .map_err(|reason| not_exact(path, &reason))?
                    }
                }
            }
        };
        Ok(edited)
    }

    // A home or project root can itself be mounted through a link. Check
    // each directory below that root without following a replacement link.
    fn check_parents(&self, params: &AgentToolsParams, path: &Path) -> Result<()> {
        let base = match (params.scope, params.project_dir.as_ref()) {
            (InstallScope::Project, Some(project)) => Path::new(project),
            _ => &self.home,
        };
        let outside = || ControllerError::PermissionDenied {
            detail: format!("{} is outside {}", display(path), display(base)),
        };
        let relative = path.strip_prefix(base).map_err(|_| outside())?;
        if relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(outside());
        }
        let mut parent = base.to_owned();
        for part in relative.parent().ok_or_else(outside)?.components() {
            parent.push(part);
            match std::fs::symlink_metadata(&parent) {
                Ok(info) if info.is_dir() && !directory_link(&info) => {}
                Ok(_) => {
                    return Err(ControllerError::PermissionDenied {
                        detail: format!("{} is not a regular directory", display(&parent)),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(storage(error)),
            }
        }
        Ok(())
    }

    /// Refuses what a removal that works from `recorded` cannot do, and gives back what it would
    /// work from. Everything here reads, and the record is read before it, by the caller.
    fn removable_from(
        &self,
        params: &AgentToolsParams,
        recorded: Option<InstallationRecord>,
    ) -> Result<Option<InstallationRecord>> {
        let Some(record) = recorded else {
            return Ok(None);
        };
        // Every document this removal would rewrite. A removal that took the package and then
        // refused the document would leave the agent with an entry pointing at a skill that is no
        // longer there.
        for operation in &record.manifest.operations {
            self.check_parents(params, Path::new(operation.path()))?;
            if let ChangeOperation::AddConfigurationEntry { path, entry, .. } = operation {
                // Read as the removal will read it, so a document it could not edit, one that
                // names a member twice among them, is refused here rather than half way through.
                // A hook element's file is not read here: the removal of the elements stops
                // there alone and names each element that stays.
                if hooks::parse_entry(entry).is_some() {
                    continue;
                }
                self.entry_digest_under(Path::new(path), entry_key(entry))?;
                guard_access_controls(Path::new(path), CONFIGURATION_BY_HAND)?;
            }
        }
        Ok(Some(record))
    }

    /// Refuses an installation that would change anything this host did not write.
    ///
    /// Every check happens before the first write, so a refusal leaves the agent's tree exactly as
    /// it found it, and before the dispatch marker, so a refusal is never reported as an outcome
    /// that might have happened.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when a file or a server entry is already
    /// there and this host did not write it, and [`ControllerError::InvalidArgument`] when the
    /// scope needs a project directory that was not given.
    pub fn check(&self, params: &AgentToolsParams) -> Result<()> {
        let layout = self.layout(params)?;
        let recorded = self.recorded(params)?;
        self.check_before_writing(params, &layout, recorded.as_ref())
            .map(|_| ())
    }

    /// What an installation that `recorded` describes would not do to the agent's tree, read
    /// from the tree.
    fn check_before_writing<'a>(
        &self,
        params: &AgentToolsParams,
        layout: &'a Layout,
        recorded: Option<&InstallationRecord>,
    ) -> Result<InstallationWrites<'a>> {
        self.check_parents(params, &layout.skills.join("SKILL.md"))?;
        if let Some(configuration) = &layout.configuration {
            self.check_parents(params, &configuration.path)?;
        }
        if let Some(hooks) = hooks::document_for(&self.home, params.agent, params.scope) {
            self.check_parents(params, &hooks.path)?;
        }
        let mut documents = Vec::new();
        for (name, contents) in files() {
            let path = layout.skills.join(name);
            let before = SkillFile::read(&path)?;
            if before != SkillFile::Missing {
                // An interrupted write can name the package of an earlier release.
                let ours = recorded.is_some_and(|record| {
                    record
                        .manifest
                        .operations
                        .iter()
                        .chain(&record.pending)
                        .any(|op| {
                            matches!(
                                op,
                                ChangeOperation::WriteFile { path: written, digest, .. }
                                    if names_path(written, &path) && Some(*digest) == before.digest()
                            )
                        })
                });
                if !ours {
                    return Err(ControllerError::PermissionDenied {
                        detail: format!(
                            "{} is already there and this host did not write it; move it aside before \
                             installing",
                            display(&path)
                        ),
                    });
                }
                guard_access_controls(&path, SKILL_ACCESS_REMEDY)?;
            }
            documents.push(SkillWrite {
                path,
                contents,
                before,
            });
        }
        let server = if let Some(configuration) = layout.configuration.as_ref() {
            let path = &configuration.path;
            let before = self.server_document(path)?;
            if let Some(text) = before.text.as_deref() {
                self.check_container(configuration, text)?;
                self.guard_existing(path, configuration.format, text)?;
                guard_access_controls(path, CONFIGURATION_BY_HAND)?;
            }
            Some((configuration, before))
        } else {
            None
        };
        Ok(InstallationWrites { documents, server })
    }

    /// Refuses a configuration document this installation could not finish writing.
    fn check_container(&self, configuration: &Configuration, text: &str) -> Result<()> {
        let path = &configuration.path;
        let key = configuration.format.key();
        if configuration.format == Format::CodexToml {
            let document: toml_edit::DocumentMut = text.parse().map_err(|error| {
                ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
            })?;
            if let Some(item) = document.get(key)
                && item.as_table().is_none()
            {
                return Err(ControllerError::InvalidArgument(format!(
                    "{key} in {} holds something other than a table of servers",
                    display(path)
                )));
            }
            return Ok(());
        }
        let document = json::Document::read(text).map_err(|reason| not_exact(path, &reason))?;
        document
            .value_at(text, &[key, SERVER_NAME])
            .map_err(|_| not_servers(key, path))?;
        Ok(())
    }

    /// Refuses to replace an entry this host did not write.
    fn guard_existing(&self, path: &Path, format: Format, text: &str) -> Result<()> {
        let Some(present) = Self::entry_digest(path, format.key(), Some(text))? else {
            return Ok(());
        };
        if self.records_hold(path, format.key(), &present)? {
            return Ok(());
        }
        Err(ControllerError::PermissionDenied {
            detail: format!(
                "{} already has a server named {SERVER_NAME} that this host did not write; remove \
                 it or rename it before installing",
                display(path)
            ),
        })
    }

    /// Returns true when a record of this host wrote *this* entry, in *this* document.
    ///
    /// The digest alone is not enough. Several agents share one project `.mcp.json`, and an entry
    /// written for one of them has the same digest as the entry another would write; matching on
    /// the digest alone would let one installation claim, and later remove, another's entry.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when a record cannot be read, because a record this
    /// host cannot read is a claim it cannot rule out.
    fn records_hold(&self, path: &Path, key: &str, digest: &Digest256) -> Result<bool> {
        Ok(!self.holders(path, key, digest, None)?.is_empty())
    }

    /// Returns the records that claim this exact entry, except the one named.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the records directory or one of its files cannot
    /// be read.
    fn holders(
        &self,
        path: &Path,
        key: &str,
        digest: &Digest256,
        except: Option<&Path>,
    ) -> Result<Vec<PathBuf>> {
        let entry_name = format!("{key}.{SERVER_NAME}");
        let listing = match std::fs::read_dir(&self.records) {
            Ok(listing) => listing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(storage(error)),
        };
        let mut found = Vec::new();
        for entry in listing {
            let entry = entry.map_err(storage)?;
            // Only this host's own installation records, by the name it gives them. A temporary
            // file left by an interrupted write begins with a dot and is not one; the action
            // records live in a directory of their own.
            if !entry.path().is_file()
                || !is_record_name(&entry.file_name().to_string_lossy())
                || except.is_some_and(|skip| skip == entry.path())
            {
                continue;
            }
            let text = std::fs::read_to_string(entry.path()).map_err(storage)?;
            // A record this host cannot read is a claim it cannot rule out, and removing an entry
            // on the strength of that would take a server somebody else is using.
            let record = read_record(&text).map_err(|error| ControllerError::Storage {
                operation: "read an installation record",
                detail: format!("{}: {error}", display(&entry.path())),
            })?;
            // A claim this record made, or one it may have made and could not confirm. Both
            // count, in both directions: a removal must not take an entry another installation may
            // own, and a repair must be able to finish writing the entry it was interrupted
            // writing.
            let claims = record
                .manifest
                .operations
                .iter()
                .chain(record.pending.iter())
                .any(|operation| {
                    matches!(
                        operation,
                        ChangeOperation::AddConfigurationEntry {
                            path: recorded_path,
                            entry: recorded_entry,
                            digest: recorded,
                            ..
                        } if names_path(recorded_path, path)
                            && recorded_entry == &entry_name
                            && recorded == digest
                    )
                });
            if claims {
                found.push(entry.path());
            }
        }
        Ok(found)
    }

    /// Returns the digest of the server entry under one named key.
    ///
    /// The digest covers the entry alone, canonically rendered, so it does not change when
    /// something unrelated in the file does. The key is always the one the record names: a
    /// document that happens to hold two server containers must not have one of them answer for
    /// the other.
    fn entry_digest_under(&self, path: &Path, key: &str) -> Result<Option<Digest256>> {
        Self::entry_digest(path, key, self.server_document(path)?.text.as_deref())
    }

    fn entry_digest(path: &Path, key: &str, text: Option<&str>) -> Result<Option<Digest256>> {
        let Some(text) = text else {
            return Ok(None);
        };
        if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            let document: toml_edit::DocumentMut = text.parse().map_err(|error| {
                ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
            })?;
            let entry = document
                .get(key)
                .and_then(|servers| servers.as_table())
                .and_then(|servers| servers.get(SERVER_NAME));
            return Ok(entry.map(|entry| digest_of(entry.to_string().trim().as_bytes())));
        }
        let document = json::Document::read(text).map_err(|reason| not_exact(path, &reason))?;
        // A container that is not an object holds no entry of this host's.
        let Ok(Some(entry)) = document.value_at(text, &[key, SERVER_NAME]) else {
            return Ok(None);
        };
        let entry: Value = serde_json::from_str(entry).map_err(|error| {
            ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
        })?;
        Ok(Some(digest_of(entry.to_string().as_bytes())))
    }

    /// Removes the server entry, when it is still the one that was written.
    fn remove_entry(
        &self,
        path: &Path,
        key: &str,
        digest: Digest256,
        created_document: bool,
        params: &AgentToolsParams,
        before: ServerDocument,
    ) -> Result<Removal> {
        let text = before.text.as_deref().unwrap_or_default();
        let Some(present) = Self::entry_digest(path, key, before.text.as_deref())? else {
            return Ok(Removal::Kept("it is already gone".to_owned()));
        };
        if present != digest {
            return Ok(Removal::Kept(
                "it has changed since it was installed".to_owned(),
            ));
        }
        // Several agents share one project `.mcp.json`. Removing one installation must not take
        // the server another installation is still using, so the entry goes only when no *other*
        // record claims it. This record is excluded by name rather than by counting, because a
        // count cannot tell this record from somebody else's when its own file has already gone.
        let others = self.holders(path, key, &digest, Some(&self.record_path(params)))?;
        if !others.is_empty() {
            return Ok(Removal::Kept(format!(
                "{} other installation(s) on this host still use it; {} at {} scope was removed \
                 around it",
                others.len(),
                params.agent,
                params.scope
            )));
        }
        let edited = if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| {
                ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
            })?;
            if let Some(servers) = document
                .get_mut(key)
                .and_then(|servers| servers.as_table_mut())
            {
                servers.remove(SERVER_NAME);
            }
            // The document itself stays, even when this host created it and the entry was the
            // only thing in it. A format-preserving editor keeps comments and spacing that are
            // nobody's business but the author's, and an empty-looking table is not evidence the
            // file holds nothing of theirs. The JSON branch below can delete one because it reads
            // the document exactly and can see that it holds nothing at all.
            document.to_string()
        } else {
            // Only the entry the record names, the one member it spliced in. In a document this
            // host created, whose container it made too, the container goes with the entry when
            // nothing else is left in it; in anybody else's the container stays, as the TOML table
            // does. A document that holds both shapes keeps whichever this installation did not
            // write.
            let members = [key, SERVER_NAME];
            let made = if created_document {
                members.len() - 1
            } else {
                0
            };
            let edited =
                json::remove(text, &members, made).map_err(|reason| not_exact(path, &reason))?;
            let empty = json::Document::read(&edited).is_ok_and(|document| document.is_empty());
            if created_document && empty {
                // This host created the document and nothing else was ever added to it.
                if self.server_changed(path, &before)? {
                    return Ok(Removal::Changed(before));
                }
                std::fs::remove_file(path).map_err(storage)?;
                if let Some(parent) = path.parent() {
                    sync_directory(parent, NameKind::File)?;
                }
                return Ok(Removal::Removed);
            }
            edited
        };
        if before.changed(self, path)? {
            return Ok(Removal::Changed(before));
        }
        if !crate::catalogue::files::write_atomically_unless(
            path,
            edited.as_bytes(),
            PRIVATE,
            &|| self.server_changed(path, &before),
        )? {
            return Ok(Removal::Changed(before));
        }
        Ok(Removal::Removed)
    }

    fn entry_value(&self, format: Format, agent: Option<AgentTarget>) -> Value {
        let arguments: Vec<&str> = ENTRY_ARGS.to_vec();
        match format {
            Format::JsonLocalCommandList => {
                let mut command = vec![self.executable.clone()];
                command.extend(arguments.iter().map(|argument| (*argument).to_owned()));
                json!({"type": "local", "command": command, "enabled": true})
            }
            Format::CodexToml | Format::JsonCommandArgs => {
                let mut entry = json!({
                    "type": "stdio",
                    "command": self.executable,
                    "args": arguments,
                });
                // The same number the entry declares, in the environment the agent launches the
                // server with, so the server bounds its own waits by what this client allows
                // instead of by a guess.
                if let Some(object) = entry.as_object_mut()
                    && let Some(milliseconds) = agent.and_then(deadline_milliseconds)
                {
                    object.insert(
                        "env".to_owned(),
                        json!({ DEADLINE_VARIABLE: milliseconds.to_string() }),
                    );
                }
                // Section 11 shortens a long poll to the installed client's qualified tool
                // deadline. Where an agent lets a server declare that deadline, the installation
                // declares one long enough for the host's own ceiling, so a wait returns the
                // durable question rather than being cut off by a default the agent chose for
                // ordinary tools.
                if let Some((field, value)) = agent.and_then(deadline_field)
                    && let Some(object) = entry.as_object_mut()
                {
                    object.insert(field.to_owned(), value);
                }
                entry
            }
        }
    }

    /// Returns where one agent keeps its skills and its configuration, at this scope.
    fn layout(&self, params: &AgentToolsParams) -> Result<Layout> {
        use kr_protocol::skill::InstallScope::{Project, User};

        let project = || -> Result<PathBuf> {
            params
                .project_dir
                .as_ref()
                .map(PathBuf::from)
                .ok_or_else(|| {
                    ControllerError::InvalidArgument(
                        "a project-scope installation needs the project directory".to_owned(),
                    )
                })
        };
        let home = &self.home;
        let layout = match (params.agent, params.scope) {
            // Codex reads repository and user skills from `.agents/skills`, and scopes servers to
            // a project with `.codex/config.toml`.
            (AgentTarget::Codex, User) => Layout {
                skills: under(home, &[".agents", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".codex", "config.toml"]),
                    format: Format::CodexToml,
                    shared: false,
                }),
            },
            (AgentTarget::Codex, Project) => Layout {
                skills: under(&project()?, &[".agents", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &[".codex", "config.toml"]),
                    format: Format::CodexToml,
                    shared: false,
                }),
            },
            (AgentTarget::ClaudeCode, User) => Layout {
                skills: under(home, &[".claude", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".claude.json"]),
                    format: Format::JsonCommandArgs,
                    shared: false,
                }),
            },
            (AgentTarget::ClaudeCode, Project) => Layout {
                skills: under(&project()?, &[".claude", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &[".mcp.json"]),
                    format: Format::JsonCommandArgs,
                    shared: true,
                }),
            },
            (AgentTarget::Opencode, User) => Layout {
                skills: under(home, &[".config", "opencode", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".config", "opencode", "opencode.json"]),
                    format: Format::JsonLocalCommandList,
                    shared: false,
                }),
            },
            (AgentTarget::Opencode, Project) => Layout {
                skills: under(&project()?, &[".opencode", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &["opencode.json"]),
                    format: Format::JsonLocalCommandList,
                    shared: false,
                }),
            },
            (AgentTarget::GeminiCli, User) => Layout {
                skills: under(home, &[".gemini", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".gemini", "settings.json"]),
                    format: Format::JsonCommandArgs,
                    shared: false,
                }),
            },
            (AgentTarget::GeminiCli, Project) => Layout {
                skills: under(&project()?, &[".gemini", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &[".gemini", "settings.json"]),
                    format: Format::JsonCommandArgs,
                    shared: false,
                }),
            },
            (AgentTarget::KimiCodeCli, User) => Layout {
                skills: under(home, &[".kimi-code", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".kimi-code", "mcp.json"]),
                    format: Format::JsonCommandArgs,
                    shared: false,
                }),
            },
            (AgentTarget::KimiCodeCli, Project) => Layout {
                skills: under(&project()?, &[".kimi", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &[".mcp.json"]),
                    format: Format::JsonCommandArgs,
                    shared: true,
                }),
            },
            (AgentTarget::QoderCli, User) => Layout {
                skills: under(home, &[".qoder", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(home, &[".qoder", "settings.json"]),
                    format: Format::JsonCommandArgs,
                    shared: false,
                }),
            },
            (AgentTarget::QoderCli, Project) => Layout {
                skills: under(&project()?, &[".qoder", "skills", SKILL_NAME]),
                configuration: Some(Configuration {
                    path: under(&project()?, &[".mcp.json"]),
                    format: Format::JsonCommandArgs,
                    shared: true,
                }),
            },
        };
        Ok(layout)
    }

    fn record_path(&self, params: &AgentToolsParams) -> PathBuf {
        // A user installation is one per agent, whatever else the request carried. Naming it after
        // a project directory would give it a name the record reader does not recognise, and a
        // record nothing recognises is a claim nothing can honour.
        let scope = match (params.scope, params.project_dir.as_ref()) {
            (kr_protocol::skill::InstallScope::Project, Some(directory)) => format!(
                "{}-{}",
                params.scope,
                hex(&kr_cbor::sha256(directory.as_bytes())[..8])
            ),
            _ => params.scope.to_string(),
        };
        self.records.join(format!("{}-{scope}.json", params.agent))
    }

    /// Returns the records an earlier build wrote for this installation under a name this build
    /// does not give one.
    ///
    /// That build named a user record after a project directory the request happened to carry.
    /// An ordinary request carries none, so the name cannot be worked out again; it is recognised
    /// by its shape instead.
    ///
    /// This serves the installation records such a build left in the records directory. A read
    /// accepts a record under that name where it finds it, and the move to the current name happens
    /// only with an install or an uninstall. Remove it, with `migrate_records`,
    /// `is_legacy_user_record` and the fallback to the earlier name in `record_source`, once no
    /// supported upgrade starts from a build that named a user record after a project directory.
    fn legacy_records(&self, params: &AgentToolsParams) -> Result<Vec<PathBuf>> {
        if params.scope != kr_protocol::skill::InstallScope::User {
            return Ok(Vec::new());
        }
        let prefix = format!("{}-{}-", params.agent, params.scope);
        let listing = match std::fs::read_dir(&self.records) {
            Ok(listing) => listing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(storage(error)),
        };
        let mut found = Vec::new();
        for entry in listing {
            let entry = entry.map_err(storage)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_legacy_user_record(&name, &prefix) {
                if !entry.file_type().map_err(storage)?.is_file() {
                    return Err(ControllerError::InvalidArgument(format!(
                        "{}: invalid legacy installation record",
                        display(&entry.path())
                    )));
                }
                found.push(entry.path());
            }
        }
        found.sort();
        Ok(found)
    }

    /// Returns the file this installation's record is in, whatever name it wears.
    fn record_source(&self, params: &AgentToolsParams) -> Result<Option<PathBuf>> {
        let path = self.record_path(params);
        let mut candidates = self.legacy_records(params)?;
        match std::fs::symlink_metadata(&path) {
            Ok(info) if info.is_file() => candidates.push(path),
            Ok(_) => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{}: invalid installation record",
                    display(&path)
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(storage(error)),
        }
        match candidates.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(only.clone())),
            several => Err(ControllerError::InvalidArgument(format!(
                "an earlier build left {} records of installing {SKILL_NAME} for {} at {} scope \
                 ({}); only one of them describes this host, so keep that one and move the others \
                 aside",
                several.len(),
                params.agent,
                params.scope,
                several
                    .iter()
                    .map(|path| display(path))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Moves a record an earlier build named after a project directory onto the name this build
    /// gives it.
    ///
    /// Nothing is overwritten. Where both names exist they are both left alone, and both keep
    /// counting towards the claims on a shared document. This runs with the installation it
    /// belongs to, under the same lock, and never during a read. On Windows another program can
    /// hold the record for a moment and the move is tried again while it does, so the new name is
    /// looked at again before every attempt: a record written there while the move waits is left
    /// alone like any other.
    ///
    /// Remove it under the condition `legacy_records` states.
    fn migrate_records(&self, params: &AgentToolsParams) -> Result<()> {
        let path = self.record_path(params);
        let Some(only) = self.record_source(params)? else {
            return Ok(());
        };
        if only == path {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(before) = self.before_migration {
            before(&path);
        }
        kr_flush::retry_while_held(|| {
            #[cfg(windows)]
            {
                kr_flush::publish_without_replacing(&only, &path)
            }
            #[cfg(unix)]
            {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                renameat_with(CWD, &only, CWD, &path, RenameFlags::NOREPLACE).map_err(Into::into)
            }
        })
        .map_err(storage)?;
        sync_directory(&self.records, NameKind::File)
    }

    fn recorded(&self, params: &AgentToolsParams) -> Result<Option<InstallationRecord>> {
        self.record_source(params)?
            .map(|path| self.read_at(params, &path))
            .transpose()
    }

    fn read_at(&self, params: &AgentToolsParams, path: &Path) -> Result<InstallationRecord> {
        let bytes = std::fs::read(path).map_err(storage)?;
        self.parse_at(params, path, &bytes)
    }

    fn parse_at(
        &self,
        params: &AgentToolsParams,
        path: &Path,
        bytes: &[u8],
    ) -> Result<InstallationRecord> {
        let text = std::str::from_utf8(bytes).map_err(|error| {
            ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
        })?;
        let record = read_record(text).map_err(|error| {
            ControllerError::InvalidArgument(format!("{}: {error}", display(path)))
        })?;
        if record.manifest.agent != params.agent || record.manifest.scope != params.scope {
            return Err(ControllerError::InvalidArgument(format!(
                "{}: installation record for another agent or scope",
                display(path)
            )));
        }
        Ok(record)
    }

    fn write(&self, params: &AgentToolsParams, record: &InstallationRecord) -> Result<()> {
        self.write_at(&self.record_path(params), record)
    }

    // Protect the original name first. If migration stops after the rename, setup must
    // still see the protected state at the current name. Retire with legacy_records.
    fn write_before_migration(
        &self,
        params: &AgentToolsParams,
        record: &InstallationRecord,
    ) -> Result<()> {
        let path = self
            .record_source(params)?
            .unwrap_or_else(|| self.record_path(params));
        self.write_at(&path, record)
    }

    fn write_at(&self, path: &Path, record: &InstallationRecord) -> Result<()> {
        create_private_directory_durably(&self.records)?;
        write_atomically(path, &record.bytes()?, PRIVATE)
    }
}

fn directory_identity(path: &Path) -> Result<Option<(u64, u64, u32)>> {
    match std::fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() && !directory_link(&info) => Ok(Some(SkillFile::identity(&info))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(storage(error)),
    }
}

fn directory_link(info: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(unix)]
    {
        info.is_symlink()
    }
}

fn receipt_error(path: &Path, error: std::io::Error) -> ControllerError {
    ControllerError::Storage {
        operation: "read an installation receipt",
        detail: format!("{}: {error}", display(path)),
    }
}

fn changed_record(path: &Path) -> ControllerError {
    ControllerError::InvalidArgument(format!(
        "{}: installation record changed during removal",
        display(path)
    ))
}

/// What this host recorded about one installation.
///
/// It is a journal, not a plan. Each change is noted as pending before its effect and moved to the
/// manifest after it, and the state becomes `installed` once the last one has been made. An
/// installation interrupted part way through is therefore distinguishable from one that finished:
/// `kr skill status` reports it as unfinished, `kr skill remove` undoes what the manifest records
/// and reports what was pending rather than guessing at it, and a later installation does not
/// mistake it for complete.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct InstallationRecord {
    /// Which shape this record is written in.
    ///
    /// A record without one was written before the operations in it meant "this happened", so it
    /// is read as evidence of something uncertain rather than as ownership.
    #[serde(default)]
    version: u32,
    /// Which changes the owner has authorised.
    state: InstallationState,
    /// The exact set of removal actions covered by a committed explicit
    /// reinstall. Even an empty set has a digest. Absence proves no consent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    superseded_removals: Option<Digest256>,
    /// What this installation has actually done, in the order it did it.
    ///
    /// Only these are undone. An operation reaches this list after its effect, so nothing here is
    /// a guess about what is on disk.
    manifest: ChangeManifest,
    /// What it was about to do when the record was last written.
    ///
    /// An operation is written here before its effect and moves to the manifest after it, so a
    /// crash leaves a note saying which change may or may not have happened. A removal does not
    /// act on one: a digest proves content, not who wrote it, and undoing something this host may
    /// never have written would delete somebody else's. It is reported instead.
    #[serde(default)]
    pending: Vec<ChangeOperation>,
}

/// Only an explicit installation can leave a protected state for an installed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum InstallationState {
    Installing,
    Installed,
    Removing,
    Removed,
    Reinstalling,
}

/// Tagged user results and evidence of a protected change use version 3.
pub const ACTION_RECORD_VERSION: u32 = 3;

/// Ordinary dispatch markers and untagged results still use version 2.
const UNTAGGED_ACTION_VERSION: u32 = 2;

/// The newest journal format. Ordinary installations still use version 2.
pub const INSTALLATION_RECORD_VERSION: u32 = InstallationRecord::VERSION;

impl InstallationRecord {
    /// Version 2 treats an unknown state as repairable. It must refuse a removal record.
    const VERSION: u32 = 3;
    const WITH_HOOKS: u32 = 2;
    const BEFORE_HOOKS: u32 = 1;

    fn pending_warnings(&self) -> impl Iterator<Item = String> {
        self.pending.iter().map(|operation| {
            format!(
                "A change to {} may or may not have been written before installation stopped. Check this path by hand.",
                operation.path()
            )
        })
    }

    fn bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn protection(&self) -> Option<Protection> {
        match self.state {
            InstallationState::Removing => {
                Some(Protection::Unfinished(UnfinishedInstallation::Removal))
            }
            InstallationState::Reinstalling => Some(Protection::Unfinished(
                UnfinishedInstallation::Reinstallation,
            )),
            InstallationState::Removed => Some(Protection::Removed),
            InstallationState::Installing | InstallationState::Installed => None,
        }
    }

    fn protected(&self) -> bool {
        self.protection().is_some()
    }

    /// Returns true when the installation finished.
    fn is_complete(&self) -> bool {
        self.state == InstallationState::Installed && self.pending.is_empty()
    }
}

/// The durable record of one admitted installation action.
///
/// Section 9 makes a mutation's identity its action, not its parameters: the same action retried
/// returns what it produced the first time, the same identifier with a different payload is
/// `ID_CONFLICT`, and a dispatch marker without a recorded outcome is `unknown` rather than
/// something to do again. An installation changes files, so it needs all three.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ActionRecord {
    /// Format 3 adds a tagged user installation result. A record with no version is at 0.
    /// A record of format 1 holds a result
    /// with no list of what the person does next, which [`carry_result_forward`] adds, empty.
    ///
    /// A record is stamped, and its result converted, when it is next asked for. Remove the
    /// default, and the conversion of such a record's result that [`carry_result_forward`] makes,
    /// once no supported upgrade starts from a record written before the format was recorded. A
    /// release that removes them reads no record at version 0, so its `migrates_from` for this
    /// record is 1 and a switch to it is refused while an unstamped record is left; a release before
    /// it therefore has the daemon stamp every record it finds.
    #[serde(default)]
    version: u32,
    /// The digest of the mutation this action was admitted for.
    digest: String,
    /// `dispatching` until the effect finishes, then `applied`.
    state: String,
    /// What the effect produced, once it has: its canonical encoding, in hexadecimal.
    result: Option<String>,
    /// Present from dispatch through settlement for protected user changes. Earlier
    /// receipts carry only their result, which cannot distinguish a protected reinstall.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_protection: Option<UserProtection>,
}

impl ActionRecord {
    /// A surviving receipt can block a change. It cannot grant permission to reinstall.
    fn protection(&self) -> std::result::Result<Option<(AgentTarget, Protection)>, ()> {
        use ProtectedOperation::{Reinstallation, Removal, Setup};
        use Protection::{Removed, Unfinished};
        let operation = self.user_protection.map(|proof| proof.operation);
        let tagged = self.version == ACTION_RECORD_VERSION;
        if operation.is_some() && !tagged {
            return Err(());
        }
        let encoded = match (self.state.as_str(), self.result.as_deref()) {
            ("dispatching", None) => {
                return match self.user_protection {
                    Some(proof) => Ok(Some((
                        proof.agent,
                        Unfinished(match proof.operation {
                            Removal => UnfinishedInstallation::Removal,
                            Reinstallation => UnfinishedInstallation::Reinstallation,
                            Setup => UnfinishedInstallation::Unconfirmed,
                        }),
                    ))),
                    None if !tagged => Ok(None),
                    None => Err(()),
                };
            }
            ("applied", Some(encoded)) => encoded,
            _ => return Err(()),
        };
        let result = decode_result(encoded).map_err(|_| ())?;
        let (agent, protection) = if let Ok(removal) = result.to_typed::<AgentToolsRemoveResult>() {
            if tagged && (operation != Some(Removal) || removal.scope != InstallScope::User) {
                return Err(());
            }
            if removal.scope == InstallScope::Project {
                return Ok(None);
            }
            (removal.agent, Removed)
        } else if !tagged {
            result
                .to_typed::<AgentToolsInstallResult>()
                .map_err(|_| ())?;
            return Ok(None);
        } else {
            match result
                .to_typed::<AgentToolsInstallUserResult>()
                .map_err(|_| ())?
            {
                AgentToolsInstallUserResult::LeftOff { agent } => match operation {
                    Some(Setup) => (agent, Removed),
                    // Earlier skips also covered interrupted changes.
                    None => (agent, Unfinished(UnfinishedInstallation::Unconfirmed)),
                    _ => return Err(()),
                },
                AgentToolsInstallUserResult::Unfinished { agent, change }
                    if operation == Some(Setup) =>
                {
                    (agent, Unfinished(change))
                }
                AgentToolsInstallUserResult::Install { install }
                    if install.manifest.scope == InstallScope::User =>
                {
                    match operation {
                        None => return Ok(None),
                        Some(Reinstallation) => (
                            install.manifest.agent,
                            Unfinished(if install.unresolved.is_empty() {
                                UnfinishedInstallation::Unconfirmed
                            } else {
                                UnfinishedInstallation::Reinstallation
                            }),
                        ),
                        _ => return Err(()),
                    }
                }
                _ => return Err(()),
            }
        };
        if self
            .user_protection
            .is_some_and(|proof| proof.agent != agent)
        {
            return Err(());
        }
        Ok(Some((agent, protection)))
    }

    /// This record in the shape this build writes: its result converted by
    /// [`carry_result_forward`] and re-encoded, and its format stated. `None` when the result
    /// cannot be read, which is left for the answer to refuse.
    fn carried_forward(&self) -> Option<Self> {
        let result = match self.result.as_deref() {
            None => None,
            Some(text) => {
                let value = kr_cbor::decode(&unhex(text)?, &kr_cbor::Limits::DEFAULT).ok()?;
                Some(hex(&kr_cbor::encode(&carry_result_forward(value).ok()?)))
            }
        };
        Some(Self {
            version: UNTAGGED_ACTION_VERSION,
            user_protection: None,
            digest: self.digest.clone(),
            state: self.state.clone(),
            result,
        })
    }
}

/// Receipts can preserve a choice, but only the journal can supersede it.
struct RemovalEvidence {
    choice: Option<Protection>,
    removals: Digest256,
    dispatching: bool,
}

impl RemovalEvidence {
    fn protection(&self, record: Option<&InstallationRecord>) -> Option<Protection> {
        let Some(record) = record else {
            return self.choice;
        };
        if let Some(choice) = record.protection() {
            return Some(choice);
        }
        // An earlier build could move a surviving journal onto the current
        // name before stopping part way through a second removal.
        if record.version < InstallationRecord::VERSION {
            return self.choice;
        }
        if record.superseded_removals == Some(self.removals) {
            return None;
        }
        Some(Protection::Unfinished(if self.dispatching {
            UnfinishedInstallation::Removal
        } else {
            UnfinishedInstallation::Unconfirmed
        }))
    }
}

/// An unmarked request can come from an older setup. It cannot reverse a removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Install,
    User(InstallIntent),
    Remove,
}

/// The decision under the installation lock, carried across the dispatch marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prepared {
    Install,
    Remove,
    InstallUser,
    Reinstall(Digest256),
    Skip(Protection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protection {
    Removed,
    Unfinished(UnfinishedInstallation),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserProtection {
    agent: AgentTarget,
    operation: ProtectedOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProtectedOperation {
    Removal,
    Reinstallation,
    Setup,
}

impl Prepared {
    pub(crate) fn evidence(self, params: &AgentToolsParams) -> Option<UserProtection> {
        let operation = match self {
            Self::Remove if params.scope == InstallScope::User => ProtectedOperation::Removal,
            Self::Reinstall(_) => ProtectedOperation::Reinstallation,
            Self::Skip(_) => ProtectedOperation::Setup,
            _ => return None,
        };
        Some(UserProtection {
            agent: params.agent,
            operation,
        })
    }
}

/// Why an installation or a removal is refused before anything is written.
#[derive(Debug)]
pub(crate) enum Declined {
    /// The request asks for something this host may not do.
    ByTheRequest(ControllerError),
    /// A record this host holds cannot be read, so it cannot rule out what the record may say.
    ByARecord(Recorded<ControllerError>),
}

impl Installer {
    /// Returns the answer a retained installation action is owed.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::IdConflict`] when the identifier carries a different payload,
    /// and [`ControllerError::Uncertain`] when a marker was written and no outcome was recorded:
    /// the files may have changed, and doing it again is exactly what section 9 forbids.
    pub fn retained(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
        digest: &Digest256,
    ) -> Recorded<Result<Option<kr_protocol::envelope::ParamsValue>>> {
        Recorded::read(self.action_on_record(actor_id, action_id, digest))
    }

    fn action_on_record(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
        digest: &Digest256,
    ) -> Result<Option<kr_protocol::envelope::ParamsValue>> {
        let path = self.action_path(actor_id, action_id);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(receipt_error(&path, error)),
        };
        let record: ActionRecord = serde_json::from_str(&text).map_err(|error| {
            ControllerError::InvalidArgument(format!("{}: {error}", display(&path)))
        })?;
        if record.version > ACTION_RECORD_VERSION {
            return Err(ControllerError::InvalidArgument(format!(
                "the retained installation action {action_id} is of format {}, and this build \
                 reads formats up to {ACTION_RECORD_VERSION}",
                record.version
            )));
        }
        if record.digest != hex(digest.as_bytes()) {
            return Err(ControllerError::IdConflict {
                token: action_id.to_string(),
            });
        }
        if (record.user_protection.is_some() || record.version == ACTION_RECORD_VERSION)
            && record.protection().is_err()
        {
            return Err(ControllerError::InvalidArgument(format!(
                "{}: invalid installation receipt",
                display(&self.action_path(actor_id, action_id))
            )));
        }
        // A record written before the format was recorded is written again in this build's shape,
        // its result converted and its format stated, so that a stamped record is wholly current.
        // The answer is owed either way: a record that cannot be written stays as it was and is
        // written the next time it is asked for.
        if record.version < UNTAGGED_ACTION_VERSION
            && let Some(current) = record.carried_forward()
        {
            let _ = self.write_action(actor_id, action_id, &current);
        }
        match (record.state.as_str(), record.result) {
            ("applied", Some(result)) => {
                // A failed flush can leave a visible receipt. Confirm the name
                // before reporting success. This never promotes the installation.
                sync_directory(&self.records.join("actions"), NameKind::File)
                    .map_err(|error| ControllerError::Uncertain {
                        detail: format!("{}: could not confirm the receipt. Check the status before trying again. {error}", display(&path)),
                    })?;
                Ok(Some(decode_result(&result)?))
            }
            _ => Err(ControllerError::Uncertain {
                detail: format!(
                    "installation action {action_id} was begun and its outcome was never \
                     recorded, so what it changed is not known; read the status before asking \
                     again"
                ),
            }),
        }
    }

    /// What an installation or a removal is refused for before anything is written, with a refusal
    /// that a record this host cannot read causes kept apart from the ones about the request
    /// itself: the first says that a record exists, and the second, which includes a file or a
    /// document of the agent's own that cannot be read, does not.
    ///
    /// Everything here reads. It runs before the dispatch marker, so a change this host will not
    /// make is refused rather than recorded as a change whose outcome nobody knows.
    ///
    /// # Errors
    ///
    /// Returns [`Declined::ByTheRequest`] with [`ControllerError::PermissionDenied`] where a
    /// document it would rewrite has access controls a replacement could not carry or a file is
    /// there that this host did not write, [`ControllerError::Storage`] where they cannot be
    /// read, and [`ControllerError::InvalidArgument`] when the scope needs a project directory
    /// that was not given; and [`Declined::ByARecord`] when the record of the installation
    /// cannot be read or does not parse.
    pub(crate) fn prepare(
        &self,
        params: &AgentToolsParams,
        change: Change,
    ) -> std::result::Result<Prepared, Declined> {
        let layout = self.layout(params).map_err(Declined::ByTheRequest)?;
        let by_record = |error| Declined::ByARecord(Recorded::read(error));
        let source = self.record_source(params).map_err(by_record)?;
        let recorded = source
            .as_ref()
            .map(|path| self.read_at(params, path))
            .transpose()
            .map_err(by_record)?;
        if change == Change::Remove {
            self.removable_from(params, recorded)
                .map_err(Declined::ByTheRequest)?;
            return Ok(Prepared::Remove);
        }
        let decision = if params.scope == InstallScope::User {
            let evidence = self.removal_evidence(params.agent).map_err(by_record)?;
            let protection = evidence.protection(recorded.as_ref());
            if protection.is_some()
                && protection != Some(Protection::Unfinished(UnfinishedInstallation::Removal))
                && recorded
                    .as_ref()
                    .is_some_and(|record| record.version < InstallationRecord::VERSION)
                && let Some(path) = source
                && change != Change::User(InstallIntent::Explicit)
            {
                return Err(by_record(ControllerError::InvalidArgument(format!(
                    "{} conflicts with a recorded removal. Run `kr skill remove --agent {agent} --scope user` to keep it off or `kr skill install --agent {agent} --scope user` to reinstall.",
                    display(&path),
                    agent = params.agent
                ))));
            }
            match (change, protection) {
                (Change::Install, Some(_)) => {
                    return Err(by_record(ControllerError::InvalidArgument(
                        "use the current kr to reinstall this agent explicitly".to_owned(),
                    )));
                }
                (Change::User(InstallIntent::Setup), Some(reason)) => {
                    return Ok(Prepared::Skip(reason));
                }
                (Change::User(InstallIntent::Explicit), Some(_)) => {
                    Prepared::Reinstall(evidence.removals)
                }
                (Change::User(_), None) => Prepared::InstallUser,
                _ => Prepared::Install,
            }
        } else {
            Prepared::Install
        };
        if recorded
            .as_ref()
            .is_some_and(|r| r.version == InstallationRecord::VERSION && r.is_complete())
        {
            // A promotion can be visible even if the last directory flush failed.
            sync_directory(&self.records, NameKind::File).map_err(by_record)?;
        }
        self.check_before_writing(params, &layout, recorded.as_ref())
            .map_err(Declined::ByTheRequest)?;
        Ok(decision)
    }

    /// Apply a dispatched action once, under the installation lock. A successful
    /// receipt flush commits an explicit reinstall. Replay never promotes a journal.
    pub(crate) fn apply(
        &self,
        params: &AgentToolsParams,
        prepared: Prepared,
        actor: &ActorId,
        action: ActionId,
        digest: &Digest256,
    ) -> Result<ParamsValue> {
        self.apply_with_log(
            params,
            prepared,
            actor,
            action,
            digest,
            &mut std::io::stderr(),
        )
    }

    fn apply_with_log(
        &self,
        params: &AgentToolsParams,
        prepared: Prepared,
        actor: &ActorId,
        action: ActionId,
        digest: &Digest256,
        log: &mut dyn std::io::Write,
    ) -> Result<ParamsValue> {
        let mut promotion = None;
        let mut effect = || -> Result<ParamsValue> {
            let result = match prepared {
                Prepared::Install => ParamsValue::from_typed(&self.install(params)?),
                Prepared::Remove => ParamsValue::from_typed(&self.remove(params)?),
                _ => {
                    let outcome = self.install_user(params, prepared)?;
                    if let Prepared::Reinstall(removals) = prepared
                        && let AgentToolsInstallUserResult::Install { install } = &outcome
                        && install.unresolved.is_empty()
                    {
                        promotion = Some((install.manifest.clone(), removals));
                    }
                    ParamsValue::from_typed(&outcome)
                }
            }
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            self.settle(actor, action, digest, &result, prepared.evidence(params))?;
            Ok(result)
        };
        let result = effect().map_err(|error| ControllerError::Uncertain {
            detail: format!("installation action {action} did not confirm its outcome. Check the status before trying again. {error}"),
        })?;
        if let Some((manifest, removals)) = promotion
            && let Err(error) = self.promote(params, manifest, removals)
        {
            let _ = writeln!(
                log,
                "kr-controller: installation action {action} committed, but could not confirm {}: {error}",
                display(&self.record_path(params))
            );
        }
        Ok(result)
    }

    fn promote(
        &self,
        params: &AgentToolsParams,
        manifest: ChangeManifest,
        removals: Digest256,
    ) -> Result<()> {
        let mut record = InstallationRecord {
            version: InstallationRecord::VERSION,
            superseded_removals: None,
            state: InstallationState::Reinstalling,
            manifest,
            pending: Vec::new(),
        };
        let path = self.record_path(params);
        let previous = record.bytes()?;
        record.state = InstallationState::Installed;
        record.superseded_removals = Some(removals);
        #[cfg(test)]
        let _fault = self.before_write(WriteStage::Promotion)?;
        let changed = || {
            Ok(self.removal_evidence(params.agent)?.removals != removals
                || self.record_source(params)?.as_ref() != Some(&path)
                || std::fs::read(&path).map_err(storage)? != previous)
        };
        match write_atomically_reporting(&path, &record.bytes()?, PRIVATE, &changed) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ControllerError::InvalidArgument(
                "installation record changed before confirmation".to_owned(),
            )),
            Err(WriteFailure::System(error)) => Err(storage(error)),
            Err(WriteFailure::Checked(error)) => Err(error),
            Err(WriteFailure::Unsynced(error)) => Err(ControllerError::Uncertain {
                detail: format!(
                    "the installed record is visible but its directory flush failed. {error}"
                ),
            }),
        }
    }

    fn install_user(
        &self,
        params: &AgentToolsParams,
        prepared: Prepared,
    ) -> Result<AgentToolsInstallUserResult> {
        let agent = params.agent;
        match prepared {
            Prepared::Skip(Protection::Removed) => {
                if self.record_source(params)?.is_none() {
                    self.replace_journal(params, &mut None, &self.removed_record(params)?)?;
                }
                return Ok(AgentToolsInstallUserResult::LeftOff { agent });
            }
            Prepared::Skip(Protection::Unfinished(change)) => {
                return Ok(AgentToolsInstallUserResult::Unfinished { agent, change });
            }
            Prepared::Reinstall(_) => {
                let mut record = match self.recorded(params)? {
                    Some(record) => record,
                    None => self.removed_record(params)?,
                };
                record.version = InstallationRecord::VERSION;
                record.state = InstallationState::Reinstalling;
                record.superseded_removals = None;
                self.write_before_migration(params, &record)?;
            }
            Prepared::InstallUser => {}
            _ => unreachable!("only user installations reach this path"),
        }
        Ok(AgentToolsInstallUserResult::Install {
            install: self.install(params)?,
        })
    }

    /// Compare sets, never chronology. The action path identifies the actor
    /// and action. The receipt supplies the digest of the admitted mutation.
    fn removal_evidence(&self, agent: AgentTarget) -> Result<RemovalEvidence> {
        use std::io::Read as _;
        let mut removals = std::collections::BTreeSet::new();
        let mut found = None;
        let mut dispatching = false;
        let finish = |removals, choice, dispatching| {
            let bytes = serde_json::to_vec(&(
                "kr.agent-tools.removals",
                agent,
                InstallScope::User,
                removals,
            ))
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            Ok(RemovalEvidence {
                choice,
                removals: digest_of(&bytes),
                dispatching,
            })
        };
        let actions = self.records.join("actions");
        match std::fs::symlink_metadata(&actions) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{}: invalid installation receipt directory",
                    display(&actions)
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return finish(removals, found, dispatching);
            }
            Err(error) => return Err(receipt_error(&actions, error)),
        }
        for entry in std::fs::read_dir(&actions).map_err(|error| receipt_error(&actions, error))? {
            let entry = entry.map_err(|error| receipt_error(&actions, error))?;
            let path = entry.path();
            let invalid = || {
                ControllerError::InvalidArgument(format!(
                    "{}: invalid installation receipt",
                    display(&path)
                ))
            };
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(invalid)?;
            // An atomic writer can leave a temporary file. Only a final receipt has this suffix.
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            let (actor, action) = stem.split_once('-').ok_or_else(invalid)?;
            if actor.len() != 16
                || !is_digest_name(actor)
                || action
                    .parse::<ActionId>()
                    .map_err(|_| invalid())?
                    .to_string()
                    != action
                || actor.bytes().any(|byte| byte.is_ascii_uppercase())
                || !entry
                    .file_type()
                    .map_err(|error| receipt_error(&path, error))?
                    .is_file()
            {
                return Err(invalid());
            }
            // A receipt holds one hexadecimal control result and a small JSON envelope.
            let limit = 2 * kr_cbor::Limits::DEFAULT.max_message_len + 1024;
            let mut bytes = Vec::new();
            std::fs::File::open(&path)
                .map_err(|error| receipt_error(&path, error))?
                .take((limit + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|error| receipt_error(&path, error))?;
            if bytes.len() > limit {
                return Err(invalid());
            }
            let record: ActionRecord = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if record.version > ACTION_RECORD_VERSION
                || record.digest.len() != 64
                || !is_digest_name(&record.digest)
            {
                return Err(invalid());
            }
            if let Some((target, choice)) = record.protection().map_err(|()| invalid())?
                && target == agent
            {
                // A pre-v3 result can identify a user removal. Its dispatch
                // marker alone carries neither the method nor the agent.
                if record
                    .user_protection
                    .is_some_and(|proof| proof.operation == ProtectedOperation::Removal)
                    || (record.version < ACTION_RECORD_VERSION && choice == Protection::Removed)
                {
                    dispatching |= record.state == "dispatching";
                    removals.insert((actor.to_owned(), action.to_owned(), record.digest));
                }
                found = Some(match found {
                    Some(earlier) if earlier != choice => {
                        Protection::Unfinished(UnfinishedInstallation::Unconfirmed)
                    }
                    _ => choice,
                });
            }
        }
        finish(removals, found, dispatching)
    }

    /// Commits the dispatch marker, before anything on disk changes.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the marker cannot be written.
    pub(crate) fn mark_dispatching(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
        digest: &Digest256,
        user_protection: Option<UserProtection>,
    ) -> Result<()> {
        self.write_action(
            actor_id,
            action_id,
            &ActionRecord {
                version: if user_protection.is_some() {
                    ACTION_RECORD_VERSION
                } else {
                    UNTAGGED_ACTION_VERSION
                },
                user_protection,
                digest: hex(digest.as_bytes()),
                state: "dispatching".to_owned(),
                result: None,
            },
        )
    }

    /// Records what the effect produced.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the record cannot be written.
    fn settle(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
        digest: &Digest256,
        result: &kr_protocol::envelope::ParamsValue,
        user_protection: Option<UserProtection>,
    ) -> Result<()> {
        #[cfg(test)]
        let _fault = self.before_write(WriteStage::Receipt)?;
        self.write_action(
            actor_id,
            action_id,
            &ActionRecord {
                user_protection,
                version: if user_protection.is_some() || matches!(result.as_value(), kr_cbor::CanonicalValue::Map(map) if map.get("outcome").is_some()) {
                    ACTION_RECORD_VERSION
                } else {
                    UNTAGGED_ACTION_VERSION
                },
                digest: hex(digest.as_bytes()),
                state: "applied".to_owned(),
                result: Some(hex(&kr_cbor::encode(result.as_value()))),
            },
        )
    }

    fn write_action(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
        record: &ActionRecord,
    ) -> Result<()> {
        let path = self.action_path(actor_id, action_id);
        if let Some(parent) = path.parent() {
            // Every missing ancestor, each one's own entry made durable in the directory above it,
            // before anything inside is claimed to be durable. They are this host's own records, so
            // each is owner-only.
            create_private_directory_durably(parent)?;
        }
        let text = serde_json::to_string_pretty(record)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        write_atomically(&path, format!("{text}\n").as_bytes(), PRIVATE)
    }

    fn action_path(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::ids::ActionId,
    ) -> PathBuf {
        action_file(&self.records, actor_id, action_id)
    }
}

/// Where the record of one actor's installation or removal is kept, under the installer's records.
fn action_file(
    records: &Path,
    actor_id: &kr_protocol::ids::ActorId,
    action_id: kr_protocol::ids::ActionId,
) -> PathBuf {
    records.join("actions").join(format!(
        "{}-{action_id}.json",
        hex(&kr_cbor::sha256(actor_id.as_str().as_bytes())[..8])
    ))
}

/// Whether this environment holds a record of an installation or a removal under this actor's
/// action, whatever became of it.
///
/// The record is a file of its own, written whole, so it is looked for without the lock an
/// installation holds.
///
/// # Errors
///
/// Returns an error when the place the record would be cannot be looked at.
pub fn holds_installation_action(
    state_dir: &Path,
    actor_id: &kr_protocol::ids::ActorId,
    action_id: kr_protocol::ids::ActionId,
) -> Result<bool> {
    action_file(&state_dir.join("agent-tools"), actor_id, action_id)
        .try_exists()
        .map_err(storage)
}

/// Reads a retained result back from its hexadecimal encoding.
fn decode_result(text: &str) -> Result<kr_protocol::envelope::ParamsValue> {
    let bytes = unhex(text).ok_or_else(|| {
        ControllerError::InvalidArgument("a retained result is not readable".to_owned())
    })?;
    let value = kr_cbor::decode(&bytes, &kr_cbor::Limits::DEFAULT)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    Ok(kr_protocol::envelope::ParamsValue::new(
        carry_result_forward(value)?,
    ))
}

/// Brings a result an earlier build recorded into the shape this one answers with.
///
/// An action is answered once: what it produced is replayed, never done again. A result that build
/// wrote has to be readable by a client of this one, and the only difference is the list of what an
/// installation could not account for and the list of what the person does next, which that build
/// had no way to leave behind. An empty list is what each means.
fn carry_result_forward(value: kr_cbor::CanonicalValue) -> Result<kr_cbor::CanonicalValue> {
    let kr_cbor::CanonicalValue::Map(mut map) = value else {
        return Ok(value);
    };
    if map.get("manifest").is_some() && map.get("already_installed").is_some() {
        for member in ["unresolved", "next_steps"] {
            if map.get(member).is_none() {
                map.insert(
                    member.to_owned(),
                    kr_cbor::CanonicalValue::Array(Vec::new()),
                )
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            }
        }
    }
    Ok(kr_cbor::CanonicalValue::Map(map))
}

/// Reads hexadecimal back to bytes.
fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// Reads an installation record, accepting the shape an earlier build of this host wrote.
///
/// The earlier shape was the manifest alone, with no state beside it. Such a record describes what
/// was written but not whether the installation finished, so it is read as unfinished: repairing an
/// installation that was in fact complete writes the same files again, while claiming a completion
/// that may not have happened would leave a half-installed agent looking installed.
fn read_record(text: &str) -> std::result::Result<InstallationRecord, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let Some(version) = value.get("manifest").map(|_| {
        value
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(UNVERSIONED)
    }) else {
        // The first shape: the manifest alone. That build recorded each change after making it, so
        // its operations are things that happened; what it does not say is whether the
        // installation finished, and a completion that may not have happened is never claimed.
        let manifest: ChangeManifest =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        return Ok(InstallationRecord {
            version: InstallationRecord::WITH_HOOKS,
            superseded_removals: None,
            state: InstallationState::Installing,
            manifest,
            pending: Vec::new(),
        });
    };
    // An unversioned record is one of two shapes, and only the record itself can say which: the
    // journal wrote a `pending` list, the plan before it had no such thing. Serde's default would
    // erase that difference, so it is read from the document.
    let predicted = version == UNVERSIONED && value.get("pending").is_none();
    if version != UNVERSIONED
        && version != u64::from(InstallationRecord::VERSION)
        && version != u64::from(InstallationRecord::WITH_HOOKS)
        && version != u64::from(InstallationRecord::BEFORE_HOOKS)
    {
        return Err(format!(
            "this record was written in version {version}, which this build does not read; a \
             newer build wrote it and only that one should change it"
        ));
    }
    // Decode from the source so a duplicate state or version cannot replace a removal.
    let mut record: InstallationRecord =
        serde_json::from_str(text).map_err(|error| error.to_string())?;
    if version < u64::from(InstallationRecord::VERSION)
        && !matches!(
            record.state,
            InstallationState::Installing | InstallationState::Installed
        )
    {
        return Err("this installation state needs record version 3".to_owned());
    }
    if record.superseded_removals.is_some()
        && (record.version != InstallationRecord::VERSION
            || record.manifest.scope != InstallScope::User
            || record.protected())
    {
        return Err("only a confirmed user reinstall can supersede removals".to_owned());
    }
    if record.protected() && record.manifest.scope != InstallScope::User {
        return Err("a removal decision must name a user installation".to_owned());
    }
    if record.state == InstallationState::Removed
        && (!record.pending.is_empty() || !record.manifest.operations.is_empty())
    {
        return Err("a removed installation cannot own files".to_owned());
    }
    record.version = record.version.max(InstallationRecord::WITH_HOOKS);
    if predicted {
        // A record from the build that wrote its intentions rather than its effects. Those
        // operations may or may not have happened, so they become evidence of uncertainty: a
        // removal reports them and leaves them alone, because removing something this host may
        // never have written would delete somebody else's.
        record.pending = record
            .manifest
            .operations
            .drain(..)
            .chain(record.pending)
            .collect();
        record.state = InstallationState::Installing;
    }
    Ok(record)
}

/// The version an earlier build's record has, because it wrote none.
const UNVERSIONED: u64 = 0;

/// Returns the recorded operations in the order a removal undoes them.
///
/// Everything that lives inside a directory goes before the directory, and a deeper directory goes
/// before a shallower one, so nothing is asked to remove a directory something else still occupies.
fn removal_order(operations: &[ChangeOperation]) -> Vec<&ChangeOperation> {
    // The hook elements first, the last one written first: that is the order `remove` takes them.
    let mut ordered: Vec<&ChangeOperation> = operations
        .iter()
        .rev()
        .filter(|operation| hooks::is_hook_operation(operation))
        .collect();
    let mut rest: Vec<&ChangeOperation> = operations
        .iter()
        .filter(|operation| !hooks::is_hook_operation(operation))
        .collect();
    rest.sort_by_key(|operation| {
        let directory = matches!(operation, ChangeOperation::CreateDirectory { .. });
        // Files and entries first, then directories; within each, the deepest path first.
        (
            u8::from(directory),
            std::cmp::Reverse(Path::new(operation.path()).components().count()),
        )
    });
    ordered.extend(rest);
    ordered
}

/// Returns true when this file name is one a build of this host gives an installation record.
///
/// The name is `<agent>-<scope>.json`, or `<agent>-<scope>-<digest>.json` for a project. An
/// earlier build also gave a *user* record a digest, and those records still hold claims, so the
/// name it used is recognised here as well.
fn is_record_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    AgentTarget::ALL.iter().any(|agent| {
        stem.strip_prefix(agent.as_str())
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| {
                rest == "user"
                    || rest == "project"
                    || rest
                        .strip_prefix("project-")
                        .or_else(|| rest.strip_prefix("user-"))
                        .is_some_and(is_digest_name)
            })
    })
}

/// Returns true when this file name is the one an earlier build gave a user record.
///
/// Remove it under the condition `legacy_records` states.
fn is_legacy_user_record(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(is_digest_name)
}

fn is_digest_name(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Returns true when two operations are about the same thing.
fn same_target(left: &ChangeOperation, right: &ChangeOperation) -> bool {
    match (left, right) {
        (
            ChangeOperation::AddConfigurationEntry {
                path: left_path,
                entry: left_entry,
                ..
            },
            ChangeOperation::AddConfigurationEntry {
                path: right_path,
                entry: right_entry,
                ..
            },
        ) => {
            names_path(left_path, Path::new(right_path))
                // A hook element is one by its event: the members it made are a fact about it that
                // changes when it is written again, not a name.
                && match (
                    hooks::parse_entry(left_entry),
                    hooks::parse_entry(right_entry),
                ) {
                    (Some((left_event, _)), Some((right_event, _))) => left_event == right_event,
                    _ => left_entry == right_entry,
                }
        }
        (left, right) => {
            std::mem::discriminant(left) == std::mem::discriminant(right)
                && names_path(left.path(), Path::new(right.path()))
        }
    }
}

/// Adds an operation to a list, replacing any earlier one about the same thing.
fn merge(operations: &mut Vec<ChangeOperation>, operation: ChangeOperation) {
    if let Some(existing) = operations
        .iter_mut()
        .find(|existing| same_target(existing, &operation))
    {
        *existing = operation;
        return;
    }
    operations.push(operation);
}

/// What a removal did with one configuration entry.
enum Removal {
    /// It was the entry that was written, and it is gone.
    Removed,
    /// It was left alone, for the stated reason.
    Kept(String),
    /// A concurrent edit stopped publication before any change was made.
    Changed(ServerDocument),
}

/// The longest a contact tool holds a call, in seconds, plus room to answer.
///
/// It is the host's long-poll ceiling with a margin, so a client that honours a declared deadline
/// never cuts off a wait the host would have finished.
const QUALIFIED_DEADLINE_SECONDS: i64 = 660;

/// The field one agent declares a server's tool deadline in, where it has one.
///
/// Each spelling belongs to that agent's own configuration document. A document more than one
/// agent reads carries none of them: the three agents that share a project's `.mcp.json` do not
/// share a spelling, and the entry written for one of them is the entry the others read. Where no
/// deadline can be declared, the helper bounds its own default instead.
///
/// OpenCode is deliberately absent. What its configuration exposes is broader than one server, and
/// a setting that changes how every server behaves is not this installation's to write.
fn deadline_field(agent: AgentTarget) -> Option<(&'static str, Value)> {
    match agent {
        AgentTarget::Codex => Some(("tool_timeout_sec", json!(QUALIFIED_DEADLINE_SECONDS))),
        AgentTarget::KimiCodeCli => {
            Some(("toolTimeoutMs", json!(QUALIFIED_DEADLINE_SECONDS * 1_000)))
        }
        AgentTarget::ClaudeCode | AgentTarget::QoderCli | AgentTarget::GeminiCli => {
            Some(("timeout", json!(QUALIFIED_DEADLINE_SECONDS * 1_000)))
        }
        AgentTarget::Opencode => None,
    }
}

/// The deadline this installation can promise the tool server, in milliseconds.
///
/// It is the declared deadline where the agent takes one. An agent that takes none gets nothing
/// here either, and the server bounds its own waits conservatively instead of against a number
/// nobody agreed to.
fn deadline_milliseconds(agent: AgentTarget) -> Option<i64> {
    deadline_field(agent).map(|_| QUALIFIED_DEADLINE_SECONDS * 1_000)
}

/// Returns `base` with `names` joined onto it one at a time.
///
/// A name that held a separator would keep it as written, and on Windows a path whose names were
/// joined two at a time would then be printed and recorded with both separators.
fn under(base: &Path, names: &[&str]) -> PathBuf {
    names
        .iter()
        .fold(base.to_path_buf(), |path, name| path.join(name))
}

/// Returns true when a recorded path names `path`.
///
/// Compared as paths, not as text: an earlier build joined two names at a time, so on Windows the
/// records it wrote spell some paths with both separators.
fn names_path(recorded: &str, path: &Path) -> bool {
    Path::new(recorded) == path
}

const SKILL_ACCESS_REMEDY: &str = "move the file aside before installing";

struct InstallationWrites<'a> {
    documents: Vec<SkillWrite>,
    server: Option<(&'a Configuration, ServerDocument)>,
}

struct SkillWrite {
    path: PathBuf,
    contents: &'static str,
    before: SkillFile,
}

#[derive(PartialEq, Eq)]
enum SkillFile {
    Missing,
    Other,
    Regular {
        digest: Digest256,
        identity: (u64, u64, u32),
    },
}

impl SkillFile {
    fn digest(&self) -> Option<Digest256> {
        match self {
            Self::Regular { digest, .. } => Some(*digest),
            Self::Missing | Self::Other => None,
        }
    }

    fn identity(metadata: &std::fs::Metadata) -> (u64, u64, u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino(), metadata.mode())
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            (
                metadata.creation_time(),
                metadata.last_write_time(),
                metadata.file_attributes(),
            )
        }
    }

    // Only an absent directory entry counts as missing. Never follow a link to decide
    // whether to write, recover or remove a skill document.
    fn read(path: &Path) -> Result<Self> {
        use std::io::ErrorKind;

        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(Self::Other),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Missing),
            Err(error) => return Err(storage(error)),
        };
        let identity = Self::identity(&metadata);
        // Use the same read bound as the agent's settings. An oversized document
        // stays in place, like any other file we cannot verify.
        const DOCUMENT_LIMIT: u64 = 4 * 1024 * 1024;
        let bytes = match kr_ipc::install::read_regular_file(path, DOCUMENT_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) if matches!(error.kind(), ErrorKind::InvalidData | ErrorKind::NotFound) => {
                return Ok(Self::Other);
            }
            Err(error) => return Err(storage(error)),
        };
        let digest = digest_of(&bytes);
        match std::fs::symlink_metadata(path) {
            Ok(now) if now.is_file() && Self::identity(&now) == identity => {
                Ok(Self::Regular { digest, identity })
            }
            Ok(_) => Ok(Self::Other),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Other),
            Err(error) => Err(storage(error)),
        }
    }
}

/// The files an installation writes, in the order it writes them.
fn files() -> [(&'static str, &'static str); 3] {
    [
        ("SKILL.md", SKILL_MD),
        ("TOOLS.md", TOOLS_MD),
        ("manifest.json", MANIFEST_JSON),
    ]
}

/// One read supplies both the ownership check and the edit. Directory times change
/// as we create the package and temporary files, so compare only directory identities.
#[derive(PartialEq, Eq)]
struct ServerDocument {
    parents: Vec<(u64, u128)>,
    identity: Option<FileIdentity>,
    text: Option<String>,
}

fn configuration_changed(path: &Path) -> ControllerError {
    ControllerError::PermissionDenied {
        detail: format!("{} changed while this host was updating it", display(path)),
    }
}

// A path check cannot establish how many names the file has once it opens.
fn single_name_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    #[cfg(windows)]
    use cap_fs_ext::MetadataExt as _;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;

    #[cfg(unix)]
    let metadata = file.metadata()?;
    // Only metadata from the open handle supplies the Windows link count.
    #[cfg(windows)]
    let metadata = cap_std::fs::Metadata::from_file(file)?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        Ok(FileIdentity::of(&metadata))
    }
    #[cfg(windows)]
    {
        FileIdentity::of_file(file)
    }
}

fn configuration_link(path: &Path) -> ControllerError {
    ControllerError::PermissionDenied {
        detail: format!(
            "{} is not an ordinary configuration file or directory; {CONFIGURATION_BY_HAND}",
            display(path)
        ),
    }
}

impl ServerDocument {
    fn verify(&self, installer: &Installer, path: &Path) -> Result<()> {
        if self.changed(installer, path)? {
            return Err(configuration_changed(path));
        }
        Ok(())
    }

    fn changed(&self, installer: &Installer, path: &Path) -> Result<bool> {
        if installer.server_document(path)? != *self {
            return Ok(true);
        }
        if self.identity.is_some() {
            guard_access_controls(path, CONFIGURATION_BY_HAND)?;
        }
        Ok(false)
    }
}

impl Installer {
    fn same_server_entry(
        &self,
        path: &Path,
        before: &ServerDocument,
        key: &str,
        digest: &Digest256,
    ) -> Result<bool> {
        let after = self.server_document(path)?;
        let Some((old, new)) = before.identity.zip(after.identity) else {
            return Ok(false);
        };
        Ok(before.parents == after.parents
            && (old.device, old.inode) == (new.device, new.inode)
            && Self::entry_digest(path, key, after.text.as_deref())? == Some(*digest))
    }

    fn server_changed(&self, path: &Path, before: &ServerDocument) -> Result<bool> {
        #[cfg(test)]
        if let Some(save) = self.before_server_commit {
            save(path);
        }
        before.changed(self, path)
    }

    fn server_parents(&self, path: &Path) -> Result<Vec<(u64, u128)>> {
        let mut result = Vec::new();
        let Some(parent) = path.parent() else {
            return Err(configuration_link(path));
        };
        // A project stores its configuration directly in the project or one directory below it.
        let root = if parent.starts_with(&self.home) {
            self.home.as_path()
        } else if parent.ends_with(".codex") || parent.ends_with(".gemini") {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let directories: Vec<_> = parent
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .collect();
        for directory in directories.into_iter().rev() {
            let metadata = match std::fs::symlink_metadata(directory) {
                Ok(metadata) if metadata.is_dir() => metadata,
                Ok(_) => return Err(configuration_link(directory)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(storage(error)),
            };
            #[cfg(unix)]
            let id = FileIdentity::of(&metadata);
            #[cfg(windows)]
            let id = {
                use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
                const REPARSE_POINT: u32 = 0x400;
                const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
                const BACKUP_SEMANTICS: u32 = 0x0200_0000;
                const READ_ATTRIBUTES: u32 = 0x80;
                if metadata.file_attributes() & REPARSE_POINT != 0 {
                    return Err(configuration_link(directory));
                }
                let handle = std::fs::OpenOptions::new()
                    .access_mode(READ_ATTRIBUTES)
                    .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                    .open(directory)
                    .map_err(storage)?;
                FileIdentity::of_file(&handle).map_err(storage)?
            };
            result.push((id.device, id.inode));
        }
        Ok(result)
    }

    fn server_document(&self, path: &Path) -> Result<ServerDocument> {
        use std::io::Read as _;

        let parents = self.server_parents(path)?;
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(configuration_link(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ServerDocument {
                    parents,
                    identity: None,
                    text: None,
                });
            }
            Err(error) => return Err(storage(error)),
        }
        let file = kr_ipc::install::open_regular_file(path).map_err(storage)?;
        #[cfg(test)]
        if let Some(visit) = self.after_server_open {
            visit(path);
        }
        let checked = |file| {
            single_name_identity(file).map_err(|error| match error.kind() {
                std::io::ErrorKind::InvalidData => configuration_link(path),
                _ => storage(error),
            })
        };
        let identity = checked(&file)?;
        let mut text = String::new();
        (&file)
            .take(identity.size.saturating_add(1))
            .read_to_string(&mut text)
            .map_err(storage)?;
        let named = kr_ipc::install::open_regular_file(path).map_err(storage)?;
        if text.len() as u64 != identity.size
            || checked(&file)? != identity
            || checked(&named)? != identity
            || self.server_parents(path)? != parents
        {
            return Err(configuration_changed(path));
        }
        Ok(ServerDocument {
            parents,
            identity: Some(identity),
            text: Some(text),
        })
    }
}

/// The refusal of a JSON document this host cannot edit exactly.
fn not_exact(path: &Path, reason: &str) -> ControllerError {
    ControllerError::InvalidArgument(format!(
        "{} is not a document this host can edit exactly: {reason}",
        display(path)
    ))
}

/// The refusal of a document whose server container is not an object.
fn not_servers(key: &str, path: &Path) -> ControllerError {
    ControllerError::InvalidArgument(format!(
        "{key} in {} is not an object of servers",
        display(path)
    ))
}

/// The key a recorded entry's servers are held under: `mcpServers` for `mcpServers.kalareach`.
fn entry_key(entry: &str) -> &str {
    entry.rsplit_once('.').map_or("mcpServers", |(key, _)| key)
}

/// Returns the command an agent runs to reach the tools.
///
/// The `kr` an update replaces when this daemon is of an installed release: the path through the
/// store's `current`, which an agent's configuration keeps naming across updates, so an agent that
/// starts after an update runs the new release's tools. Outside a store, the `kr` beside this
/// daemon when there is one, so an installation from a build that is not on the path still reaches
/// that build. Otherwise the plain command name, which the person's path resolves.
///
/// Whether the `kr` is there is asked of the release `current` names, read once, so a switch under
/// way cannot make the command fall back to the plain name in a configuration written for good.
fn entry_command() -> String {
    entry_command_of(kr_ipc::install::this_process().ok())
}

/// [`entry_command`] for the process `running`.
fn entry_command_of(running: Option<&kr_ipc::install::Running>) -> String {
    running
        .and_then(|running| running.stable_if_present(kr_ipc::install::Program::Kr))
        .map_or_else(|| "kr".to_owned(), |path| display(&path))
}

#[cfg(test)]
mod tests {
    mod server_entry;

    use std::collections::BTreeMap;

    use kr_protocol::skill::InstallScope;

    use super::*;

    struct Tree {
        root: PathBuf,
    }

    /// The directory of the store that a tree's `kr` stands in, under its home.
    const STORE_DIR: &str = ".kr-test-store";

    impl Tree {
        fn create() -> Self {
            let root = std::env::temp_dir().join(format!("kr-skill-{}", kr_ipc::new_uuid()));
            std::fs::create_dir_all(root.join("home")).expect("a home");
            std::fs::create_dir_all(root.join("state")).expect("a state directory");
            let tree = Self { root };
            tree.make_store(STORE_DIR);
            tree
        }

        /// The stable path of `kr` in the store `name` of this tree: `<store>/current/bin/kr`.
        fn program_in(&self, name: &str) -> PathBuf {
            self.root
                .join("home")
                .join(name)
                .join("current")
                .join("bin")
                .join("kr")
        }

        /// Makes a store that holds a program at its stable path, writable by its owner alone: the
        /// directories and the program are set to 0755 whatever this process's mask is. A name
        /// starts with `STORE_DIR`, so that the cases that list the home leave it out.
        fn make_store(&self, name: &str) -> PathBuf {
            let program = self.program_in(name);
            let store = self.root.join("home").join(name);
            std::fs::create_dir_all(program.parent().expect("a bin directory")).expect("a store");
            std::fs::write(store.join("install.json"), "{}\n").expect("a store record");
            std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("a program");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                for path in [
                    program.clone(),
                    program.parent().expect("bin").to_path_buf(),
                    store.join("current"),
                    store,
                ] {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                        .expect("sets the mode");
                }
            }
            program
        }

        /// An installer whose `kr` is the stable path of a program in a store of this tree.
        fn installer(&self) -> Installer {
            Installer::new(
                self.root.join("home"),
                self.root.join("state").join("agent-tools"),
                self.program_text(),
            )
        }

        /// The stable path of `kr` in the store this tree holds: `<store>/current/bin/kr`.
        fn program(&self) -> PathBuf {
            self.program_in(STORE_DIR)
        }

        fn program_text(&self) -> String {
            self.program().display().to_string()
        }

        /// The path of a `kr` in the folder `name` of this tree, in this system's own form: absolute,
        /// and in no store, so it is not the stable path of an installed release.
        fn program_outside_a_store(&self, name: &str) -> String {
            self.root.join(name).join("kr").display().to_string()
        }

        fn home(&self) -> PathBuf {
            self.root.join("home")
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The command an agent runs is the `kr` through the store's `current` where the release
    /// `current` names carries one, and the plain name where it does not, or where `current` is
    /// not a link the store makes: that one is not asked, though the file is there through it.
    #[cfg(unix)]
    #[test]
    fn the_command_an_agent_runs_is_the_current_release_s_kr_where_a_switch_made_current() {
        use kr_ipc::install::{Program, Running, Store};
        use kr_protocol::update::ReleaseName;

        let host = kr_ipc::testing::TempHost::create();
        let store = Store::at(host.root().join("store"));
        store.create_directories().expect("the store's directories");
        std::fs::write(store.record(), b"{}\n").expect("the store's record");
        let release = ReleaseName::new("0.1.0+aaaaaaaaaaaa").expect("a release");
        std::fs::create_dir_all(store.release_directory(&release).join("bin"))
            .expect("the release's bin");
        std::fs::write(
            store.manifest(&release),
            serde_json::json!({
                "signed": {
                    "_type": "kalareach-release",
                    "release": release,
                    "sequence": "1",
                    "commit": "4254aa6e62e585478ff8dcff5518f23c7263f4ce",
                    "target": "aarch64-apple-darwin",
                    "os_floor": { "system": "macos", "version": "14.0" },
                    "protocol_version": { "major": 0, "minor": 48, "patch": 0 },
                    "public_majors": [1],
                    "retained_levels": ["0.48"],
                    "shells": [],
                    "agents": [],
                    "dependencies": {
                        "lock_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                        "pinned": [],
                        "vectors": []
                    },
                    "stores": [{
                        "store": "registry",
                        "scope": "environment",
                        "path": "registry.sqlite",
                        "recording": { "kind": "sqlite_table", "table": "schema_version" },
                        "version": 7,
                        "migrates_from": 1,
                    }],
                    "files": [],
                },
                "signatures": [],
            })
            .to_string(),
        )
        .expect("a manifest");
        let kr = store.release_program(&release, Program::Kr);
        kr_ipc::testing::place_program(&std::env::current_exe().expect("a program"), &kr);
        let running = Running::of_image(&kr).expect("a release of the store");

        assert_eq!(
            entry_command_of(Some(&running)),
            "kr",
            "no release is current"
        );
        std::os::unix::fs::symlink(
            std::path::Path::new(kr_ipc::install::VERSIONS).join(release.as_str()),
            store.current_link(),
        )
        .expect("current names the release");
        assert_eq!(
            entry_command_of(Some(&running)),
            display(&store.stable(Program::Kr))
        );

        std::fs::remove_file(store.current_link()).expect("current goes");
        std::os::unix::fs::symlink(store.release_directory(&release), store.current_link())
            .expect("an absolute link");
        assert!(
            store.stable(Program::Kr).is_file(),
            "the file is there through the link"
        );
        assert_eq!(entry_command_of(Some(&running)), "kr");
    }

    /// A user record installed and then given the name an earlier build gave it, with the name
    /// this build gives it free.
    #[cfg(windows)]
    fn record_under_its_earlier_name(
        installer: &Installer,
        params: &AgentToolsParams,
    ) -> (PathBuf, PathBuf) {
        installer.install(params).expect("installs");
        let modern = installer.record_path(params);
        let legacy =
            installer
                .records
                .join(format!("{}-user-{}.json", params.agent, hex(&[0xab, 0xcd])));
        std::fs::rename(&modern, &legacy).expect("wears the earlier name");
        (modern, legacy)
    }

    /// On Windows a record from an earlier build that another program holds without sharing its
    /// deletion, as a scanner holds a file it reads, is moved onto the name this build gives it
    /// once that program lets go.
    #[cfg(windows)]
    #[test]
    fn a_held_record_from_an_earlier_build_is_moved_once_it_is_let_go() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        let (modern, legacy) = record_under_its_earlier_name(&installer, &params);
        let kept = std::fs::read(&legacy).expect("the record");
        let (refusals, guard) = crate::catalogue::files::tests::at_the_first_refusal(
            crate::catalogue::files::tests::hold(&legacy),
            drop,
        );
        let moved = installer.migrate_records(&params);
        drop(guard);
        moved.expect("moved once it is let go");
        assert_eq!(refusals.get(), 1, "refused once while it was held");
        assert!(!legacy.exists(), "the earlier name is gone");
        assert_eq!(std::fs::read(&modern).expect("the record"), kept);
    }

    /// On Windows the check a move stands on, that the name this build gives the record is free,
    /// is made again before every attempt: a record another writer puts there while the held move
    /// waits is never replaced, and both names are left alone.
    #[cfg(windows)]
    #[test]
    fn a_record_written_under_the_new_name_while_the_move_waits_is_not_replaced() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        let (modern, legacy) = record_under_its_earlier_name(&installer, &params);
        let kept = std::fs::read(&legacy).expect("the record");
        let written = modern.clone();
        let (refusals, guard) = crate::catalogue::files::tests::at_the_first_refusal(
            crate::catalogue::files::tests::hold(&legacy),
            move |holding| {
                std::fs::write(&written, b"another writer's record")
                    .expect("another writer takes the name meanwhile");
                drop(holding);
            },
        );
        let moved = installer.migrate_records(&params);
        drop(guard);
        assert!(moved.is_err(), "reported a move over a competing record");
        assert_eq!(refusals.get(), 1);
        assert_eq!(std::fs::read(&legacy).expect("the earlier record"), kept);
        assert_eq!(
            std::fs::read(&modern).expect("the other writer's record"),
            b"another writer's record"
        );
    }

    fn params(agent: AgentTarget, scope: InstallScope) -> AgentToolsParams {
        AgentToolsParams {
            agent,
            scope,
            project_dir: Nullable::null(),
        }
    }

    /// One record's manifest, as a record from any build serialises it.
    fn manifest_value() -> Value {
        serde_json::json!({
            "skill_version": SKILL_VERSION,
            "agent": "codex",
            "scope": "user",
            "root": "/somewhere",
            "entry_point": ["kr"],
            "operations": [{
                "operation": "add_configuration_entry",
                "path": "/somewhere/config.toml",
                "entry": "mcp_servers.kalareach",
                "digest": serde_json::to_value(digest_of(b"an entry")).expect("a digest"),
                "created_document": false,
            }],
        })
    }

    /// The digests the fixture records, and the digests the manifest carries.
    ///
    /// Both are checked against the files this binary carries. A skill package that changed
    /// without its manifest changing would install files whose hashes do not describe them, and a
    /// removal reads those hashes to decide what is safe to delete.
    /// KR-REQ-23.33: the change manifest names every file with the hash of what is installed.
    #[test]
    fn the_packaged_files_match_the_manifest_and_the_fixture() {
        let manifest: Value = serde_json::from_str(MANIFEST_JSON).expect("the manifest is JSON");
        let fixture: Value =
            serde_json::from_str(include_str!("../../../fixtures/contact/skill-package.json"))
                .expect("the fixture is JSON");
        let recorded = |value: &Value, name: &str| -> Option<String> {
            value["files"].as_array()?.iter().find_map(|file| {
                (file["path"] == name)
                    .then(|| file["sha256"].as_str().unwrap_or_default().to_owned())
            })
        };
        for (name, contents) in files() {
            let digest = hex(digest_of(contents.as_bytes()).as_bytes());
            assert_eq!(
                recorded(&fixture, name).as_deref(),
                Some(digest.as_str()),
                "{name} matches the fixture"
            );
            if name != "manifest.json" {
                assert_eq!(
                    recorded(&manifest, name).as_deref(),
                    Some(digest.as_str()),
                    "{name} matches the manifest"
                );
            }
        }
        assert_eq!(manifest["version"], SKILL_VERSION);
        assert_eq!(manifest["entry_point"]["command"], "kr");
        assert_eq!(manifest["entry_point"]["args"][0], ENTRY_ARGS[0]);
        assert_eq!(manifest["entry_point"]["args"][1], ENTRY_ARGS[1]);
        for agent in AgentTarget::ALL {
            assert!(
                manifest["agents"]
                    .as_array()
                    .expect("agents")
                    .iter()
                    .any(|entry| entry["agent"] == agent.as_str()),
                "{agent} is in the manifest"
            );
        }
    }

    /// KR-REQ-24.26: the directories this host keeps its installation records in are owner-only
    /// whatever the mask of the process, because they are its own state: the one an installation's
    /// record is written in, and the one a retained action's record is written in below it. They
    /// are made by different writers, so a tree of its own holds each. A directory the agent reads
    /// its skill from is the agent's, and is made with the mode the mask gives it.
    #[cfg(unix)]
    #[test]
    fn the_directories_installation_records_are_kept_in_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let mode =
            |path: &Path| std::fs::metadata(path).expect("made").permissions().mode() & 0o777;
        let _login = kr_ipc::testing::LoginUmask::hold();

        // An installation writes its own record, in a state directory with no records yet.
        let tree = Tree::create();
        tree.installer()
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect("installs");
        let records = tree.root.join("state").join("agent-tools");
        assert_eq!(mode(&records), 0o700, "{}", records.display());
        // The control: a directory in the agent's own tree gets the mask's mode, which is the mode
        // the records' directory would have had.
        let skills = tree.home().join(".claude/skills");
        assert_eq!(mode(&skills), 0o755, "{}", skills.display());

        // A retained action's record is written first, in another tree with none.
        let other = Tree::create();
        let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
        let action =
            kr_protocol::ids::ActionId::new(kr_protocol::scalars::Uuid::from_bytes([8; 16]));
        other
            .installer()
            .mark_dispatching(&actor, action, &digest_of(b"the payload"), None)
            .expect("the marker is written");
        let records = other.root.join("state").join("agent-tools");
        for made in [records.clone(), records.join("actions")] {
            assert_eq!(mode(&made), 0o700, "{}", made.display());
        }
    }

    /// `text` as it stands inside a JSON string: a Windows path has its backslashes doubled there.
    fn json_text(text: &str) -> String {
        let quoted = serde_json::to_string(text).expect("encodes");
        quoted[1..quoted.len() - 1].to_owned()
    }

    /// How many hook elements an installation for Claude Code writes on this system: one for each
    /// hooked event on a Unix system, and none elsewhere.
    fn hook_elements_written() -> usize {
        if cfg!(unix) { 11 } else { 0 }
    }

    /// Every file under `root`, with the digest of its contents.
    fn files_under(root: &Path) -> BTreeMap<PathBuf, Digest256> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    // The store that holds the tree's `kr` is not something an installation made.
                    if !path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(STORE_DIR))
                    {
                        pending.push(path);
                    }
                } else {
                    let contents = std::fs::read(&path).expect("a readable file");
                    found.insert(path, digest_of(&contents));
                }
            }
        }
        found
    }

    /// KR-REQ-23.33: an installation writes exactly its manifest for the target agent. The change
    /// manifest it returns names the agent, scope, root and entry point it was asked for; every
    /// file it records exists with the recorded digest and replaced nothing, the packaged files are
    /// all of them, every directory it records exists, its configuration entry names the document
    /// it created and the digest of the whole entry written there, and the home tree holds nothing
    /// the manifest does not name.
    #[test]
    fn an_installation_writes_the_skill_and_registers_the_server() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        let result = installer.install(&params).expect("installs");
        assert!(!result.already_installed);
        assert!(result.unresolved.is_empty());

        let manifest = &result.manifest;
        assert_eq!(manifest.agent, AgentTarget::ClaudeCode);
        assert_eq!(manifest.scope, InstallScope::User);
        assert_eq!(manifest.skill_version, SKILL_VERSION);
        let skill_root = tree.home().join(".claude/skills/kalareach-contact");
        assert_eq!(Path::new(&manifest.root), skill_root);
        assert_eq!(
            manifest.entry_point,
            vec![
                tree.program_text(),
                ENTRY_ARGS[0].to_owned(),
                ENTRY_ARGS[1].to_owned()
            ]
        );
        let mut recorded = BTreeMap::new();
        let mut entries = Vec::new();
        for operation in &manifest.operations {
            match operation {
                ChangeOperation::CreateDirectory { path } => {
                    assert!(Path::new(path).is_dir(), "{path} was created");
                }
                ChangeOperation::WriteFile {
                    path,
                    digest,
                    replaced_digest,
                } => {
                    assert!(!replaced_digest.is_present(), "{path} replaced nothing");
                    recorded.insert(PathBuf::from(path), *digest);
                }
                ChangeOperation::AddConfigurationEntry {
                    path,
                    entry,
                    digest,
                    created_document,
                } => {
                    entries.push((
                        PathBuf::from(path),
                        entry.clone(),
                        *digest,
                        *created_document,
                    ));
                }
            }
        }
        let packaged: BTreeMap<PathBuf, Digest256> = files()
            .iter()
            .map(|(name, contents)| (skill_root.join(name), digest_of(contents.as_bytes())))
            .collect();
        assert_eq!(
            recorded, packaged,
            "the manifest records every packaged file"
        );

        // The configuration entry: the document it names did not exist and was created, the entry
        // written is the whole server entry this host declares for the agent, and the digest the
        // manifest records is the digest of exactly that entry.
        let document = tree.home().join(".claude.json");
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&document).expect("the document"))
                .expect("json");
        let server = &written["mcpServers"]["kalareach"];
        assert_eq!(
            *server,
            installer.entry_value(Format::JsonCommandArgs, Some(AgentTarget::ClaudeCode))
        );
        assert_eq!(server["args"], json!(ENTRY_ARGS));
        // The hook elements are entries too: one for each hooked event, in the settings file this
        // host created.
        let (hooked, entries): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|(_, entry, _, _)| entry.starts_with("hooks."));
        assert_eq!(hooked.len(), hook_elements_written());
        for (path, _, _, created_document) in &hooked {
            assert_eq!(path, &settings(&tree));
            assert!(created_document);
        }
        assert_eq!(
            entries,
            vec![(
                document,
                "mcpServers.kalareach".to_owned(),
                digest_of(server.to_string().as_bytes()),
                true
            )]
        );
        let mut written = files_under(&tree.home());
        written
            .remove(&tree.home().join(".claude.json"))
            .expect("the configuration document");
        if hook_elements_written() > 0 {
            written
                .remove(&settings(&tree))
                .expect("the settings document");
        }
        assert_eq!(
            written, recorded,
            "the home tree holds exactly the files the manifest names, with their digests"
        );
        assert!(
            tree.home()
                .join(".claude/skills/kalareach-contact/SKILL.md")
                .is_file()
        );
        assert!(
            tree.home()
                .join(".claude/skills/kalareach-contact/TOOLS.md")
                .is_file()
        );
        let configuration: Value = serde_json::from_str(
            &std::fs::read_to_string(tree.home().join(".claude.json")).expect("the file"),
        )
        .expect("json");
        assert_eq!(
            configuration["mcpServers"]["kalareach"]["command"],
            tree.program_text().as_str()
        );
        assert_eq!(
            configuration["mcpServers"]["kalareach"]["args"][0],
            "agent-tools"
        );
    }

    #[test]
    fn a_second_installation_is_the_same_installation() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let again = installer.install(&params).expect("installs");
        assert!(again.already_installed);
    }

    /// KR-REQ-23.33: status reports the installation against its exact manifest.
    #[test]
    fn status_reports_what_changed_since_the_installation() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let status = installer.status(&params).expect("reads");
        assert!(status.installed);
        assert!(status.drift.is_empty());
        assert!(status.files.iter().all(InstalledFile::is_intact));

        std::fs::write(
            tree.home()
                .join(".claude/skills/kalareach-contact/SKILL.md"),
            "somebody edited this",
        )
        .expect("writes");
        let status = installer.status(&params).expect("reads");
        assert_eq!(status.drift.len(), 1);
        assert!(status.drift[0].contains("has changed"));
    }

    /// KR-REQ-23.33: a removal undoes exactly its own recorded changes.
    #[test]
    fn a_removal_undoes_its_own_changes_and_leaves_everything_else() {
        let tree = Tree::create();
        let installer = tree.installer();
        // Somebody else's configuration, which has to survive.
        std::fs::write(
            tree.home().join(".claude.json"),
            r#"{"mcpServers":{"theirs":{"command":"their-server"}},"theme":"dark"}"#,
        )
        .expect("writes");
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let removed = installer.remove(&params).expect("removes");
        assert!(!removed.removed.is_empty());
        let configuration: Value = serde_json::from_str(
            &std::fs::read_to_string(tree.home().join(".claude.json")).expect("the file"),
        )
        .expect("json");
        assert!(configuration["mcpServers"].get("kalareach").is_none());
        assert_eq!(
            configuration["mcpServers"]["theirs"]["command"],
            "their-server"
        );
        assert_eq!(configuration["theme"], "dark");
        assert!(
            !tree
                .home()
                .join(".claude/skills/kalareach-contact")
                .exists()
        );
        assert!(!installer.status(&params).expect("reads").installed);
    }

    #[test]
    fn a_removal_keeps_a_file_somebody_edited() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let edited = tree
            .home()
            .join(".claude/skills/kalareach-contact/TOOLS.md");
        std::fs::write(&edited, "their notes").expect("writes");
        let removed = installer.remove(&params).expect("removes");
        assert!(edited.is_file());
        assert!(
            removed
                .retained
                .iter()
                .any(|note| note.contains("has changed"))
        );
    }

    #[test]
    fn an_entry_this_host_did_not_write_is_never_replaced() {
        let tree = Tree::create();
        let installer = tree.installer();
        std::fs::write(
            tree.home().join(".claude.json"),
            r#"{"mcpServers":{"kalareach":{"command":"somebody-elses-server"}}}"#,
        )
        .expect("writes");
        let error = installer
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect_err("refuses");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::PermissionDenied
        );
    }

    #[test]
    fn a_codex_installation_edits_the_toml_in_place() {
        let tree = Tree::create();
        let installer = tree.installer();
        std::fs::create_dir_all(tree.home().join(".codex")).expect("a directory");
        std::fs::write(
            tree.home().join(".codex/config.toml"),
            "# a comment somebody wrote\nmodel = \"something\"\n\n[mcp_servers.theirs]\ncommand = \"their-server\"\n",
        )
        .expect("writes");
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");
        let text =
            std::fs::read_to_string(tree.home().join(".codex/config.toml")).expect("the file");
        assert!(text.contains("# a comment somebody wrote"));
        assert!(text.contains("[mcp_servers.theirs]"));
        assert!(text.contains("[mcp_servers.kalareach]"));
        assert!(text.contains("agent-tools"));

        installer.remove(&params).expect("removes");
        let text =
            std::fs::read_to_string(tree.home().join(".codex/config.toml")).expect("the file");
        assert!(text.contains("# a comment somebody wrote"));
        assert!(text.contains("[mcp_servers.theirs]"));
        assert!(!text.contains("[mcp_servers.kalareach]"));
    }

    #[test]
    fn a_file_this_host_did_not_write_stops_the_installation_before_anything_changes() {
        let tree = Tree::create();
        let installer = tree.installer();
        let skills = tree.home().join(".claude/skills/kalareach-contact");
        std::fs::create_dir_all(&skills).expect("a directory");
        std::fs::write(skills.join("SKILL.md"), "somebody's own notes").expect("writes");
        let error = installer
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect_err("refuses");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::PermissionDenied
        );
        assert_eq!(
            std::fs::read_to_string(skills.join("SKILL.md")).expect("still there"),
            "somebody's own notes"
        );
        assert!(!tree.home().join(".claude.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_skill_link_stops_setup_before_dispatch() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        let root = installer.layout(&params).expect("layout").skills;
        std::fs::create_dir_all(&root).expect("makes directory");
        let skill = root.join("SKILL.md");
        let target = tree.home().join("missing");
        std::os::unix::fs::symlink(&target, &skill).expect("link");

        assert!(
            matches!(
                installer.prepare(&params, Change::User(InstallIntent::Setup)),
                Err(Declined::ByTheRequest(ControllerError::PermissionDenied { detail }))
                    if detail.contains("SKILL.md")
            ),
            "setup accepted a dangling link"
        );
        assert!(installer.install(&params).is_err());
        assert_eq!(std::fs::read_link(&skill).expect("link"), target);
        assert!(!target.exists());
        assert!(!root.join("TOOLS.md").exists());
        assert!(!installer.record_path(&params).exists());
    }

    #[test]
    fn a_directory_in_place_of_a_skill_file_stops_setup() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        let root = installer.layout(&params).expect("layout").skills;
        std::fs::create_dir_all(root.join("manifest.json")).expect("makes directory");
        assert!(
            matches!(
                installer.check(&params),
                Err(ControllerError::PermissionDenied { detail }) if detail.contains("manifest.json")
            ),
            "expected a refusal that names the directory"
        );
        assert!(root.join("manifest.json").is_dir());
        assert!(!root.join("SKILL.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_installed_bytes_is_never_owned() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let skill = installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("SKILL.md");
        let target = tree.home().join("notes");
        std::fs::rename(&skill, &target).expect("moves skill");
        std::os::unix::fs::symlink(&target, &skill).expect("link");

        assert!(installer.check(&params).is_err(), "accepted a live link");
        let removed = installer.remove(&params).expect("removes");
        assert!(
            removed
                .retained
                .iter()
                .any(|line| line.contains("SKILL.md"))
        );
        assert_eq!(std::fs::read_link(&skill).expect("link"), target);
        assert_eq!(std::fs::read_to_string(&target).expect("target"), SKILL_MD);
    }

    #[test]
    fn an_edit_after_the_write_note_survives_repair_and_removal() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let root = installer.layout(&params).expect("layout").skills;
        std::fs::remove_file(root.join("manifest.json")).expect("removes manifest");
        installer.before_skill_write = Some(|path| {
            if path.ends_with("TOOLS.md") {
                std::fs::write(path, "my tools").expect("writes");
            }
        });
        let outcome = installer.install(&params);
        let tools = root.join("TOOLS.md");
        assert_eq!(
            std::fs::read_to_string(&tools).expect("tools"),
            "my tools",
            "lost the edit"
        );
        assert!(matches!(
            outcome,
            Err(ControllerError::PermissionDenied { .. })
        ));
        assert!(tree.installer().install(&params).is_err());
        installer.remove(&params).expect("removes");
        assert_eq!(std::fs::read_to_string(&tools).expect("tools"), "my tools");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_created_after_the_write_note_survives() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.before_skill_write = Some(|path| {
            if path.ends_with("SKILL.md") {
                std::os::unix::fs::symlink("missing", path).expect("link");
            }
        });
        let skill = installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("SKILL.md");
        assert!(installer.install(&params).is_err(), "replaced the link");
        assert_eq!(
            std::fs::read_link(&skill).expect("link"),
            Path::new("missing")
        );
        assert!(tree.installer().install(&params).is_err());
        installer.remove(&params).expect("removes");
        assert_eq!(
            std::fs::read_link(&skill).expect("link"),
            Path::new("missing")
        );
    }

    #[test]
    fn a_file_created_after_the_write_note_is_not_adopted_on_retry() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.before_skill_write = Some(|path| {
            if path.ends_with("SKILL.md") {
                std::fs::write(path, SKILL_MD).expect("writes");
            }
        });
        assert!(installer.install(&params).is_err(), "replaced a new file");
        let skill = installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("SKILL.md");
        let record = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(
            record
                .manifest
                .operations
                .iter()
                .chain(&record.pending)
                .all(|op| !names_path(op.path(), &skill)),
            "the failed write left a claim"
        );
        assert!(
            tree.installer().install(&params).is_err(),
            "adopted the new file"
        );
        installer.remove(&params).expect("removes");
        assert_eq!(std::fs::read_to_string(&skill).expect("skill"), SKILL_MD);
    }

    #[test]
    fn a_missing_interrupted_file_that_appears_during_repair_stays_unclaimed() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let tools = installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("TOOLS.md");
        std::fs::remove_file(&tools).expect("removes tools");
        let mut record = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        record.state = InstallationState::Installing;
        record.pending.push(ChangeOperation::WriteFile {
            path: display(&tools),
            digest: digest_of(b"other tools"),
            replaced_digest: Nullable::some(digest_of(TOOLS_MD.as_bytes())),
        });
        installer.write(&params, &record).expect("records");
        installer.before_skill_write = Some(|path| {
            if path.ends_with("SKILL.md") {
                std::fs::write(path.with_file_name("TOOLS.md"), "other tools").expect("writes");
            }
        });
        let result = installer.install(&params);
        assert_eq!(
            std::fs::read_to_string(&tools).expect("tools"),
            "other tools",
            "adopted a late file"
        );
        assert!(result.is_err());
        assert!(tree.installer().install(&params).is_err());
        installer.remove(&params).expect("removes");
        assert_eq!(
            std::fs::read_to_string(&tools).expect("tools"),
            "other tools"
        );
    }

    #[test]
    fn an_earlier_skill_file_keeps_its_digest_and_private_mode_on_repair() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let skill = installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("SKILL.md");
        std::fs::write(&skill, "earlier version").expect("writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&skill, std::fs::Permissions::from_mode(0o600))
                .expect("writes");
        }
        let earlier = digest_of(b"earlier version");
        let mut record = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        record.state = InstallationState::Installing;
        record
            .manifest
            .operations
            .retain(|op| !names_path(op.path(), &skill));
        record.pending.push(ChangeOperation::WriteFile {
            path: display(&skill),
            digest: earlier,
            replaced_digest: Nullable::null(),
        });
        installer.write(&params, &record).expect("records");
        let repaired = installer.install(&params).expect("installs");
        assert!(repaired.manifest.operations.iter().any(|op| matches!(
            op, ChangeOperation::WriteFile { path, replaced_digest, .. }
                if names_path(path, &skill) && replaced_digest.0 == Some(earlier)
        )));
        assert_eq!(std::fs::read_to_string(&skill).expect("skill"), SKILL_MD);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&skill)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_skill_edit_while_the_rename_waits_survives_the_retry() {
        use crate::catalogue::files::tests::{at_the_first_refusal, hold};

        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let root = installer.layout(&params).expect("layout").skills;
        std::fs::remove_file(root.join("TOOLS.md")).expect("removes tools");
        let skill = root.join("SKILL.md");
        let edit = skill.clone();
        let (refusals, guard) = at_the_first_refusal(hold(&skill), move |held| {
            drop(held);
            std::fs::write(edit, "my edit").expect("writes");
        });
        let outcome = installer.install(&params);
        drop(guard);
        assert_eq!(refusals.get(), 1);
        assert!(matches!(
            outcome,
            Err(ControllerError::PermissionDenied { .. })
        ));
        assert_eq!(std::fs::read_to_string(skill).expect("skill"), "my edit");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_configuration_stays_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let tree = Tree::create();
        let configuration = tree.home().join(".claude.json");
        std::fs::write(&configuration, "{}").expect("writes");
        std::fs::set_permissions(&configuration, std::fs::Permissions::from_mode(0o600))
            .expect("makes it private");
        tree.installer()
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect("installs");
        let mode = std::fs::metadata(&configuration)
            .expect("the file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the configuration kept its permissions");
    }

    #[cfg(unix)]
    const THEIR_STOP: &str = "{\"matcher\":\"x\",\"hooks\":[{\"type\":\"command\",\"command\":\"echo mine\",\"timeout\": 9}]}";

    /// A settings file somebody keeps by hand: a hook of their own, an empty array, odd spacing,
    /// mixed line ends and a number spelled their way.
    #[cfg(unix)]
    const HAND_WRITTEN: &str = "{\n\t\"model\": \"opus\",\r\n   \"hooks\":{ \"Stop\" : [ {\"matcher\":\"x\",\"hooks\":[{\"type\":\"command\",\"command\":\"echo mine\",\"timeout\": 9}]} ],\n  \"PreToolUse\":[]},\n\t\"z\": 1e3 }\n";

    #[cfg(unix)]
    fn claude_params() -> AgentToolsParams {
        params(AgentTarget::ClaudeCode, InstallScope::User)
    }

    fn settings(tree: &Tree) -> PathBuf {
        tree.home().join(".claude").join("settings.json")
    }

    #[cfg(unix)]
    fn codex_params() -> AgentToolsParams {
        params(AgentTarget::Codex, InstallScope::User)
    }

    /// The document that holds Codex's hook elements, in the Codex home.
    fn codex_hooks(tree: &Tree) -> PathBuf {
        tree.home().join(".codex").join("hooks.json")
    }

    #[cfg(unix)]
    fn put_codex_hooks(tree: &Tree, text: &str) {
        std::fs::create_dir_all(tree.home().join(".codex")).expect("a directory");
        std::fs::write(codex_hooks(tree), text).expect("writes");
    }

    /// What the person is told after Codex's elements were written: ONE line, a thing to do.
    #[cfg(unix)]
    fn assert_trust_line(lines: &[String]) {
        assert_eq!(lines.len(), 1, "{lines:?}");
        for words in [
            "Hooks need review",
            "Trust all and continue",
            "asks for that trust again",
        ] {
            assert!(lines[0].contains(words), "{words}: {lines:?}");
        }
    }

    #[cfg(unix)]
    fn put_settings(tree: &Tree, text: &str) {
        std::fs::create_dir_all(tree.home().join(".claude")).expect("a directory");
        std::fs::write(settings(tree), text).expect("writes");
    }

    /// The elements of a settings file that run `kr agent hook`, with their events.
    #[cfg(unix)]
    fn owned(text: &str) -> Vec<(String, Value)> {
        let document: Value = serde_json::from_str(text).expect("json");
        let mut found = Vec::new();
        for (event, array) in document["hooks"].as_object().into_iter().flatten() {
            for element in array.as_array().into_iter().flatten() {
                if element.to_string().contains("agent hook") {
                    found.push((event.clone(), element.clone()));
                }
            }
        }
        found
    }

    #[cfg(unix)]
    fn command_for(program: &str) -> String {
        format!(
            "/bin/sh -c \"'{program}' agent hook claude-code >/dev/null 2>&1; echo '{{}}' 2>/dev/null; exit 0\""
        )
    }

    /// What a refusal of the hook layer leaves: no hook element in the record or the file, the
    /// skill's files and the server entry as they are where no hook is asked for, and ONE line
    /// in `unresolved` that says what was not written and why (`why` is a part of the reason).
    #[cfg(unix)]
    fn assert_hooks_stopped_alone(tree: &Tree, result: &AgentToolsInstallResult, why: &str) {
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(result.next_steps.is_empty(), "{:?}", result.next_steps);
        assert!(
            result.unresolved[0].contains("no hook element is written"),
            "{:?}",
            result.unresolved
        );
        assert!(
            result.unresolved[0].contains(why),
            "{why}: {:?}",
            result.unresolved
        );
        assert!(
            !result
                .manifest
                .operations
                .iter()
                .any(hooks::is_hook_operation)
        );
        assert!(
            tree.home()
                .join(".claude/skills/kalareach-contact/SKILL.md")
                .is_file(),
            "the skill is there"
        );
        let configuration =
            std::fs::read_to_string(tree.home().join(".claude.json")).expect("the server entry");
        assert!(configuration.contains("\"kalareach\""), "{configuration}");
        let status = tree.installer().status(&claude_params()).expect("status");
        assert!(
            status
                .drift
                .iter()
                .any(|line| line.contains("no hook element")),
            "the status names it: {:?}",
            status.drift
        );
    }

    /// What a child that a case started did.
    #[cfg(unix)]
    struct Ran {
        status: Option<i32>,
        stdout: String,
        stderr: String,
    }

    /// How long a child that a case starts may run, in seconds.
    #[cfg(unix)]
    const CHILD_SECONDS: u64 = 30;

    /// The most bytes of each stream that a case keeps from a child.
    #[cfg(unix)]
    const CHILD_BYTES: u64 = 1024 * 1024;

    /// Runs a child of this case to its end and keeps both of its streams, at most `CHILD_BYTES`
    /// of each. ONE deadline covers the wait for the child and for both streams to end: a child, or
    /// a program that it started and that still holds a stream, past it is ended through the
    /// child's own handle and the case fails; so does a stream past its cap.
    #[cfg(unix)]
    fn run_within(command: &mut std::process::Command) -> Ran {
        use std::io::Read as _;
        use std::process::Stdio;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        fn drain(pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.take(CHILD_BYTES + 1).read_to_end(&mut bytes);
                let _ = sender.send(bytes);
            });
            receiver
        }

        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("starts");
        let streams = [
            drain(child.stdout.take().expect("a pipe")),
            drain(child.stderr.take().expect("a pipe")),
        ];
        let deadline = Instant::now() + Duration::from_secs(CHILD_SECONDS);
        let mut status = None;
        let mut kept: [Option<Vec<u8>>; 2] = [None, None];
        loop {
            if status.is_none() {
                status = child.try_wait().expect("asks");
            }
            for (slot, stream) in kept.iter_mut().zip(&streams) {
                if slot.is_none()
                    && let Ok(bytes) = stream.try_recv()
                {
                    if u64::try_from(bytes.len()).is_ok_and(|length| length > CHILD_BYTES) {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("a child of this case wrote more than {CHILD_BYTES} bytes");
                    }
                    *slot = Some(bytes);
                }
            }
            if status.is_some() && kept.iter().all(Option::is_some) {
                break;
            }
            if Instant::now() >= deadline {
                if status.is_none() {
                    child.kill().expect("ends its own child");
                    child.wait().expect("collects it");
                }
                panic!(
                    "a child of this case, or a program that it started and that holds its output, ran past the deadline"
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let text = |bytes: &Option<Vec<u8>>| {
            String::from_utf8_lossy(bytes.as_deref().unwrap_or_default()).into_owned()
        };
        Ran {
            status: child.wait().expect("collects it").code(),
            stdout: text(&kept[0]),
            stderr: text(&kept[1]),
        }
    }

    #[cfg(unix)]
    fn hooked_events() -> Vec<(&'static str, u32)> {
        // A literal list, with the time limit of each: a table that is wrong in the product does
        // not pass by being read back from itself.
        vec![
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
            ("SessionEnd", 1),
        ]
    }

    #[cfg(unix)]
    #[test]
    fn an_installation_adds_one_element_for_each_event_and_no_other_byte_changes() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let installer = tree.installer();
        let result = installer.install(&claude_params()).expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        assert!(
            result.next_steps.is_empty(),
            "the person has no step to take after Claude Code's elements: {:?}",
            result.next_steps
        );
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        // What was there is there byte for byte, around the new elements: the person's own hook,
        // their spacing, their line ends and their number.
        assert!(
            text.starts_with(
                "{\n\t\"model\": \"opus\",\r\n   \"hooks\":{ \"Stop\" : [ {\"matcher\""
            ),
            "{text}"
        );
        assert!(
            text.contains(THEIR_STOP),
            "the person's own hook is kept as written"
        );
        assert!(
            text.contains("\"PreToolUse\":[]"),
            "an array no event of ours uses is kept"
        );
        assert!(text.ends_with("\n\t\"z\": 1e3 }\n"));
        let found = owned(&text);
        let table = hooked_events();
        assert_eq!(found.len(), table.len(), "one element for each event");
        for (event, seconds) in table {
            let elements: Vec<&Value> = found
                .iter()
                .filter(|(held, _)| held == event)
                .map(|(_, element)| element)
                .collect();
            assert_eq!(elements.len(), 1, "{event}");
            let hook = &elements[0]["hooks"][0];
            assert_eq!(hook["type"], "command");
            assert_eq!(
                hook["command"],
                command_for(&tree.program_text()),
                "{event}"
            );
            assert_eq!(hook["timeout"], seconds, "{event}");
            assert_eq!(seconds, if event == "SessionEnd" { 1 } else { 5 });
        }
        // The person's own hook stays the first of its array, and ours follows it.
        let document: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(document["hooks"]["Stop"][0]["matcher"], "x");
        // A removal gives the file back as it was, every byte.
        let removed = installer.remove(&claude_params()).expect("removes");
        assert!(
            !removed.retained.iter().any(|line| line.contains("hooks.")),
            "{:?}",
            removed.retained
        );
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            HAND_WRITTEN
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_element_that_runs_the_hook_command_and_this_host_did_not_write_is_refused() {
        // The very elements this host would write, in the same tree, once its record is gone.
        let same = Tree::create();
        same.installer()
            .install(&claude_params())
            .expect("installs");
        let ours = std::fs::read_to_string(settings(&same)).expect("reads");
        let records = same.root.join("state").join("agent-tools");
        for entry in std::fs::read_dir(&records).expect("lists") {
            let path = entry.expect("an entry").path();
            if path.is_file() {
                std::fs::remove_file(&path).expect("removes the record");
            }
        }
        std::fs::remove_file(same.home().join(".claude.json")).expect("removes the entry file");
        std::fs::remove_dir_all(same.home().join(".claude/skills/kalareach-contact"))
            .expect("removes the skill");
        let mut trees = vec![(same, ours)];
        for foreign in [
            "{\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"/usr/local/bin/kr agent hook claude-code\"}]}]}}",
            "{\"hooks\":{\"PreToolUse\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"'/x/kr' agent hook claude-code || true\"}]}]}}",
        ] {
            let tree = Tree::create();
            put_settings(&tree, foreign);
            trees.push((tree, foreign.to_owned()));
        }
        for (tree, foreign) in &trees {
            let foreign = foreign.as_str();
            let installer = tree.installer();
            // The claim first: a foreign element is never adopted, changed or removed, and no
            // element is written beside it. The file stays byte for byte.
            let result = installer
                .install(&claude_params())
                .expect("the rest installs");
            assert_eq!(
                std::fs::read_to_string(settings(tree)).expect("reads"),
                foreign,
                "the foreign element and every other byte stay"
            );
            assert_eq!(
                result.unresolved.len(),
                1,
                "a foreign element is refused, with one line: {:?}",
                result.unresolved
            );
            assert!(
                result.unresolved[0]
                    .contains("and that this host did not write; remove it by hand"),
                "the refusal says that the element is not this host's: {:?}",
                result.unresolved
            );
            assert_hooks_stopped_alone(tree, &result, "this host did not write");
            // A removal does not take it either, and the rest of the removal is done.
            let removed = installer.remove(&claude_params()).expect("removes");
            assert_eq!(
                std::fs::read_to_string(settings(tree)).expect("reads"),
                foreign
            );
            assert!(
                !tree
                    .home()
                    .join(".claude/skills/kalareach-contact")
                    .exists()
            );
            assert!(
                removed
                    .retained
                    .iter()
                    .any(|note| note.contains("may still run")),
                "first Claude Code removal omitted the foreign hook"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_takes_only_recorded_unchanged_elements_and_names_each_that_stays() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        let document =
            hooks::document_for(&tree.home(), AgentTarget::ClaudeCode, InstallScope::User)
                .expect("hooked");
        let (stop, _) = hooks::element_for(&tree.program_text(), document.agent, 5);
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        // Somebody edits one of ours: still a command that runs `kr agent hook`, no longer ours.
        let edited_element = stop.replace("\"timeout\":5", "\"timeout\":6");
        let edited = text.replacen(&stop, &edited_element, 1);
        assert_ne!(edited, text);
        std::fs::write(settings(&tree), &edited).expect("writes");
        let removed = installer.remove(&claude_params()).expect("removes");
        let stays: Vec<&String> = removed
            .retained
            .iter()
            .filter(|line| line.contains("hooks."))
            .collect();
        assert_eq!(stays.len(), 1, "{:?}", removed.retained);
        assert!(stays[0].contains("hooks.Stop"), "{stays:?}");
        let after = std::fs::read_to_string(settings(&tree)).expect("reads");
        let found = owned(&after);
        assert_eq!(found.len(), 1, "only the edited element stays: {after}");
        assert_eq!(found[0].0, "Stop");
        assert_eq!(found[0].1["hooks"][0]["timeout"], 6);
        assert!(after.contains(THEIR_STOP), "the person's own hook stays");
    }

    #[cfg(unix)]
    #[test]
    fn the_written_command_names_the_absolute_stable_path_and_never_the_bare_name() {
        let tree = Tree::create();
        tree.installer()
            .install(&claude_params())
            .expect("installs");
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        let found = owned(&text);
        assert!(!found.is_empty());
        for (event, element) in &found {
            let command = element["hooks"][0]["command"].as_str().expect("a command");
            assert_eq!(command, command_for(&tree.program_text()), "{event}");
            assert!(
                command.contains(&format!("'{}' agent hook", tree.program_text())),
                "{event}"
            );
        }
        // Where this host has no absolute path for `kr`, it writes no element, and says so.
        let bare = Tree::create();
        let installer = Installer::new(
            bare.home(),
            bare.root.join("state").join("agent-tools"),
            "kr".to_owned(),
        );
        let result = installer.install(&claude_params()).expect("installs");
        assert!(!settings(&bare).exists());
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(
            result.unresolved[0].contains("no absolute path for `kr`"),
            "{:?}",
            result.unresolved
        );
        assert!(
            !result
                .manifest
                .operations
                .iter()
                .any(hooks::is_hook_operation)
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_written_command_line_prints_only_its_own_text_and_exits_0_whatever_the_program_does() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command;

        // What a program that tries to steer the agent does: it decides in a JSON object, it
        // speaks plain words that an agent reads as context, and it complains.
        const DECIDING: &str = "#!/bin/sh\n\
             echo '{\"decision\":\"block\",\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'\n\
             echo 'plain words for the model'\n\
             echo 'a complaint' >&2\n";
        for (script, label, control_code) in [
            (
                format!("{DECIDING}exit 2\n"),
                "decides and exits 2",
                Some(2),
            ),
            (
                format!("{DECIDING}exit 0\n"),
                "decides and exits 0",
                Some(0),
            ),
            (
                format!("{DECIDING}exit 64\n"),
                "decides and exits 64",
                Some(64),
            ),
            (
                "#!/bin/sh\necho 'unknown subcommand' >&2\nexit 2\n".to_owned(),
                "an older release",
                Some(2),
            ),
            (String::new(), "no program there", None),
        ] {
            let tree = Tree::create();
            // A program path with a space, `@` and `+` runs through the line as any other does.
            let program =
                tree.make_store(&format!("{STORE_DIR} a@b+c {}", control_code.unwrap_or(-1)));
            if !script.is_empty() {
                std::fs::write(&program, &script).expect("writes");
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                    .expect("makes it run");
                let control = run_within(&mut Command::new(&program));
                assert_eq!(control.status, control_code, "the stand-in: {label}");
                assert_eq!(
                    control.stdout.contains("decision"),
                    script.contains("decision"),
                    "the stand-in decides only where it is meant to: {label}"
                );
            }
            let installer = Installer::new(
                tree.home(),
                tree.root.join("state").join("agent-tools"),
                program.display().to_string(),
            );
            installer.install(&claude_params()).expect("installs");
            if script.is_empty() {
                // The program is there for the installation and gone when the line runs.
                std::fs::remove_file(&program).expect("removes the program");
            }
            let found = owned(&std::fs::read_to_string(settings(&tree)).expect("reads"));
            assert_eq!(found.len(), hooked_events().len());
            let commands: std::collections::BTreeSet<&str> = found
                .iter()
                .map(|(_, element)| element["hooks"][0]["command"].as_str().expect("a command"))
                .collect();
            assert_eq!(commands.len(), 1, "one line for every event");
            for command in commands {
                // The way an agent runs a hook command: through a shell, with no input.
                let ran = run_within(Command::new("/bin/sh").arg("-c").arg(command));
                // The status first: a failure of the program ends with status 0.
                assert_eq!(ran.status, Some(0), "{label}");
                assert_eq!(ran.stdout, "{}\n", "{label}");
                assert_eq!(ran.stderr, "", "{label}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_file_keeps_its_access_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        std::fs::set_permissions(settings(&tree), std::fs::Permissions::from_mode(0o640))
            .expect("sets it");
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        let mode = |tree: &Tree| {
            std::fs::metadata(settings(tree))
                .expect("the file")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&tree), 0o640, "after the installation");
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(mode(&tree), 0o640, "after the removal");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_an_unreadable_file_and_invalid_json_are_refused_and_left_untouched() {
        use std::os::unix::fs::PermissionsExt as _;

        // A link to a settings file.
        let tree = Tree::create();
        let real = tree.home().join("real-settings.json");
        std::fs::write(&real, HAND_WRITTEN).expect("writes");
        std::fs::create_dir_all(tree.home().join(".claude")).expect("a directory");
        std::os::unix::fs::symlink(&real, settings(&tree)).expect("a link");
        let real_mode = std::fs::metadata(&real)
            .expect("the file")
            .permissions()
            .mode();
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("the rest installs");
        // What the installation left: the link is still a link, and the file it names has its
        // bytes and its mode as they were.
        assert!(
            std::fs::symlink_metadata(settings(&tree))
                .expect("the link")
                .file_type()
                .is_symlink(),
            "the link is still a link"
        );
        assert_eq!(std::fs::read_to_string(&real).expect("reads"), HAND_WRITTEN);
        assert_eq!(
            std::fs::metadata(&real)
                .expect("the file")
                .permissions()
                .mode(),
            real_mode,
            "the file the link names keeps its mode"
        );
        assert_eq!(
            result.unresolved.len(),
            1,
            "a link is refused, with one line: {:?}",
            result.unresolved
        );
        assert!(
            result.unresolved[0].contains("is a link, and this host does not write through a link"),
            "the refusal says that the file is a link: {:?}",
            result.unresolved
        );
        assert_hooks_stopped_alone(&tree, &result, "is a link");

        // Invalid JSON, and JSON this host cannot edit exactly.
        for (text, why) in [
            (
                "{\"hooks\": ",
                "is not a document this host can edit exactly",
            ),
            ("[]", "is not a document this host can edit exactly"),
            ("{\"hooks\": {\"Stop\": {}}}", ""),
            // An event that this host does not hook, with a value of the wrong shape.
            ("{\"hooks\": {\"PreToolUse\": {}}}", "hooks.PreToolUse"),
            ("{\"a\": 1, \"a\": 2}", ""),
        ] {
            let tree = Tree::create();
            put_settings(&tree, text);
            let result = tree.installer().install(&claude_params()).expect(text);
            assert_eq!(
                std::fs::read_to_string(settings(&tree)).expect("reads"),
                text,
                "a document this host cannot edit exactly is left as it is"
            );
            assert_eq!(
                result.unresolved.len(),
                1,
                "{text}: one line: {:?}",
                result.unresolved
            );
            assert_hooks_stopped_alone(&tree, &result, why);
        }

        // A file this process cannot read. A process that reads it anyway (the superuser) shows
        // nothing here, and the case ends.
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        std::fs::set_permissions(settings(&tree), std::fs::Permissions::from_mode(0o000))
            .expect("sets it");
        if std::fs::File::open(settings(&tree)).is_err() {
            let result = tree
                .installer()
                .install(&claude_params())
                .expect("the rest installs");
            assert_eq!(
                result.unresolved.len(),
                1,
                "an unreadable file is refused, with one line: {:?}",
                result.unresolved
            );
            assert_hooks_stopped_alone(&tree, &result, "cannot be read");
        }
        std::fs::set_permissions(settings(&tree), std::fs::Permissions::from_mode(0o600))
            .expect("sets it back");
    }

    #[cfg(unix)]
    #[test]
    fn a_later_release_replaces_its_own_older_elements_in_place() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let records = tree.root.join("state").join("agent-tools");
        let old_program = tree
            .make_store(&format!("{STORE_DIR}-old"))
            .display()
            .to_string();
        let new_program = tree
            .make_store(&format!("{STORE_DIR}-new"))
            .display()
            .to_string();
        let older = Installer::new(tree.home(), records.clone(), old_program.clone());
        let newer = Installer::new(tree.home(), records, new_program.clone());
        older.install(&claude_params()).expect("installs");
        let again = older.install(&claude_params()).expect("installs");
        assert!(again.already_installed);
        let upgraded = newer.install(&claude_params()).expect("installs");
        assert!(
            !upgraded.already_installed,
            "the record names the older form"
        );
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        assert!(
            !text.contains(&old_program),
            "no element of the older release is left"
        );
        let found = owned(&text);
        assert_eq!(found.len(), hooked_events().len());
        for (event, element) in &found {
            assert_eq!(
                element["hooks"][0]["command"],
                command_for(&new_program),
                "{event}"
            );
        }
        let document: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(
            document["hooks"]["Stop"][0]["matcher"], "x",
            "theirs stays first"
        );
        assert!(
            newer
                .install(&claude_params())
                .expect("installs")
                .already_installed
        );
        newer.remove(&claude_params()).expect("removes");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            HAND_WRITTEN
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_complete_installation_from_before_the_hooks_gets_them_on_the_next_one() {
        let tree = Tree::create();
        let records = tree.root.join("state").join("agent-tools");
        // The earlier form: no absolute path, so no hook element, and a record that is complete.
        let before = Installer::new(tree.home(), records.clone(), "kr".to_owned());
        before.install(&claude_params()).expect("installs");
        assert!(!settings(&tree).exists());
        let now = Installer::new(tree.home(), records, tree.program_text());
        let result = now.install(&claude_params()).expect("installs");
        assert!(
            !result.already_installed,
            "the hook elements are not there yet"
        );
        assert_eq!(
            owned(&std::fs::read_to_string(settings(&tree)).expect("reads")).len(),
            hooked_events().len()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_second_installation_changes_no_byte_and_adds_back_only_what_is_missing() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        let first = std::fs::read_to_string(settings(&tree)).expect("reads");
        // Everything is in place: the second run reports it and leaves the file as it was.
        assert!(
            installer
                .install(&claude_params())
                .expect("installs")
                .already_installed
        );
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            first
        );
        // The person takes one of our elements out by hand. The next run puts back that one and
        // adds no second element for any other event.
        let mut document: Value = serde_json::from_str(&first).expect("json");
        document["hooks"]["SessionEnd"] = json!([]);
        std::fs::write(
            settings(&tree),
            serde_json::to_string_pretty(&document).expect("json"),
        )
        .expect("writes");
        let result = installer.install(&claude_params()).expect("installs");
        assert!(!result.already_installed, "an element is missing");
        let found = owned(&std::fs::read_to_string(settings(&tree)).expect("reads"));
        assert_eq!(found.len(), hooked_events().len(), "{found:?}");
        for (event, _) in hooked_events() {
            assert_eq!(
                found.iter().filter(|(held, _)| held == event).count(),
                1,
                "{event}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_file_this_host_creates_is_private_and_goes_with_its_last_element() {
        use std::os::unix::fs::PermissionsExt as _;

        let tree = Tree::create();
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        let mode = std::fs::metadata(settings(&tree))
            .expect("the file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        installer.remove(&claude_params()).expect("removes");
        assert!(!settings(&tree).exists(), "the file this host made is gone");
        assert!(
            !tree.home().join(".claude").exists(),
            "and so is the directory"
        );
    }

    #[test]
    fn no_hook_element_is_written_at_project_scope() {
        let tree = Tree::create();
        let project = tree.root.join("project");
        std::fs::create_dir_all(&project).expect("a project");
        let installer = tree.installer();
        for agent in [AgentTarget::ClaudeCode, AgentTarget::Codex] {
            let result = installer
                .install(&AgentToolsParams {
                    agent,
                    scope: InstallScope::Project,
                    project_dir: Nullable::some(display(&project)),
                })
                .expect("installs");
            assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        }
        assert!(!settings(&tree).exists());
        assert!(!codex_hooks(&tree).exists());
        assert!(!project.join(".claude").join("settings.json").exists());
        assert!(!project.join(".codex").join("hooks.json").exists());
    }

    /// Codex's table is five events with 5 seconds each, in the document of the Codex home, written
    /// by the same writer: the person's own bytes stay, a second run changes nothing and says
    /// nothing, a removal gives the file back, and a changed or missing element asks for the trust
    /// again. The status reads the hooks as written: the trust is Codex's own record.
    #[cfg(unix)]
    #[test]
    fn a_codex_installation_writes_five_elements_and_tells_the_person_what_to_do() {
        let tree = Tree::create();
        put_codex_hooks(&tree, HAND_WRITTEN);
        let installer = tree.installer();
        let result = installer.install(&codex_params()).expect("installs");
        assert!(
            result.unresolved.is_empty(),
            "the trust is a step of the person's and leaves nothing unresolved: {:?}",
            result.unresolved
        );
        assert_eq!(
            result.next_steps.len(),
            1,
            "the trust is the person's one step: {:?}",
            result.next_steps
        );
        assert_trust_line(&result.next_steps);
        let text = std::fs::read_to_string(codex_hooks(&tree)).expect("reads");
        assert!(text.contains(THEIR_STOP), "the person's own hook is kept");
        let found = owned(&text);
        assert_eq!(found.len(), 5, "{found:?}");
        for event in [
            "PermissionRequest",
            "PostToolUse",
            "UserPromptSubmit",
            "Stop",
            "Interrupt",
        ] {
            let held: Vec<&Value> = found
                .iter()
                .filter(|(named, _)| named == event)
                .map(|(_, element)| element)
                .collect();
            assert_eq!(held.len(), 1, "{event}");
            let hook = &held[0]["hooks"][0];
            assert_eq!(hook["type"], "command");
            assert_eq!(
                hook["command"],
                command_for(&tree.program_text()).replace("claude-code", "codex"),
                "{event}"
            );
            assert_eq!(hook["timeout"], 5, "{event}");
        }
        let status = installer.status(&codex_params()).expect("status");
        assert!(status.installed);
        assert!(status.drift.is_empty(), "{:?}", status.drift);
        let configuration = std::fs::read_to_string(tree.home().join(".codex/config.toml"))
            .expect("the server entry");
        assert!(configuration.contains("kalareach"), "{configuration}");

        // A second run changes no byte and says nothing more.
        let again = installer.install(&codex_params()).expect("installs");
        assert!(again.already_installed);
        assert!(again.unresolved.is_empty(), "{:?}", again.unresolved);
        assert!(again.next_steps.is_empty(), "{:?}", again.next_steps);
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("reads"),
            text
        );

        // A removal gives the person's file back, every byte.
        let removed = installer.remove(&codex_params()).expect("removes");
        assert!(removed.retained.is_empty(), "{:?}", removed.retained);
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("reads"),
            HAND_WRITTEN
        );

        // An element the person took out comes back, and the trust is asked for again.
        installer.install(&codex_params()).expect("installs");
        let mut document: Value =
            serde_json::from_str(&std::fs::read_to_string(codex_hooks(&tree)).expect("reads"))
                .expect("json");
        document["hooks"]["Interrupt"] = json!([]);
        std::fs::write(
            codex_hooks(&tree),
            serde_json::to_string_pretty(&document).expect("json"),
        )
        .expect("writes");
        let repaired = installer.install(&codex_params()).expect("installs");
        assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
        assert_trust_line(&repaired.next_steps);
        assert_eq!(
            owned(&std::fs::read_to_string(codex_hooks(&tree)).expect("reads")).len(),
            5
        );
    }

    /// The refusals of the writer hold for Codex's document as for Claude Code's: an element that
    /// runs the hook command and that this host did not write stays byte for byte, none is written
    /// beside it, the rest of the installation is done, and the person is told nothing about trust.
    #[cfg(unix)]
    #[test]
    fn a_codex_element_this_host_did_not_write_stops_the_hooks_alone() {
        let tree = Tree::create();
        let foreign = "{\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"/usr/local/bin/kr agent hook codex\"}]}]}}";
        put_codex_hooks(&tree, foreign);
        let installer = tree.installer();
        let result = installer
            .install(&codex_params())
            .expect("the rest installs");
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("reads"),
            foreign,
            "the foreign element and every other byte stay"
        );
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(
            result.unresolved[0].contains("no hook element is written")
                && result.unresolved[0].contains("this host did not write"),
            "{:?}",
            result.unresolved
        );
        let configuration = std::fs::read_to_string(tree.home().join(".codex/config.toml"))
            .expect("the server entry");
        assert!(configuration.contains("kalareach"), "{configuration}");
        let status = installer.status(&codex_params()).expect("status");
        assert!(
            status
                .drift
                .iter()
                .any(|line| line.contains("no hook element")),
            "{:?}",
            status.drift
        );
        let removed = installer.remove(&codex_params()).expect("removes");
        assert!(
            removed
                .retained
                .iter()
                .any(|note| note.contains("may still run")),
            "first Codex removal omitted the foreign hook"
        );
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("reads"),
            foreign
        );
    }

    /// Installs over `text` and returns the tree and the installer.
    #[cfg(unix)]
    fn installed_over(text: &str) -> (Tree, Installer) {
        let tree = Tree::create();
        put_settings(&tree, text);
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        (tree, installer)
    }

    /// The person edits the settings file: it is read, changed and written back whole.
    #[cfg(unix)]
    fn person_edits(tree: &Tree, edit: impl FnOnce(&mut Value)) {
        let text = std::fs::read_to_string(settings(tree)).expect("reads");
        let mut document: Value = serde_json::from_str(&text).expect("json");
        edit(&mut document);
        let written = serde_json::to_string_pretty(&document).expect("json");
        std::fs::write(settings(tree), written).expect("writes");
    }

    #[cfg(unix)]
    fn settings_value(tree: &Tree) -> Value {
        serde_json::from_str(&std::fs::read_to_string(settings(tree)).expect("reads"))
            .expect("json")
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_of_one_of_our_elements_is_never_picked_between_and_stops_the_hooks_alone() {
        // An older release wrote the elements, and a newer one would replace them in place.
        let tree = Tree::create();
        put_settings(&tree, "{\"a\": 1}\n");
        let records = tree.root.join("state").join("agent-tools");
        let old_program = tree
            .make_store(&format!("{STORE_DIR}-old"))
            .display()
            .to_string();
        let new_program = tree
            .make_store(&format!("{STORE_DIR}-new"))
            .display()
            .to_string();
        let older = Installer::new(tree.home(), records.clone(), old_program);
        let installer = Installer::new(tree.home(), records, new_program);
        older.install(&claude_params()).expect("installs");
        // Somebody placed a copy of the older element before it: two elements equal the recorded
        // one, and a pick between them would replace one and leave the other.
        person_edits(&tree, |document| {
            let stop = document["hooks"]["Stop"][0].clone();
            document["hooks"]["Stop"]
                .as_array_mut()
                .expect("an array")
                .insert(0, stop);
        });
        let before = std::fs::read_to_string(settings(&tree)).expect("reads");
        let again = installer
            .install(&claude_params())
            .expect("the rest installs");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            before,
            "no element is replaced, added or removed"
        );
        assert!(!again.already_installed);
        assert_eq!(again.unresolved.len(), 1, "{:?}", again.unresolved);
        assert!(
            again.unresolved[0].contains("2 elements under hooks.Stop"),
            "{:?}",
            again.unresolved
        );
        let removed = installer.remove(&claude_params()).expect("removes");
        assert!(
            removed
                .retained
                .iter()
                .any(|line| line.contains("hooks.Stop") && line.contains("does not pick")),
            "{:?}",
            removed.retained
        );
        let after = settings_value(&tree);
        assert_eq!(after["hooks"]["Stop"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            after["hooks"].as_object().map(serde_json::Map::len),
            Some(1),
            "every other element went: {after}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_installation_that_stopped_after_its_write_is_finished_by_the_next_without_a_second_element()
     {
        let original = "{\"a\": 1}\n";
        let (tree, installer) = installed_over(original);
        // A stop between the write and the record: the element stands in the file and the record
        // holds it only as a note, as an installation that was begun and did not finish.
        let mut record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        let index = record
            .manifest
            .operations
            .iter()
            .position(|operation| {
                matches!(operation, ChangeOperation::AddConfigurationEntry { entry, .. }
                    if entry.starts_with("hooks.Stop"))
            })
            .expect("the Stop element");
        let note = record.manifest.operations.remove(index);
        record.pending.push(note);
        record.state = InstallationState::Installing;
        installer.write(&claude_params(), &record).expect("writes");
        let result = installer.install(&claude_params()).expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        assert_eq!(
            owned(&text).len(),
            hooked_events().len(),
            "one for each event"
        );
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        assert!(record.is_complete() && record.pending.is_empty());
        let recorded = record
            .manifest
            .operations
            .iter()
            .filter(|operation| hooks::is_hook_operation(operation))
            .count();
        assert_eq!(recorded, hooked_events().len());
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            original,
            "the file is as it was before the first installation"
        );
    }

    /// Empties the seams of the writer when a case ends, even by a failed assertion.
    #[cfg(unix)]
    struct SeamsReset;

    #[cfg(unix)]
    impl Drop for SeamsReset {
        fn drop(&mut self) {
            hooks::SEAMS.with(|seams| *seams.borrow_mut() = hooks::Seams::default());
        }
    }

    /// The record of a settings file's hook elements, as the interrupted writes leave it: every
    /// recorded hook operation is moved into the notes.
    #[cfg(unix)]
    fn note_every_hook_operation(installer: &Installer) {
        let mut record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        let (hooked, rest): (Vec<_>, Vec<_>) = record
            .manifest
            .operations
            .into_iter()
            .partition(hooks::is_hook_operation);
        record.manifest.operations = rest;
        record.pending.extend(hooked);
        record.state = InstallationState::Installing;
        installer.write(&claude_params(), &record).expect("writes");
    }

    /// A settings file that the system will not let this account replace ('not permitted',
    /// 'permission denied', 'read-only file system') stops the hooks alone, with words that name the
    /// file: the rest of the installation is done and no note is left. Where the hooks were written
    /// first, a removal under the same refusal names each element that stays, with the words to
    /// remove it by hand, and takes the rest out. Any other failure of the replacement stays a
    /// failure of the whole command.
    #[cfg(unix)]
    #[test]
    fn a_settings_file_the_system_will_not_let_this_account_replace_stops_the_hooks_alone() {
        for code in [1, 13, 30] {
            let tree = Tree::create();
            put_settings(&tree, HAND_WRITTEN);
            let installer = tree.installer();
            let _reset = SeamsReset;
            hooks::SEAMS.with(|seams| {
                seams.borrow_mut().replacement =
                    Some(Box::new(move || std::io::Error::from_raw_os_error(code)));
            });
            let installed = installer.install(&claude_params());
            assert!(
                installed.is_ok(),
                "error {code}: the hooks alone stop: {:?}",
                installed.as_ref().err()
            );
            let result = installed.expect("the rest installs");
            assert_eq!(
                std::fs::read_to_string(settings(&tree)).expect("reads"),
                HAND_WRITTEN,
                "error {code}: the file is as it was"
            );
            assert_eq!(
                result.unresolved.len(),
                1,
                "error {code}: one line: {:?}",
                result.unresolved
            );
            assert!(
                result.unresolved[0].contains(&format!(
                    "{} cannot be replaced: the system does not let this account replace it",
                    settings(&tree).display()
                )),
                "error {code}: the words name the file: {:?}",
                result.unresolved
            );
            assert_hooks_stopped_alone(&tree, &result, "does not let this account replace it");
            let record = installer
                .recorded(&claude_params())
                .expect("reads")
                .expect("a record");
            assert!(record.pending.is_empty(), "no note: {:?}", record.pending);
            assert!(record.is_complete(), "the record is closed");
            // The hooks are written with the seam off, and the removal then meets the refusal:
            // each element stays in the file with its line, and the rest of the removal goes on.
            hooks::SEAMS.with(|seams| *seams.borrow_mut() = hooks::Seams::default());
            installer
                .install(&claude_params())
                .expect("installs the hooks");
            let written = std::fs::read_to_string(settings(&tree)).expect("reads");
            assert_eq!(
                owned(&written).len(),
                hooked_events().len(),
                "error {code}: the elements are written: {written}"
            );
            hooks::SEAMS.with(|seams| {
                seams.borrow_mut().replacement =
                    Some(Box::new(move || std::io::Error::from_raw_os_error(code)));
            });
            let removed = installer.remove(&claude_params()).expect("removes");
            let stays: Vec<&String> = removed
                .retained
                .iter()
                .filter(|line| line.contains("hooks."))
                .collect();
            assert_eq!(
                stays.len(),
                hooked_events().len(),
                "error {code}: {:?}",
                removed.retained
            );
            for (event, _) in hooked_events() {
                assert!(
                    stays
                        .iter()
                        .any(|line| line.contains(&format!("hooks.{event} in "))
                            && line.contains("does not let this account replace it")
                            && line.contains("remove it by hand")),
                    "error {code}: {event}: {stays:?}"
                );
            }
            assert_eq!(
                std::fs::read_to_string(settings(&tree)).expect("reads"),
                written,
                "error {code}: the file is as it was"
            );
            assert!(
                !tree
                    .home()
                    .join(".claude/skills/kalareach-contact")
                    .exists(),
                "error {code}: the rest of the removal went on"
            );
        }
        // A full disk is no refusal of access: it ends the command.
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let _reset = SeamsReset;
        hooks::SEAMS.with(|seams| {
            seams.borrow_mut().replacement =
                Some(Box::new(|| std::io::Error::from_raw_os_error(28)));
        });
        let failed = tree.installer().install(&claude_params());
        assert!(
            matches!(failed, Err(ControllerError::Storage { .. })),
            "{:?}",
            failed.as_ref().err()
        );
    }

    /// The same refusal where the system marks the file itself as not changeable. Only this
    /// platform can set the mark; it is taken away again when the case ends, wherever it fails.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_settings_file_that_the_system_marks_as_not_changeable_stops_the_hooks_alone() {
        use std::process::Command;

        /// The mark that the case put on the file, taken away when this is dropped.
        struct Unmarked(PathBuf);

        impl Drop for Unmarked {
            fn drop(&mut self) {
                let _ = Command::new("/usr/bin/chflags")
                    .arg("nouchg")
                    .arg(&self.0)
                    .status();
            }
        }

        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        // Declared after the tree, so it is dropped first: a file that this account may not
        // change would keep the tree it is in from ever being removed.
        let marked = Unmarked(settings(&tree));
        let set = Command::new("/usr/bin/chflags")
            .arg("uchg")
            .arg(&marked.0)
            .status()
            .expect("runs the system's tool");
        assert!(set.success(), "the file is marked: {set:?}");
        let installer = tree.installer();
        let result = installer
            .install(&claude_params())
            .expect("the rest installs");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            HAND_WRITTEN,
            "the file is as it was"
        );
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert_hooks_stopped_alone(&tree, &result, "does not let this account replace it");
        installer.remove(&claude_params()).expect("removes");
        assert!(
            !tree
                .home()
                .join(".claude/skills/kalareach-contact")
                .exists(),
            "the removal took the rest out"
        );
        drop(marked);
    }

    /// The flush of the folder after the replacement fails, and the folder then refuses a new file,
    /// as a file system that turned read-only does. The file has been replaced, so this is a
    /// failure of the whole command and not a refusal of the hooks: the elements stand in the
    /// file, the notes of the run stand in the record, the next installation finds the elements by
    /// those notes and writes none a second time, and a removal then takes them out.
    #[cfg(unix)]
    #[test]
    fn a_failed_flush_of_the_folder_after_the_replacement_is_a_failure_that_keeps_the_notes() {
        use std::os::unix::fs::PermissionsExt as _;

        let original = "{\"a\": 1}\n";
        let tree = Tree::create();
        put_settings(&tree, original);
        // The person's own folder for skills, so that the installation writes in `.claude` at the
        // hooks alone.
        std::fs::create_dir_all(tree.home().join(".claude/skills")).expect("a directory");
        // The superuser may add a file to any folder, so there is nothing to show for it.
        let scratch = tree.home().join("scratch");
        std::fs::create_dir_all(&scratch).expect("a directory");
        if folder_without_write(&scratch).is_none() {
            return;
        }
        let folder = tree.home().join(".claude");
        // Declared after the tree, so that they drop first and the tree can be removed.
        let _access = FolderAccess(folder.clone());
        let _reset = SeamsReset;
        let refused = kr_flush::testing::refuse_flushes_of(folder.clone());
        let turned = folder.clone();
        hooks::SEAMS.with(|seams| {
            seams.borrow_mut().failed = Some(Box::new(move |_: &Path| {
                std::fs::set_permissions(&turned, std::fs::Permissions::from_mode(0o555))
                    .expect("takes the right to add a file");
            }));
        });
        let installer = tree.installer();
        let failed = installer.install(&claude_params());
        assert!(
            matches!(failed, Err(ControllerError::Storage { .. })),
            "a failure of the command, not a refusal of the hooks: {:?}",
            failed.as_ref().map(|result| &result.unresolved)
        );
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))
            .expect("gives the folder its access back");
        drop(refused);
        hooks::SEAMS.with(|seams| *seams.borrow_mut() = hooks::Seams::default());
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        assert_eq!(
            owned(&text).len(),
            hooked_events().len(),
            "the file holds every element: {text}"
        );
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        let noted = record
            .pending
            .iter()
            .filter(|note| hooks::is_hook_operation(note))
            .count();
        assert_eq!(
            noted,
            hooked_events().len(),
            "the notes of the run stand: {:?}",
            record.pending
        );
        let result = installer.install(&claude_params()).expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            text,
            "no element is written a second time"
        );
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        assert!(record.is_complete() && record.pending.is_empty());
        let recorded = record
            .manifest
            .operations
            .iter()
            .filter(|operation| hooks::is_hook_operation(operation))
            .count();
        assert_eq!(recorded, hooked_events().len(), "every element is recorded");
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            original,
            "the file is as it was before the first installation"
        );
    }

    /// A refusal at the replacement means the file was not written: the notes made for the write
    /// are gone and the record is closed, so a later installation does not say that an element may
    /// or may not have been written.
    #[cfg(unix)]
    #[test]
    fn a_refusal_at_the_replacement_leaves_no_note_and_a_closed_record() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        let installer = tree.installer();
        let target = tree.home().join("real-settings.json");
        let linked = target.clone();
        let _reset = SeamsReset;
        // The file becomes a link between the read and the replacement.
        hooks::SEAMS.with(|seams| {
            seams.borrow_mut().before = Some(Box::new(move |path: &Path| {
                std::fs::write(&linked, HAND_WRITTEN).expect("writes");
                std::fs::remove_file(path).expect("removes");
                std::os::unix::fs::symlink(&linked, path).expect("a link");
                Ok(())
            }));
        });
        let result = installer
            .install(&claude_params())
            .expect("the rest installs");
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        assert!(record.pending.is_empty(), "no note: {:?}", record.pending);
        assert!(record.is_complete(), "the record is closed");
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(
            result.unresolved[0].contains("link"),
            "{:?}",
            result.unresolved
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("reads"),
            HAND_WRITTEN,
            "the file the link names is as it was"
        );
        // The person puts the file back; the next installation says nothing about an earlier write.
        hooks::SEAMS.with(|seams| *seams.borrow_mut() = hooks::Seams::default());
        std::fs::remove_file(settings(&tree)).expect("removes the link");
        std::fs::write(settings(&tree), HAND_WRITTEN).expect("writes");
        let again = installer.install(&claude_params()).expect("installs");
        assert!(again.unresolved.is_empty(), "{:?}", again.unresolved);
    }

    /// A first write that stopped with every element only noted leaves the file this host made. The
    /// installation after it records that this host made the file, so a removal takes the file.
    #[cfg(unix)]
    #[test]
    fn a_first_write_that_stopped_with_every_element_noted_is_finished_and_removed_with_its_file() {
        let tree = Tree::create();
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        assert!(settings(&tree).is_file(), "this host made the file");
        note_every_hook_operation(&installer);
        let result = installer.install(&claude_params()).expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        installer.remove(&claude_params()).expect("removes");
        assert!(
            !settings(&tree).exists(),
            "the file this host made is gone: {:?}",
            std::fs::read_to_string(settings(&tree))
        );
    }

    /// A note whose write never happened claims nothing: the empty arrays and the `hooks` object
    /// that the person made stand, byte for byte, after the installation and its removal.
    #[cfg(unix)]
    #[test]
    fn a_note_whose_write_never_happened_gives_no_claim_on_the_persons_containers() {
        const EMPTY: &str = "{\n  \"hooks\": {\n    \"Stop\": []\n  }\n}\n";
        let tree = Tree::create();
        put_settings(&tree, EMPTY);
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        // Every write is undone and every operation is only a note, the Stop one saying that it
        // made the array and the `hooks` object.
        std::fs::write(settings(&tree), EMPTY).expect("the file as it was");
        note_every_hook_operation(&installer);
        let mut record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        for note in &mut record.pending {
            if let ChangeOperation::AddConfigurationEntry { entry, .. } = note
                && entry.starts_with("hooks.Stop")
            {
                *entry = "hooks.Stop (new hooks object and array)".to_owned();
            }
        }
        installer.write(&claude_params(), &record).expect("writes");
        installer.install(&claude_params()).expect("installs");
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            EMPTY,
            "the person's empty containers stand"
        );
    }

    /// A recovery with a changed command that stops a second time leaves every element of this
    /// host owned: the older element that only a note named is recorded before its replacement is
    /// noted.
    #[cfg(unix)]
    #[test]
    fn a_recovery_with_a_changed_command_that_stops_again_leaves_no_element_unowned() {
        const BEFORE: &str = "{\"a\": 1}\n";
        let tree = Tree::create();
        put_settings(&tree, BEFORE);
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        // A stop after the write: the Stop element stands and a note names it.
        let mut record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        let index = record
            .manifest
            .operations
            .iter()
            .position(|operation| {
                matches!(operation, ChangeOperation::AddConfigurationEntry { entry, .. }
                    if entry.starts_with("hooks.Stop"))
            })
            .expect("the Stop element");
        let note = record.manifest.operations.remove(index);
        record.pending.push(note);
        record.state = InstallationState::Installing;
        installer.write(&claude_params(), &record).expect("writes");
        // The program moved to another store, so the next installation changes every element, and
        // it stops between the notes and the replacement.
        let other = tree.make_store(&format!("{STORE_DIR}-other"));
        let changed = Installer::new(
            tree.home(),
            tree.root.join("state").join("agent-tools"),
            other.display().to_string(),
        );
        let _reset = SeamsReset;
        hooks::SEAMS.with(|seams| {
            seams.borrow_mut().before = Some(Box::new(|_: &Path| {
                Err(storage(std::io::Error::other("a stop between two steps")))
            }));
        });
        assert!(changed.install(&claude_params()).is_err(), "it stopped");
        hooks::SEAMS.with(|seams| *seams.borrow_mut() = hooks::Seams::default());
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        for (event, element) in owned(&text) {
            let digest = digest_of(element.to_string().as_bytes());
            let recorded = record.manifest.operations.iter().any(|operation| {
                matches!(operation, ChangeOperation::AddConfigurationEntry { entry, digest: held, .. }
                    if entry.starts_with(&format!("hooks.{event}")) && *held == digest)
            });
            assert!(recorded, "the element for {event} has an owner on record");
        }
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            BEFORE,
            "every element of this host went"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_after_a_repair_leaves_no_member_this_host_made_and_none_the_person_made() {
        // The last event written, and the first, whose entry made the `hooks` object.
        for event in ["SessionEnd", "PermissionRequest"] {
            for deleted in [true, false] {
                let (tree, installer) = installed_over("{\"a\": 1}\n");
                person_edits(&tree, |document| {
                    let hooks = document["hooks"].as_object_mut().expect("an object");
                    if deleted {
                        hooks.remove(event);
                    } else {
                        hooks.insert(event.to_owned(), serde_json::json!([]));
                    }
                });
                let repaired = installer.install(&claude_params()).expect("repairs");
                assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
                assert_eq!(
                    owned(&std::fs::read_to_string(settings(&tree)).expect("reads")).len(),
                    hooked_events().len()
                );
                // A hook of the person's own sits in another event's array.
                let theirs = serde_json::json!({"hooks": [{"type": "command", "command": "mine"}]});
                person_edits(&tree, |document| {
                    document["hooks"]["Stop"]
                        .as_array_mut()
                        .expect("an array")
                        .push(theirs.clone());
                });
                installer.remove(&claude_params()).expect("removes");
                let after = settings_value(&tree);
                assert_eq!(
                    after["hooks"],
                    serde_json::json!({ "Stop": [theirs] }),
                    "{event} deleted: {deleted}: only what the person made stays: {after}"
                );
                assert_eq!(after["a"], 1);
            }
        }
        // Alone, the repaired installation leaves nothing when it is removed.
        let (tree, installer) = installed_over("{\"a\": 1}\n");
        person_edits(&tree, |document| {
            document["hooks"]
                .as_object_mut()
                .expect("an object")
                .remove("PermissionRequest");
        });
        installer.install(&claude_params()).expect("repairs");
        installer.remove(&claude_params()).expect("removes");
        assert_eq!(settings_value(&tree), serde_json::json!({"a": 1}));
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_checks_every_event_before_it_changes_any_and_never_stops_half_way() {
        let (tree, installer) = installed_over("{\"a\": 1}\n");
        person_edits(&tree, |document| {
            document["hooks"]["Stop"] = serde_json::json!({});
        });
        let removed = installer.remove(&claude_params()).expect("removes");
        // Nothing is taken for the event whose value is not as recorded, and every other event is
        // taken, none left for a later failure.
        assert_eq!(
            settings_value(&tree)["hooks"],
            serde_json::json!({ "Stop": {} })
        );
        let stays: Vec<&String> = removed
            .retained
            .iter()
            .filter(|line| line.contains("hooks."))
            .collect();
        assert_eq!(stays.len(), 1, "{:?}", removed.retained);
        assert!(stays[0].contains("hooks.Stop"), "{stays:?}");
        assert_eq!(
            removed
                .removed
                .iter()
                .filter(|operation| hooks::is_hook_operation(operation))
                .count(),
            hooked_events().len() - 1
        );
    }

    /// An element that runs the hook command and that appears after a complete installation: the
    /// recorded digests still match once, and it is found all the same. The status names it, an
    /// installation does not answer that it is installed already, and the words say that the
    /// elements this host wrote stand.
    #[cfg(unix)]
    #[test]
    fn an_element_that_appears_after_a_complete_installation_is_found_by_the_status_and_the_install()
     {
        let (tree, installer) = installed_over("{\"a\": 1}\n");
        person_edits(&tree, |document| {
            document["hooks"]["Stop"]
                .as_array_mut()
                .expect("an array")
                .push(serde_json::json!({
                    "hooks": [{ "type": "command", "command": "/elsewhere/kr agent hook claude-code" }]
                }));
        });
        let status = installer.status(&claude_params()).expect("status");
        assert!(
            status
                .drift
                .iter()
                .any(|line| line.contains("remove it by hand")),
            "{:?}",
            status.drift
        );
        let result = installer
            .install(&claude_params())
            .expect("the rest installs");
        assert!(
            !result.already_installed,
            "the element is seen before the early return"
        );
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(
            result.unresolved[0].contains("remove it by hand"),
            "{:?}",
            result.unresolved
        );
        assert!(
            result.unresolved[0].contains("stand and keep running"),
            "the words say that the elements written stand: {:?}",
            result.unresolved
        );
    }

    /// After a first installation that refused the hooks the status gives the refusal's own words,
    /// not only that no element is installed.
    #[cfg(unix)]
    #[test]
    fn the_status_after_a_refused_first_installation_gives_the_reason() {
        let tree = Tree::create();
        put_settings(
            &tree,
            "{\"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"/elsewhere/kr agent hook claude-code\"}]}]}}\n",
        );
        let installer = tree.installer();
        let result = installer
            .install(&claude_params())
            .expect("the rest installs");
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        let status = installer.status(&claude_params()).expect("status");
        let line = status
            .drift
            .iter()
            .find(|line| line.contains("no hook element is installed"));
        assert!(line.is_some(), "{:?}", status.drift);
        let line = line.map_or("", |line| line.as_str());
        assert!(
            line.contains("remove it by hand"),
            "the refusal's own words: {line}"
        );
        assert!(
            !line.contains("writes them"),
            "no remedy that fails while the cause stays: {line}"
        );
    }

    /// A later check that fails after elements were written: the status says that they stand.
    #[cfg(unix)]
    #[test]
    fn the_status_says_that_elements_stand_where_a_later_check_fails() {
        let (tree, _) = installed_over("{\"a\": 1}\n");
        let records = tree.root.join("state").join("agent-tools");
        let bare = Installer::new(tree.home(), records, "kr".to_owned());
        let status = bare.status(&claude_params()).expect("status");
        let line = status
            .drift
            .iter()
            .find(|line| line.contains("no absolute path"));
        assert!(line.is_some(), "{:?}", status.drift);
        let line = line.map_or("", |line| line.as_str());
        assert!(
            line.contains("stand and keep running"),
            "the elements that were written stand: {line}"
        );
        assert!(
            !line.contains("no hook element is written"),
            "no claim that nothing is written: {line}"
        );
    }

    /// A valid file just under the limit that the elements would carry past it: nothing is written,
    /// the reason stands, and the rest is installed.
    #[cfg(unix)]
    #[test]
    fn a_settings_file_just_under_the_limit_that_the_elements_would_grow_past_it_stops_the_hooks_alone()
     {
        let tree = Tree::create();
        let text = format!(
            "{{\"padding\": \"{}\"}}\n",
            "x".repeat(4 * 1024 * 1024 - 200)
        );
        assert!(text.len() < 4 * 1024 * 1024, "the file is under the limit");
        put_settings(&tree, &text);
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("the rest installs");
        assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
        assert!(
            result.unresolved[0].contains("larger than 4 MiB"),
            "{:?}",
            result.unresolved
        );
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            text,
            "the file is as it was"
        );
        assert_hooks_stopped_alone(&tree, &result, "larger than 4 MiB");
        // The status plans the same installation and gives the same refusal.
        let status = tree.installer().status(&claude_params()).expect("status");
        assert!(
            status
                .drift
                .iter()
                .any(|line| line.contains("larger than 4 MiB")),
            "the status gives the installation's refusal: {:?}",
            status.drift
        );
    }

    /// Gives a folder its access back when a case ends, even by a failed assertion, so that the
    /// tree it is in can be removed.
    #[cfg(unix)]
    struct FolderAccess(PathBuf);

    #[cfg(unix)]
    impl Drop for FolderAccess {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;

            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    /// Takes the right to add a file from a folder. `None` where the account still may (the
    /// superuser), and the case ends there.
    #[cfg(unix)]
    fn folder_without_write(folder: &Path) -> Option<FolderAccess> {
        use std::os::unix::fs::PermissionsExt as _;

        let access = FolderAccess(folder.to_path_buf());
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555)).expect("sets it");
        let probe = folder.join("probe");
        if std::fs::File::create(&probe).is_ok() {
            let _ = std::fs::remove_file(&probe);
            return None;
        }
        Some(access)
    }

    /// A readable settings file in a folder that this account cannot write: a removal takes the
    /// skill and the server entry, names each hook element that stays, and leaves the file as it is.
    #[cfg(unix)]
    #[test]
    fn a_removal_with_the_settings_file_in_a_folder_without_write_permission_removes_the_rest() {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        // The person's own folder for skills, so that no installation needs to write in `.claude`.
        std::fs::create_dir_all(tree.home().join(".claude/skills")).expect("a directory");
        let installer = tree.installer();
        installer.install(&claude_params()).expect("installs");
        let installed = std::fs::read_to_string(settings(&tree)).expect("reads");
        let Some(_access) = folder_without_write(&tree.home().join(".claude")) else {
            return;
        };
        let outcome = installer.remove(&claude_params());
        assert!(
            outcome.is_ok(),
            "the removal goes on: {:?}",
            outcome.as_ref().err()
        );
        let removed = outcome.expect("removes");
        let stays: Vec<&String> = removed
            .retained
            .iter()
            .filter(|line| line.contains("hooks."))
            .collect();
        assert_eq!(stays.len(), hooked_events().len(), "{:?}", removed.retained);
        for (event, _) in hooked_events() {
            assert!(
                stays
                    .iter()
                    .any(|line| line.contains(&format!("hooks.{event} in "))
                        && line.contains("cannot be written")),
                "{event}: {stays:?}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            installed,
            "the file is as it was"
        );
        assert!(
            !tree
                .home()
                .join(".claude/skills/kalareach-contact/SKILL.md")
                .exists(),
            "the skill is removed"
        );
        let configuration =
            std::fs::read_to_string(tree.home().join(".claude.json")).unwrap_or_default();
        assert!(
            !configuration.contains("\"kalareach\""),
            "the server entry is removed: {configuration}"
        );
    }

    /// The same folder at an installation: the skill and the server entry are written, the hooks
    /// are not, and the one line says why; the record is closed and holds no note.
    #[cfg(unix)]
    #[test]
    fn an_installation_with_the_settings_file_in_a_folder_without_write_permission_installs_the_rest()
     {
        let tree = Tree::create();
        put_settings(&tree, HAND_WRITTEN);
        std::fs::create_dir_all(tree.home().join(".claude/skills")).expect("a directory");
        let Some(_access) = folder_without_write(&tree.home().join(".claude")) else {
            return;
        };
        let installer = tree.installer();
        let outcome = installer.install(&claude_params());
        assert!(
            outcome.is_ok(),
            "the rest installs: {:?}",
            outcome.as_ref().err()
        );
        let result = outcome.expect("installs");
        assert_hooks_stopped_alone(&tree, &result, "does not let this account add a file");
        assert_eq!(
            std::fs::read_to_string(settings(&tree)).expect("reads"),
            HAND_WRITTEN,
            "the file is as it was"
        );
        let record = installer
            .recorded(&claude_params())
            .expect("reads")
            .expect("a record");
        assert!(record.pending.is_empty(), "no note: {:?}", record.pending);
        assert!(record.is_complete(), "the record is closed");
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_file_with_a_byte_order_mark_or_over_the_limit_or_that_is_a_pipe_stops_the_hooks_alone()
     {
        // A byte order mark is named as one.
        let tree = Tree::create();
        put_settings(&tree, "\u{feff}{}\n");
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("the rest installs");
        assert_hooks_stopped_alone(&tree, &result, "byte order mark");
        // Over 4 MiB.
        let tree = Tree::create();
        put_settings(&tree, &format!("{{{}}}", " ".repeat(4 * 1024 * 1024 + 1)));
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("the rest installs");
        assert_hooks_stopped_alone(&tree, &result, "larger than 4 MiB");
        // A pipe is refused before any read that could wait for a writer.
        let tree = Tree::create();
        std::fs::create_dir_all(tree.home().join(".claude")).expect("a directory");
        let made = run_within(std::process::Command::new("mkfifo").arg(settings(&tree)));
        assert_eq!(made.status, Some(0), "a pipe: {}", made.stderr);
        let installer = tree.installer();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(installer.install(&claude_params()));
        });
        let result = receiver
            .recv_timeout(std::time::Duration::from_secs(CHILD_SECONDS))
            .expect("the installation does not wait on the pipe")
            .expect("the rest installs");
        assert_hooks_stopped_alone(&tree, &result, "not a regular file");
    }

    /// The case runs the same program again, alone, with a creation mask of its own: the mask is
    /// the process's, so no other case of this program may see it. The child is given a deadline.
    #[cfg(unix)]
    #[test]
    fn a_settings_file_keeps_its_access_mode_under_a_restrictive_creation_mask() {
        use std::os::unix::fs::PermissionsExt as _;

        const CHILD: &str = "KR_CASE_UMASK_CHILD";
        let name = "a_settings_file_keeps_its_access_mode_under_a_restrictive_creation_mask";
        if std::env::var_os(CHILD).is_some() {
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
            let tree = Tree::create();
            put_settings(&tree, HAND_WRITTEN);
            std::fs::set_permissions(settings(&tree), std::fs::Permissions::from_mode(0o640))
                .expect("sets it");
            tree.installer()
                .install(&claude_params())
                .expect("installs");
            let mode = std::fs::metadata(settings(&tree))
                .expect("the file")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o640, "the mode stays under a mask of 0077");
            return;
        }
        let path = module_path!()
            .split_once("::")
            .map_or(module_path!(), |(_, rest)| rest);
        let ran = run_within(
            std::process::Command::new(std::env::current_exe().expect("this program"))
                .args([&format!("{path}::{name}"), "--exact", "--test-threads=1"])
                .env(CHILD, "1"),
        );
        assert_eq!(ran.status, Some(0), "{}{}", ran.stdout, ran.stderr);
        assert!(
            ran.stdout.contains("1 passed"),
            "the child ran it: {}",
            ran.stdout
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_another_account_could_replace_is_not_named_in_a_hook() {
        use std::os::unix::fs::PermissionsExt as _;

        let tree = Tree::create();
        let bin = tree
            .program()
            .parent()
            .expect("a bin directory")
            .to_path_buf();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).expect("sets it");
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("the rest installs");
        assert!(!settings(&tree).exists(), "no element was written");
        assert_eq!(
            result.unresolved.len(),
            1,
            "the hooks stop alone, with one line: {:?}",
            result.unresolved
        );
        assert_hooks_stopped_alone(&tree, &result, "written by a group or by others");
        // Back to its owner alone, the next installation writes the elements.
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("sets it");
        let result = tree
            .installer()
            .install(&claude_params())
            .expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        assert_eq!(
            owned(&std::fs::read_to_string(settings(&tree)).expect("reads")).len(),
            hooked_events().len()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_status_never_reads_complete_without_the_hooks() {
        let tree = Tree::create();
        let records = tree.root.join("state").join("agent-tools");
        for (program, why) in [
            ("kr".to_owned(), "no absolute path for `kr`"),
            (
                tree.home().join("loose-kr").display().to_string(),
                "not an installed release",
            ),
        ] {
            let installer = Installer::new(tree.home(), records.clone(), program);
            let result = installer.install(&claude_params()).expect("installs");
            assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
            assert!(
                result.unresolved[0].contains(why),
                "{:?}",
                result.unresolved
            );
            let status = installer.status(&claude_params()).expect("status");
            assert!(
                status.drift.iter().any(|line| line.contains(why)),
                "{:?}",
                status.drift
            );
            assert!(
                !installer
                    .install(&claude_params())
                    .expect("installs")
                    .already_installed
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_event_that_left_the_table_is_retired_by_the_next_installation_and_reported_until_then() {
        for changed in [false, true] {
            let (tree, installer) = installed_over("{\"a\": 1}\n");
            // An older table also hooked `Notification`.
            let (element, digest) = hooks::element_for(&tree.program_text(), "claude-code", 5);
            let value: Value = serde_json::from_str(&element).expect("json");
            let stored = if changed {
                let mut edited = value.clone();
                edited["hooks"][0]["timeout"] = serde_json::json!(6);
                edited
            } else {
                value
            };
            person_edits(&tree, |document| {
                document["hooks"]["Notification"] = serde_json::json!([stored]);
            });
            let mut record = installer
                .recorded(&claude_params())
                .expect("reads")
                .expect("a record");
            record
                .manifest
                .operations
                .push(ChangeOperation::AddConfigurationEntry {
                    path: display(&settings(&tree)),
                    entry: "hooks.Notification (new array)".to_owned(),
                    digest,
                    created_document: false,
                });
            installer.write(&claude_params(), &record).expect("writes");
            let status = installer.status(&claude_params()).expect("status");
            assert!(
                status
                    .drift
                    .iter()
                    .any(|line| line.contains("no longer hooked")),
                "{:?}",
                status.drift
            );
            let result = installer.install(&claude_params()).expect("installs");
            let after = settings_value(&tree);
            if changed {
                assert_eq!(result.unresolved.len(), 1, "{:?}", result.unresolved);
                assert!(
                    result.unresolved[0].contains("stays"),
                    "{:?}",
                    result.unresolved
                );
                assert_eq!(after["hooks"]["Notification"], serde_json::json!([stored]));
            } else {
                assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
                assert!(after["hooks"].get("Notification").is_none(), "{after}");
                let status = installer.status(&claude_params()).expect("status");
                assert!(status.drift.is_empty(), "{:?}", status.drift);
            }
        }
    }

    /// A system that is not a Unix one gets no hook element: its settings file is not made.
    #[cfg(windows)]
    #[test]
    fn no_hook_element_is_written_on_windows() {
        let tree = Tree::create();
        // The program's path is absolute here too (a drive and a folder), so that it is the system
        // and not the path that keeps the elements away.
        assert!(Path::new(&tree.program_text()).is_absolute());
        let installer = tree.installer();
        let result = installer
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect("installs");
        assert!(!settings(&tree).exists(), "no settings file, so no hook");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
    }

    #[test]
    fn a_shared_project_entry_survives_one_installation_being_removed() {
        let tree = Tree::create();
        let installer = tree.installer();
        let project = tree.root.join("project");
        std::fs::create_dir_all(&project).expect("a project");
        let with_project = |agent| AgentToolsParams {
            agent,
            scope: InstallScope::Project,
            project_dir: Nullable::some(display(&project)),
        };
        installer
            .install(&with_project(AgentTarget::ClaudeCode))
            .expect("installs");
        installer
            .install(&with_project(AgentTarget::QoderCli))
            .expect("installs");
        let shared = project.join(".mcp.json");
        assert!(shared.is_file());

        let removed = installer
            .remove(&with_project(AgentTarget::ClaudeCode))
            .expect("removes");
        let configuration: Value =
            serde_json::from_str(&std::fs::read_to_string(&shared).expect("the file"))
                .expect("json");
        assert!(
            configuration["mcpServers"].get("kalareach").is_some(),
            "the other installation still has its server: {configuration}"
        );
        assert!(
            removed
                .retained
                .iter()
                .any(|note| note.contains("still use it")),
            "the removal says why it kept it: {:?}",
            removed.retained
        );

        installer
            .remove(&with_project(AgentTarget::QoderCli))
            .expect("removes");
        let configuration: Value =
            serde_json::from_str(&std::fs::read_to_string(&shared).expect("the file"))
                .expect("json");
        assert!(configuration["mcpServers"].get("kalareach").is_none());
    }

    #[test]
    fn an_installation_action_is_answered_once_and_conflicts_on_a_changed_payload() {
        let tree = Tree::create();
        let installer = tree.installer();
        let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
        let action =
            kr_protocol::ids::ActionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        let digest = digest_of(b"one payload");
        let other = digest_of(b"another payload");

        assert!(
            installer
                .retained(&actor, action, &digest)
                .copied()
                .into_answer_for_test()
                .expect("reads")
                .is_none()
        );
        installer
            .mark_dispatching(&actor, action, &digest, None)
            .expect("marks");
        // A marker with no outcome is uncertain: the files may have changed, and repeating the
        // change is what section 9 forbids.
        let error = installer
            .retained(&actor, action, &digest)
            .copied()
            .into_answer_for_test()
            .expect_err("uncertain");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::OutcomeUnknown
        );

        let result = kr_protocol::envelope::ParamsValue::from_typed(&AgentToolsRemoveResult {
            agent: AgentTarget::Codex,
            scope: InstallScope::User,
            removed: Vec::new(),
            retained: Vec::new(),
        })
        .expect("encodes");
        installer
            .settle(&actor, action, &digest, &result, None)
            .expect("settles");
        assert_eq!(
            installer
                .retained(&actor, action, &digest)
                .copied()
                .into_answer_for_test()
                .expect("reads"),
            Some(result)
        );
        let error = installer
            .retained(&actor, action, &other)
            .copied()
            .into_answer_for_test()
            .expect_err("conflict");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::IdConflict
        );
    }

    #[test]
    fn repairing_a_deleted_file_keeps_the_entry_this_host_already_claimed() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        std::fs::remove_file(
            tree.home()
                .join(".claude/skills/kalareach-contact/TOOLS.md"),
        )
        .expect("removes one file");
        // The entry is still this host's, so the repair replaces the file rather than refusing to
        // touch a server it would otherwise no longer recognise as its own.
        let repaired = installer.install(&params).expect("repairs");
        assert!(!repaired.already_installed);
        assert!(
            tree.home()
                .join(".claude/skills/kalareach-contact/TOOLS.md")
                .is_file()
        );
        assert!(installer.status(&params).expect("reads").drift.is_empty());
    }

    #[test]
    fn an_installation_that_did_not_finish_is_not_reported_as_installed() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        // What a crash between the plan and the last effect leaves behind.
        let path = installer.record_path(&params);
        let text = std::fs::read_to_string(&path).expect("the record");
        std::fs::write(&path, text.replace("\"installed\"", "\"installing\"")).expect("writes");

        let status = installer.status(&params).expect("reads");
        assert!(!status.installed);
        assert!(
            status
                .drift
                .iter()
                .any(|note| note.contains("did not finish"))
        );
        // And a second installation finishes the work rather than reporting it done.
        let again = installer.install(&params).expect("installs");
        assert!(!again.already_installed);
        assert!(installer.status(&params).expect("reads").installed);
    }

    #[test]
    fn a_change_that_may_not_have_happened_is_reported_and_left_alone() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");

        // What a crash between the note and the effect leaves: a record that says a file may or
        // may not have been written. Nothing knows whether this host wrote it, so nothing removes
        // it, and both surfaces say so.
        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        let interrupted = tree.home().join("somebody-elses-file.md");
        std::fs::write(&interrupted, "not this host's").expect("writes");
        record.state = InstallationState::Installing;
        record.pending = vec![ChangeOperation::WriteFile {
            path: display(&interrupted),
            digest: digest_of(b"not this host's"),
            replaced_digest: Nullable::null(),
        }];
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        let status = installer.status(&params).expect("reads");
        assert!(!status.installed);
        assert!(
            status
                .drift
                .iter()
                .any(|note| note.contains("may or may not have been written")),
            "{:?}",
            status.drift
        );
        let removed = installer.remove(&params).expect("removes");
        assert!(interrupted.is_file(), "it is left alone");
        assert!(
            removed
                .retained
                .iter()
                .any(|note| note.contains("may or may not have been written")),
            "{:?}",
            removed.retained
        );
    }

    #[test]
    fn a_file_left_in_flight_is_repaired_rather_than_refused() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");

        // What a crash between writing a skill file and recording it leaves: the file is on disk
        // holding what the note says, and the record does not claim it yet.
        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        let in_flight = record
            .manifest
            .operations
            .iter()
            .position(|operation| matches!(operation, ChangeOperation::WriteFile { .. }))
            .expect("a file was written");
        let operation = record.manifest.operations.remove(in_flight);
        let file = PathBuf::from(operation.path().to_owned());
        record.pending = vec![operation];
        record.state = InstallationState::Installing;
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        installer.install(&params).expect("repairs");

        let repaired = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(repaired.is_complete(), "the repair finishes it");
        assert!(repaired.pending.is_empty(), "nothing is left uncertain");
        assert!(
            installer.status(&params).expect("reads").installed,
            "and it reads as installed"
        );

        // The same file holding somebody else's content is a different matter.
        std::fs::write(&file, "mine, actually").expect("writes");
        let refused = installer.install(&params).expect_err("refuses");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { .. }),
            "{refused:?}"
        );
    }

    #[test]
    fn an_interrupted_configuration_entry_is_finished_by_installing_again() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");

        // What a crash between writing the entry and recording it leaves: the entry is in the
        // document, and the record only says it may be. Codex's hook elements are entries too, so
        // the one that is interrupted is picked by what it is: the server entry.
        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        let written = record
            .manifest
            .operations
            .iter()
            .position(|operation| {
                matches!(operation, ChangeOperation::AddConfigurationEntry { .. })
                    && !hooks::is_hook_operation(operation)
            })
            .expect("an entry was written");
        record.pending = vec![record.manifest.operations.remove(written)];
        record.state = InstallationState::Installing;
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        let repaired = installer.install(&params).expect("repairs");

        assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
        let recorded = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(recorded.is_complete());
        assert!(recorded.pending.is_empty());
        assert!(
            recorded
                .manifest
                .operations
                .iter()
                .any(|operation| matches!(
                    operation,
                    ChangeOperation::AddConfigurationEntry { .. }
                ) && !hooks::is_hook_operation(operation)),
            "the server entry is owned again"
        );
    }

    #[test]
    fn an_interrupted_entry_is_adopted_before_it_is_replaced() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");

        // Interrupted after the entry was written and before it was recorded. The entry is the
        // server entry: Codex's hook elements are entries of the record too.
        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        let written = record
            .manifest
            .operations
            .iter()
            .position(|operation| {
                matches!(operation, ChangeOperation::AddConfigurationEntry { .. })
                    && !hooks::is_hook_operation(operation)
            })
            .expect("an entry was written");
        record.pending = vec![record.manifest.operations.remove(written)];
        record.state = InstallationState::Installing;
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        // The repair wants a different entry, because this host now reaches the tools by another
        // path. The note about the old one is the only evidence that the old one is this host's.
        let elsewhere = tree.program_outside_a_store("elsewhere");
        let moved = Installer::new(tree.home(), installer.records.clone(), elsewhere.clone());
        let repaired = moved.install(&params).expect("repairs");

        // That path is not one of a store, so on a system that writes hook elements the only word
        // for the person is that no hook line names it: nothing is left unaccounted for in the
        // record. Where no hook line is written there is no word to give.
        if cfg!(unix) {
            assert_eq!(repaired.unresolved.len(), 1, "{:?}", repaired.unresolved);
            assert!(
                repaired.unresolved[0].contains("not an installed release of a store"),
                "{:?}",
                repaired.unresolved
            );
        } else {
            assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
        }
        let recorded = moved.recorded(&params).expect("reads").expect("a record");
        assert!(recorded.is_complete());
        assert!(recorded.pending.is_empty());
        assert_eq!(
            recorded.manifest.entry_point,
            vec![elsewhere, "agent-tools".to_owned(), "--stdio".to_owned()],
            "and the entry it owns is the new one"
        );
        // Which it can undo, because it owns it.
        let removed = moved.remove(&params).expect("removes");
        assert!(
            removed.removed.iter().any(|operation| matches!(
                operation,
                ChangeOperation::AddConfigurationEntry { .. }
            ) && !hooks::is_hook_operation(operation)),
            "{:?}",
            removed.removed
        );
    }

    mod durability;

    #[test]
    fn an_interrupted_removal_cannot_claim_an_identical_replacement_server() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let user = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&user).expect("install");
        let document = tree.home().join(".claude.json");
        let original = std::fs::read(&document).expect("server");
        installer.before_server_commit = Some(|path| {
            let old = path.with_extension("original");
            std::fs::rename(path, &old).expect("move original");
            std::fs::copy(old, path).expect("new document");
        });
        assert!(installer.remove(&user).is_err(), "missed a replacement");
        tree.installer().remove(&user).expect("resume");
        assert!(document.is_file(), "resumed removal deleted a replacement");
        assert_eq!(std::fs::read(&document).expect("replacement"), original);
    }

    #[test]
    fn a_changed_server_is_not_claimed_again_after_an_interrupted_removal() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let user = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&user).expect("install");
        let path = tree.home().join(".claude.json");
        let original = std::fs::read(&path).expect("server");
        installer.before_server_commit = Some(|document| {
            std::fs::write(
                document,
                r#"{"mcpServers":{"kalareach":{"command":"other"}}}"#,
            )
            .expect("edit");
        });
        assert!(installer.remove(&user).is_err());
        let record = installer.recorded(&user).expect("read").expect("record");
        assert_eq!(record.state, InstallationState::Removing);
        assert!(
            !record
                .manifest
                .operations
                .iter()
                .any(|op| names_path(op.path(), &path)),
            "kept a claim after the server changed"
        );
        std::fs::write(&path, &original).expect("restore entry");
        tree.installer().remove(&user).expect("resume");
        assert_eq!(std::fs::read(path).expect("unclaimed"), original);
    }

    fn user_change(
        installer: &Installer,
        params: &AgentToolsParams,
        intent: InstallIntent,
    ) -> AgentToolsInstallUserResult {
        let prepared = installer
            .prepare(params, Change::User(intent))
            .expect("admitted");
        let actor = ActorId::new("local:owner").expect("actor");
        let id = ActionId::new(kr_ipc::new_uuid());
        let digest = digest_of(b"user action");
        installer
            .mark_dispatching(&actor, id, &digest, prepared.evidence(params))
            .expect("dispatch");
        installer
            .apply(params, prepared, &actor, id, &digest)
            .expect("user install")
            .to_typed()
            .expect("user report")
    }

    #[cfg(unix)]
    #[test]
    fn removal_survives_an_interrupted_undo_and_an_unfinished_reinstall() {
        use AgentToolsInstallUserResult::{Install, LeftOff, Unfinished};
        let tree = Tree::create();
        let installer = tree.installer();
        let params = codex_params();
        let guided = || user_change(&tree.installer(), &params, InstallIntent::Setup);
        let explicit = || user_change(&tree.installer(), &params, InstallIntent::Explicit);
        assert!(matches!(guided(), Install { install } if install.unresolved.is_empty()));
        // Force the real removal to stop after the rename and before its first undo.
        let previous = std::fs::read(codex_hooks(&tree)).expect("hooks");
        let refused = kr_flush::testing::refuse_flushes_of(installer.records.clone());
        let stopped = installer.remove(&params);
        drop(refused);
        assert!(matches!(stopped, Err(ControllerError::Storage { .. })));
        let path = installer.record_path(&params);
        let read = || -> Value {
            serde_json::from_slice(&std::fs::read(&path).expect("journal")).expect("JSON")
        };
        let removing = read();
        assert_eq!(removing["state"], "removing");
        assert_eq!(removing["version"], 3);
        assert!(
            !removing["manifest"]["operations"]
                .as_array()
                .expect("claims")
                .is_empty()
        );
        assert!(
            matches!(
                guided(),
                Unfinished {
                    change: UnfinishedInstallation::Removal,
                    ..
                }
            ),
            "retried an interrupted removal"
        );
        assert_eq!(
            std::fs::read(codex_hooks(&tree)).expect("unchanged"),
            previous
        );
        installer.remove(&params).expect("resume removal");
        assert!(!codex_hooks(&tree).exists());
        assert!(matches!(guided(), LeftOff { .. }), "removal lost");
        assert!(
            installer.prepare(&params, Change::Install).is_err(),
            "legacy caller restored a removal"
        );

        let refused = kr_flush::testing::refuse_flushes_of(installer.records.clone());
        let stopped = installer.install(&params);
        drop(refused);
        assert!(matches!(stopped, Err(ControllerError::Storage { .. })));
        assert_eq!(read()["state"], "reinstalling");
        assert!(
            matches!(
                guided(),
                Unfinished {
                    change: UnfinishedInstallation::Reinstallation,
                    ..
                }
            ),
            "interrupted reinstall lost the removal"
        );
        assert!(!codex_hooks(&tree).exists());

        let foreign = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/local/bin/kr agent hook codex"}]}]}}"#;
        put_codex_hooks(&tree, foreign);
        assert!(matches!(explicit(), Install { install } if !install.unresolved.is_empty()));
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("hooks"),
            foreign
        );
        put_codex_hooks(&tree, "{}");
        assert!(
            matches!(
                guided(),
                Unfinished {
                    change: UnfinishedInstallation::Reinstallation,
                    ..
                }
            ),
            "setup repeated an unfinished reinstall"
        );
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("hooks"),
            "{}"
        );
        assert!(
            matches!(explicit(), Install { install } if install.unresolved.is_empty() && !install.next_steps.is_empty())
        );
        assert!(matches!(guided(), Install { install } if install.already_installed));
    }

    #[test]
    fn an_explicit_reinstall_commits_before_promotion() {
        use WriteFault::{Before, Flush};
        use WriteStage::{Manifest, Promotion, Receipt};
        for fault in [
            Before(Manifest),
            Flush(Manifest),
            Before(Receipt),
            Flush(Receipt),
            Before(Promotion),
            Flush(Promotion),
        ] {
            let tree = Tree::create();
            let mut installer = tree.installer();
            let user = params(AgentTarget::Codex, InstallScope::User);
            installer.remove(&user).expect("remove");
            let prepared = installer
                .prepare(&user, Change::User(InstallIntent::Explicit))
                .expect("reinstall");
            let actor = ActorId::new("local:owner").expect("actor");
            let id = ActionId::new(kr_ipc::new_uuid());
            let digest = digest_of(b"explicit reinstall");
            let action = installer.action_path(&actor, id);
            let journal = installer.record_path(&user);
            let file = installer
                .layout(&user)
                .expect("layout")
                .skills
                .join("SKILL.md");
            installer
                .mark_dispatching(&actor, id, &digest, prepared.evidence(&user))
                .expect("marker");
            let read = |path: &Path| -> Value {
                serde_json::from_slice(&std::fs::read(path).expect("read")).expect("JSON")
            };
            let marker = read(&action);
            assert_eq!(marker["version"], 3);
            assert_eq!(marker["user_protection"]["operation"], "reinstallation");
            assert_eq!(marker["user_protection"]["agent"], "codex");
            installer.fault = Some(fault);
            let answer = installer.apply(&user, prepared, &actor, id, &digest);
            let committed = matches!(fault, Before(Promotion) | Flush(Promotion));
            let visible = committed || matches!(fault, Flush(Receipt));
            assert_eq!(answer.is_ok(), committed, "{fault:?}");
            if !committed {
                assert!(matches!(answer, Err(ControllerError::Uncertain { .. })));
            }
            let receipt = read(&action);
            assert_eq!(receipt["user_protection"], marker["user_protection"]);
            assert_eq!(
                receipt["state"],
                if visible { "applied" } else { "dispatching" }
            );
            let mut saved = read(&journal);
            assert_eq!(saved["version"], 3);
            assert_eq!(saved["pending"], json!([]));
            assert!(file.is_file());
            let promoted = matches!(fault, Flush(Promotion));
            assert_eq!(
                saved["state"],
                if promoted {
                    "installed"
                } else {
                    "reinstalling"
                },
                "{fault:?}"
            );
            if promoted {
                let guard = kr_flush::testing::refuse_flushes_of(installer.records.clone());
                assert!(
                    tree.installer()
                        .prepare(&user, Change::User(InstallIntent::Setup))
                        .is_err(),
                    "unflushed promotion allowed repair"
                );
                drop(guard);
                // A crash can leave the last durable journal after an unflushed promotion.
                saved["state"] = json!("reinstalling");
                saved
                    .as_object_mut()
                    .expect("record")
                    .remove("superseded_removals");
                std::fs::write(&journal, saved.to_string()).expect("restore protected journal");
            }
            std::fs::remove_file(&file).expect("drift");
            let restarted = tree.installer();
            let replay = restarted
                .retained(&actor, id, &digest)
                .into_answer_for_test();
            if visible {
                let result = replay.expect("retained").expect("outcome");
                if committed {
                    assert_eq!(answer.expect("committed report"), result);
                }
            } else {
                assert!(matches!(replay, Err(ControllerError::Uncertain { .. })));
            }
            assert!(matches!(
                restarted
                    .retained(&actor, id, &digest_of(b"changed"))
                    .into_answer_for_test(),
                Err(ControllerError::IdConflict { .. })
            ));
            assert_eq!(read(&journal), saved, "replay promoted a journal");
            assert_eq!(read(&action), receipt);
            assert!(restarted.prepare(&user, Change::Install).is_err());
            assert!(matches!(
                user_change(&restarted, &user, InstallIntent::Setup),
                AgentToolsInstallUserResult::Unfinished {
                    change: UnfinishedInstallation::Reinstallation,
                    ..
                }
            ));
            assert!(!file.exists(), "setup restored a missing file");
            assert!(
                matches!(user_change(&restarted, &user, InstallIntent::Explicit), AgentToolsInstallUserResult::Install { install } if install.unresolved.is_empty())
            );
            assert_eq!(read(&journal)["state"], "installed");
            std::fs::remove_file(&file).expect("fresh drift");
            user_change(&tree.installer(), &user, InstallIntent::Setup);
            assert!(file.exists());
            assert_eq!(
                read(&journal)["version"],
                3,
                "ordinary repair downgraded the journal"
            );
        }
    }

    #[test]
    fn protected_markers_and_results_survive_journal_loss() {
        use UnfinishedInstallation::{Reinstallation, Removal, Unconfirmed};
        for (change, interruption) in [
            (Change::Remove, Removal),
            (Change::User(InstallIntent::Explicit), Reinstallation),
        ] {
            let tree = Tree::create();
            let installer = tree.installer();
            let user = params(AgentTarget::Codex, InstallScope::User);
            installer.remove(&user).expect("removed");
            let prepared = installer.prepare(&user, change).expect("explicit change");
            let actor = ActorId::new("local:owner").expect("actor");
            let id = ActionId::new(kr_ipc::new_uuid());
            let digest = digest_of(b"change");
            installer
                .mark_dispatching(&actor, id, &digest, prepared.evidence(&user))
                .expect("dispatch");
            let journal = installer.record_path(&user);
            let guided = Change::User(InstallIntent::Setup);
            let saved = std::fs::read(&journal).expect("original");
            std::fs::remove_file(&journal).expect("lost journal");
            assert_eq!(
                tree.installer()
                    .prepare(&user, guided)
                    .expect("surviving marker"),
                Prepared::Skip(Protection::Unfinished(interruption))
            );
            assert!(tree.installer().prepare(&user, Change::Install).is_err());
            std::fs::write(&journal, saved).expect("return journal");
            installer
                .apply(&user, prepared, &actor, id, &digest)
                .expect("settled");
            std::fs::remove_file(&journal).expect("only the result survives");
            let expected = if change == Change::Remove {
                Protection::Removed
            } else {
                Protection::Unfinished(Unconfirmed)
            };
            assert_eq!(
                tree.installer()
                    .prepare(&user, guided)
                    .expect("surviving result"),
                Prepared::Skip(expected)
            );
            assert_eq!(
                tree.installer()
                    .prepare(&params(AgentTarget::ClaudeCode, InstallScope::User), guided)
                    .expect("another agent"),
                Prepared::InstallUser
            );
            let path = installer.action_path(&actor, id);
            let mut wrong: Value =
                serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("JSON");
            wrong["user_protection"]["agent"] = json!("claude-code");
            std::fs::write(&path, wrong.to_string()).expect("wrong agent");
            assert!(
                installer.prepare(&user, guided).is_err(),
                "accepted contradictory evidence"
            );
            assert!(
                installer
                    .retained(&actor, id, &digest)
                    .into_answer_for_test()
                    .is_err()
            );
        }
    }

    #[test]
    fn a_bare_skip_replays_but_cannot_confirm_a_removal() {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        let actor = ActorId::new("local:owner").expect("actor");
        let id = ActionId::new(kr_ipc::new_uuid());
        let digest = digest_of(b"old setup");
        let skip =
            ParamsValue::from_typed(&AgentToolsInstallUserResult::LeftOff { agent: user.agent })
                .expect("encodes");
        installer
            .settle(&actor, id, &digest, &skip, None)
            .expect("old skip");
        assert_eq!(
            installer
                .retained(&actor, id, &digest)
                .into_answer_for_test()
                .expect("read"),
            Some(skip)
        );
        for conflict in [false, true] {
            if conflict {
                keep_receipt(&installer, &installer.remove(&user).expect("removal"));
                std::fs::remove_file(installer.record_path(&user)).expect("lost journal");
            }
            assert!(
                matches!(
                    user_change(&tree.installer(), &user, InstallIntent::Setup),
                    AgentToolsInstallUserResult::Unfinished {
                        change: UnfinishedInstallation::Unconfirmed,
                        ..
                    }
                ),
                "a bare skip claimed completion"
            );
            assert!(!installer.record_path(&user).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unresolved_hook_receipt_cannot_authorise_a_repair() {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = codex_params();
        installer.remove(&user).expect("remove");
        put_codex_hooks(
            &tree,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/local/bin/kr agent hook codex"}]}]}}"#,
        );
        let report = user_change(&installer, &user, InstallIntent::Explicit);
        assert!(
            matches!(report, AgentToolsInstallUserResult::Install { install } if !install.unresolved.is_empty())
        );
        std::fs::remove_file(installer.record_path(&user)).expect("lost journal");
        put_codex_hooks(&tree, "{}");
        assert_eq!(
            user_change(&tree.installer(), &user, InstallIntent::Setup),
            AgentToolsInstallUserResult::Unfinished {
                agent: user.agent,
                change: UnfinishedInstallation::Reinstallation,
            }
        );
        assert_eq!(
            std::fs::read_to_string(codex_hooks(&tree)).expect("unchanged"),
            "{}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn partial_removal_and_incomplete_files_never_count_as_finished() {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let user = codex_params();
        installer.install(&user).expect("installed");
        let root = installer.layout(&user).expect("layout").skills;
        let refused = kr_flush::testing::refuse_flushes_of(root.clone());
        assert!(installer.remove(&user).is_err());
        drop(refused);
        assert!(!codex_hooks(&tree).exists());
        assert!(!root.join("SKILL.md").exists());
        assert!(root.join("manifest.json").is_file());
        assert!(matches!(
            user_change(&tree.installer(), &user, InstallIntent::Setup),
            AgentToolsInstallUserResult::Unfinished {
                change: UnfinishedInstallation::Removal,
                ..
            }
        ));
        assert!(!codex_hooks(&tree).exists());
        installer.remove(&user).expect("resume");
        installer.before_skill_write = Some(|path| {
            if path.ends_with("manifest.json") {
                std::fs::write(path.with_file_name("SKILL.md"), "owner edit").expect("edit");
            }
        });
        let result = user_change(&installer, &user, InstallIntent::Explicit);
        assert!(
            matches!(result, AgentToolsInstallUserResult::Install { install } if !install.unresolved.is_empty()),
            "reported incomplete files as finished"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("SKILL.md")).expect("skill"),
            "owner edit"
        );
        assert_eq!(
            installer
                .recorded(&user)
                .expect("read")
                .expect("journal")
                .state,
            InstallationState::Reinstalling
        );
    }

    #[test]
    fn only_a_retained_user_removal_without_a_journal_seeds_a_choice() {
        use kr_protocol::ids::{ActionId, ActorId};
        let tree = Tree::create();
        let installer = tree.installer();
        let actor = ActorId::new("local:owner").expect("actor");
        let params = params(AgentTarget::Codex, InstallScope::User);
        let guided = || installer.prepare(&params, Change::User(InstallIntent::Setup));
        let digest = digest_of(b"payload");
        let write = |agent, scope| {
            let id = ActionId::new(kr_ipc::new_uuid());
            let removed = AgentToolsRemoveResult {
                agent,
                scope,
                removed: vec![],
                retained: vec![],
            };
            let result = kr_protocol::envelope::ParamsValue::from_typed(&removed).expect("encodes");
            installer
                .settle(&actor, id, &digest, &result, None)
                .expect("retains");
            installer.action_path(&actor, id)
        };
        installer
            .mark_dispatching(&actor, ActionId::new(kr_ipc::new_uuid()), &digest, None)
            .expect("unfinished action");
        write(AgentTarget::Codex, InstallScope::Project);
        write(AgentTarget::ClaudeCode, InstallScope::User);
        assert_eq!(guided().expect("unrelated"), Prepared::InstallUser);
        let kept = write(params.agent, params.scope);
        assert!(
            installer.prepare(&params, Change::Install).is_err(),
            "legacy install ignored receipt"
        );
        assert!(
            matches!(
                user_change(&installer, &params, InstallIntent::Setup),
                AgentToolsInstallUserResult::LeftOff { .. }
            ),
            "historical removal lost"
        );
        std::fs::remove_file(kept).expect("receipt expires");
        let file = installer.record_path(&params);
        let saved = std::fs::read(&file).expect("choice persisted");
        assert_eq!(
            guided().expect("durable"),
            Prepared::Skip(Protection::Removed)
        );
        let legacy = installer.records.join("codex-user-aabb.json");
        std::fs::write(&legacy, &saved).expect("second name");
        assert!(guided().is_err(), "accepted ambiguous records");
        std::fs::remove_file(&file).expect("only the old name");
        assert_eq!(
            guided().expect("legacy name"),
            Prepared::Skip(Protection::Removed)
        );
        std::fs::write(&legacy, "{").expect("damage journal");
        assert!(guided().is_err(), "accepted an unreadable journal");
        std::fs::remove_file(&legacy).expect("journal absent");
        let bad = write(params.agent, params.scope);
        std::fs::write(&bad, "{}").expect("damage receipt");
        let Err(Declined::ByARecord(error)) = guided() else {
            panic!("expected a refusal for the damaged receipt");
        };
        let error = error.into_answer_for_test();
        assert!(
            error.to_string().contains(&display(&bad)),
            "missing receipt path: {error}"
        );
        assert!(!file.exists());
    }

    fn keep_receipt(installer: &Installer, result: &impl serde::Serialize) -> PathBuf {
        let actor = kr_protocol::ids::ActorId::new("local:owner").expect("actor");
        let id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
        let result = kr_protocol::envelope::ParamsValue::from_typed(result).expect("encodes");
        installer
            .settle(&actor, id, &digest_of(b"payload"), &result, None)
            .expect("retains");
        installer.action_path(&actor, id)
    }

    #[test]
    fn a_surviving_legacy_installation_cannot_cancel_a_removal() {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        let file = installer
            .layout(&user)
            .expect("layout")
            .skills
            .join("SKILL.md");
        let current = installer.record_path(&user);
        let legacy = installer.records.join("codex-user-aabb.json");
        user_change(&installer, &user, InstallIntent::Setup);
        let original = std::fs::read(&current).expect("installed");
        let journal: Value = serde_json::from_slice(&original).expect("journal");
        assert_eq!(journal["version"], 2);
        assert_eq!(journal["state"], "installed");

        let removal = installer.remove(&user).expect("remove");
        keep_receipt(&installer, &removal);
        // An older controller removed only the current journal, leaving a second copy.
        std::fs::remove_file(&current).expect("current journal");
        std::fs::write(&legacy, &original).expect("surviving record");
        for change in [Change::User(InstallIntent::Setup), Change::Install] {
            let Err(Declined::ByARecord(error)) = tree.installer().prepare(&user, change) else {
                panic!("accepted a stale installation");
            };
            let detail = error.into_answer_for_test().to_string();
            assert!(
                detail.contains(&display(&legacy)) && detail.contains("kr skill install"),
                "{detail}"
            );
        }
        assert!(!file.exists() && !current.exists());
        assert_eq!(std::fs::read(&legacy).expect("still owned"), original);
        let mut project = params(user.agent, InstallScope::Project);
        project.project_dir = Nullable::some(display(&tree.home()));
        assert_eq!(
            installer
                .prepare(&project, Change::Install)
                .expect("separate project"),
            Prepared::Install
        );

        let answer = user_change(&tree.installer(), &user, InstallIntent::Explicit);
        assert!(
            matches!(answer, AgentToolsInstallUserResult::Install { install } if install.unresolved.is_empty())
        );
        assert!(file.exists() && !legacy.exists());
        let restored: Value =
            serde_json::from_slice(&std::fs::read(&current).expect("restored")).expect("journal");
        assert_eq!(restored["version"], 3);
        assert_eq!(restored["state"], "installed");
        std::fs::remove_file(&file).expect("drift");
        user_change(&tree.installer(), &user, InstallIntent::Setup);
        assert!(file.exists(), "ignored a completed explicit installation");
    }

    #[cfg(unix)]
    #[test]
    fn protected_changes_keep_legacy_claims_before_migration() {
        for reinstall in [true, false] {
            let tree = Tree::create();
            let installer = tree.installer();
            let user = codex_params();
            let current = installer.record_path(&user);
            let legacy = installer.records.join("codex-user-aabb.json");
            let installed = installer.install(&user).expect("install");
            let mut saved = installer.recorded(&user).expect("read").expect("record");
            saved.version = 2;
            saved.pending.push(ChangeOperation::CreateDirectory {
                path: display(&tree.home()),
            });
            let removal = installer.remove(&user).expect("remove");
            keep_receipt(&installer, &removal);
            std::fs::remove_file(&current).expect("released removal");
            std::fs::write(&legacy, serde_json::to_vec(&saved).expect("encodes")).expect("legacy");
            let refused = kr_flush::testing::refuse_flushes_of(installer.records.clone());
            let result = if reinstall {
                let prepared = installer
                    .prepare(&user, Change::User(InstallIntent::Explicit))
                    .expect("explicit");
                installer.install_user(&user, prepared).map(|_| ())
            } else {
                installer.remove(&user).map(|_| ())
            };
            drop(refused);
            assert!(matches!(result, Err(ControllerError::Storage { .. })));
            assert!(!current.exists(), "migrated before protection");
            let record: InstallationRecord =
                serde_json::from_slice(&std::fs::read(&legacy).expect("legacy")).expect("journal");
            assert_eq!(record.version, 3);
            assert_eq!(
                record.state,
                if reinstall {
                    InstallationState::Reinstalling
                } else {
                    InstallationState::Removing
                }
            );
            assert_eq!(record.manifest, installed.manifest);
            assert_eq!(record.pending, saved.pending);
            assert!(tree.installer().prepare(&user, Change::Install).is_err());
            assert!(!codex_hooks(&tree).exists());
        }
    }

    #[test]
    fn a_left_off_receipt_alone_preserves_only_that_agents_choice() {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        installer.remove(&user).expect("remove");
        let skipped = user_change(&installer, &user, InstallIntent::Setup);
        assert!(matches!(
            skipped,
            AgentToolsInstallUserResult::LeftOff { .. }
        ));
        // Keep only the genuine, scoped skip, without a removal receipt.
        let journal = installer.record_path(&user);
        std::fs::remove_file(&journal).expect("lost journal");
        let other = params(AgentTarget::ClaudeCode, InstallScope::User);
        let guided = Change::User(InstallIntent::Setup);
        assert_eq!(
            tree.installer()
                .prepare(&other, guided)
                .expect("separate agent"),
            Prepared::InstallUser
        );
        assert!(
            tree.installer().prepare(&user, Change::Install).is_err(),
            "unmarked request ignored left_off"
        );
        assert_eq!(
            user_change(&tree.installer(), &user, InstallIntent::Setup),
            skipped
        );
        assert_eq!(
            installer
                .recorded(&user)
                .expect("read")
                .expect("choice")
                .state,
            InstallationState::Removed
        );
    }

    #[test]
    fn early_receipts_distinguish_installation_from_user_removal() {
        for version in [0, 1] {
            let tree = Tree::create();
            let installer = tree.installer();
            let user = params(AgentTarget::Codex, InstallScope::User);
            let keep = |value: Value| {
                let path = keep_receipt(&installer, &value);
                let mut receipt: Value =
                    serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("receipt");
                if version == 0 {
                    receipt.as_object_mut().expect("object").remove("version");
                } else {
                    receipt["version"] = json!(version);
                }
                std::fs::write(path, receipt.to_string()).expect("early receipt");
            };
            let mut manifest = manifest_value();
            manifest["operations"] = json!([]);
            keep(json!({"manifest": manifest, "already_installed": true}));
            let guided = || installer.prepare(&user, Change::User(InstallIntent::Setup));
            assert_eq!(guided().expect("install"), Prepared::InstallUser);
            keep(json!({"agent": "codex", "scope": "user", "removed": [], "retained": []}));
            assert_eq!(
                guided().expect("removal"),
                Prepared::Skip(Protection::Removed)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_reinstall_from_a_receipt_starts_protected() {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = codex_params();
        keep_receipt(&installer, &installer.remove(&user).expect("remove"));
        let path = installer.record_path(&user);
        std::fs::remove_file(&path).expect("no journal");
        let prepared = installer
            .prepare(&user, Change::User(InstallIntent::Explicit))
            .expect("explicit");
        let refused = kr_flush::testing::refuse_flushes_of(installer.records.clone());
        let stopped = installer.install_user(&user, prepared);
        drop(refused);
        assert!(matches!(stopped, Err(ControllerError::Storage { .. })));
        let journal: Value =
            serde_json::from_slice(&std::fs::read(path).expect("journal")).expect("JSON");
        assert_eq!(journal["version"], 3);
        assert_eq!(journal["state"], "reinstalling");
        assert!(matches!(
            user_change(&tree.installer(), &user, InstallIntent::Setup),
            AgentToolsInstallUserResult::Unfinished {
                change: UnfinishedInstallation::Reinstallation,
                ..
            }
        ));
        assert!(!codex_hooks(&tree).exists());
    }

    #[test]
    fn inconsistent_removal_journals_are_refused() {
        let record =
            json!({"version":3, "state":"removed", "manifest":manifest_value(), "pending":[]});
        let mut old = record.clone();
        old["version"] = json!(2);
        let mut project = record.clone();
        project["manifest"]["scope"] = json!("project");
        let duplicate = record
            .to_string()
            .replacen('{', r#"{"state":"installed","#, 1);
        for (text, reason) in [
            (old.to_string(), "version 3"),
            (project.to_string(), "user installation"),
            (record.to_string(), "cannot own files"),
            (duplicate, "duplicate field `state`"),
        ] {
            let error = read_record(&text).expect_err("invalid protection");
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_result_an_earlier_build_retained_is_still_readable() {
        let tree = Tree::create();
        let installer = tree.installer();
        let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
        let action =
            kr_protocol::ids::ActionId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16]));
        let digest = digest_of(b"the payload");
        // The shape that build recorded: an installation result with no account of what it could
        // not resolve, because it had no such account to give.
        let manifest = ChangeManifest {
            skill_version: SKILL_VERSION.to_owned(),
            agent: params(AgentTarget::Codex, InstallScope::User).agent,
            scope: InstallScope::User,
            root: "/somewhere".to_owned(),
            entry_point: vec!["kr".to_owned()],
            operations: Vec::new(),
        };
        let stored = kr_cbor::CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries([
                (
                    "manifest".to_owned(),
                    kr_cbor::to_canonical_value(&manifest).expect("encodes"),
                ),
                (
                    "already_installed".to_owned(),
                    kr_cbor::CanonicalValue::Bool(true),
                ),
            ])
            .expect("a map"),
        );
        installer
            .write_action(
                &actor,
                action,
                &ActionRecord {
                    // As an earlier build wrote it: no format stated.
                    version: 0,
                    user_protection: None,
                    digest: hex(digest.as_bytes()),
                    state: "applied".to_owned(),
                    result: Some(hex(&kr_cbor::encode(&stored))),
                },
            )
            .expect("writes the action record");

        let answer = installer
            .retained(&actor, action, &digest)
            .copied()
            .into_answer_for_test()
            .expect("reads")
            .expect("an answer");

        let result: AgentToolsInstallResult = answer.to_typed().expect("this build can read it");
        assert!(result.already_installed);
        assert!(result.unresolved.is_empty());

        // The record was written again: stamped, and holding the result in this build's shape, so
        // the conversion is no longer needed to read it.
        let text =
            std::fs::read_to_string(installer.action_path(&actor, action)).expect("a record");
        let record: ActionRecord = serde_json::from_str(&text).expect("a record");
        assert_eq!(record.version, UNTAGGED_ACTION_VERSION);
        let kept = kr_cbor::decode(
            &unhex(&record.result.expect("a result")).expect("hexadecimal"),
            &kr_cbor::Limits::DEFAULT,
        )
        .expect("a value");
        let kr_cbor::CanonicalValue::Map(kept) = kept else {
            panic!("a result is a map");
        };
        assert!(kept.get("unresolved").is_some(), "the result is converted");
        assert!(
            kept.get("next_steps").is_some(),
            "the list of the person's next steps is added"
        );
        assert!(result.next_steps.is_empty());
    }

    /// A retained installation action names the format it is written in, and one of a later format
    /// is refused rather than answered from.
    #[test]
    fn a_retained_action_names_its_format_and_a_later_one_is_refused() {
        let tree = Tree::create();
        let installer = tree.installer();
        let actor = kr_protocol::ids::ActorId::new("local:owner").expect("a principal");
        let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
        let digest = Digest256::from_bytes([7; 32]);
        installer
            .mark_dispatching(&actor, action, &digest, None)
            .expect("marks");
        let path = installer.action_path(&actor, action);
        let read = |path: &Path| -> Value {
            serde_json::from_slice(&std::fs::read(path).expect("the record")).expect("JSON")
        };
        assert_eq!(read(&path)["version"], UNTAGGED_ACTION_VERSION);

        // A record written before the format was recorded is written again, stamped, when it is
        // read for an answer.
        let mut older = read(&path);
        older.as_object_mut().expect("an object").remove("version");
        std::fs::write(&path, older.to_string()).expect("rewritten");
        let answered = installer
            .retained(&actor, action, &digest)
            .copied()
            .into_answer_for_test()
            .expect_err("a marker with no outcome is uncertain");
        assert!(matches!(answered, ControllerError::Uncertain { .. }));
        assert_eq!(read(&path)["version"], UNTAGGED_ACTION_VERSION);

        let mut later = read(&path);
        later["version"] = serde_json::json!(ACTION_RECORD_VERSION + 1);
        std::fs::write(&path, later.to_string()).expect("rewritten");
        assert!(
            matches!(
                installer
                    .retained(&actor, action, &digest)
                    .copied()
                    .into_answer_for_test(),
                Err(ControllerError::InvalidArgument(_))
            ),
            "a record of a later format is refused"
        );
    }

    /// A directory that hands out access is not a place to replace a file.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_document_in_a_directory_that_grants_access_is_not_replaced() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");
        let document = tree.home().join(".codex/config.toml");
        // The document itself carries nothing; its directory gives what is made in it a grant the
        // document does not have.
        exacl::setfacl(
            &[document.parent().expect("a directory")],
            &[exacl::AclEntry::allow_group(
                "everyone",
                exacl::Perm::READ,
                Some(exacl::Flag::FILE_INHERIT),
            )],
            None,
        )
        .expect("grants access through the directory");

        let refused = installer
            .install(&params)
            .expect_err("refuses to replace it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("grants access to the files created in it")),
            "{refused:?}"
        );

        // And the write itself refuses, wherever it is reached from.
        let refused = write_atomically(&document, b"anything", PRIVATE).expect_err("refuses");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("given an access-control list by the directory")),
            "{refused:?}"
        );
    }

    #[test]
    fn an_unaccounted_change_keeps_an_installation_open() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");

        // A note about something this installation no longer touches. Nothing this run does can
        // resolve it, and nothing may claim it.
        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        let stranded = tree.home().join("something-else.md");
        std::fs::write(&stranded, "who wrote this?").expect("writes");
        record.pending = vec![ChangeOperation::WriteFile {
            path: display(&stranded),
            digest: digest_of(b"who wrote this?"),
            replaced_digest: Nullable::null(),
        }];
        record.state = InstallationState::Installing;
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        let installed = installer.install(&params).expect("installs what it can");

        assert_eq!(installed.unresolved.len(), 1, "{:?}", installed.unresolved);
        assert!(installed.unresolved[0].contains("by hand"));
        let status = installer.status(&params).expect("reads");
        assert!(!status.installed, "it is not finished");
        assert!(
            status
                .drift
                .iter()
                .any(|note| note.contains("may or may not have been written")),
            "{:?}",
            status.drift
        );
        assert!(stranded.is_file(), "and it is left alone");
    }

    #[test]
    fn a_directory_an_earlier_attempt_was_unsure_of_does_not_hold_an_installation_open() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");

        let path = installer.record_path(&params);
        let mut record =
            read_record(&std::fs::read_to_string(&path).expect("the record")).expect("reads");
        // A directory that is there, which this host may or may not have made. Not claiming it and
        // forgetting the note come to the same thing: a removal leaves it either way.
        let directory = tree.home().join(".claude");
        record.pending = vec![ChangeOperation::CreateDirectory {
            path: display(&directory),
        }];
        record.state = InstallationState::Installing;
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("encodes"),
        )
        .expect("writes");

        let repaired = installer.install(&params).expect("repairs");

        assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
        let recorded = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(recorded.is_complete(), "it finished");
        assert!(recorded.pending.is_empty(), "and left nothing uncertain");
    }

    /// A document somebody restricted beyond its mode bits is not replaced.
    ///
    /// Only this platform can be tested here: it is the one whose access controls this build can
    /// read without the platform calls this crate does not make.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_configuration_protected_by_an_access_control_list_is_refused() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");
        let document = tree.home().join(".codex/config.toml");
        // Declared after the tree, so it is dropped first however the test ends: a document this
        // account may not delete would keep the tree it is in from ever being removed.
        let restriction = Restriction(document.clone());
        exacl::setfacl(
            &[&document],
            &[exacl::AclEntry::deny_group(
                "everyone",
                exacl::Perm::DELETE,
                None,
            )],
            None,
        )
        .expect("restricts the document");

        let refused = installer
            .install(&params)
            .expect_err("refuses to replace it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("access-control list")),
            "{refused:?}"
        );

        let refused = installer
            .remove(&params)
            .expect_err("refuses to rewrite it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("access-control list")),
            "{refused:?}"
        );
        assert!(
            tree.home()
                .join(".agents/skills/kalareach-contact/SKILL.md")
                .is_file(),
            "and nothing was taken before the refusal"
        );

        // With the restriction lifted, the tree goes as every other test's does.
        let root = tree.root.clone();
        drop(restriction);
        drop(tree);
        assert!(
            !root.exists(),
            "the tree the restricted document was in is removed: {}",
            root.display()
        );
    }

    /// Runs one of this platform's own tools on a file this test made, and fails the test when it
    /// fails.
    #[cfg(windows)]
    fn run(program: &str, arguments: &[&std::ffi::OsStr]) {
        let output = std::process::Command::new(program)
            .args(arguments)
            .output()
            .unwrap_or_else(|error| panic!("{program} starts: {error}"));
        assert!(
            output.status.success(),
            "{program} failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Who can reach a file, as the installer reads it.
    #[cfg(windows)]
    fn access_of(path: &Path) -> kr_ipc::paths::FileAccess {
        kr_ipc::paths::FileAccess::of(path)
            .unwrap_or_else(|refusal| panic!("{} is read: {refusal:?}", path.display()))
    }

    /// KR-REQ-11.50: on Windows a configuration with an entry set on it is not replaced: an
    /// installation and a removal both refuse before anything is written, and the document keeps
    /// its bytes and who can read it.
    #[cfg(windows)]
    #[test]
    fn a_configuration_with_an_entry_set_on_it_is_refused_before_anything_is_written() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");
        let document = tree.home().join(".codex/config.toml");
        run(
            "icacls.exe",
            &[
                document.as_os_str(),
                "/grant".as_ref(),
                "*S-1-1-0:(R)".as_ref(),
            ],
        );
        let bytes = std::fs::read(&document).expect("the document");
        let access = access_of(&document);
        let before = files_under(&tree.root);

        let refused = installer
            .install(&params)
            .expect_err("refuses to replace it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("access-control list")),
            "{refused:?}"
        );
        let refused = installer
            .remove(&params)
            .expect_err("refuses to rewrite it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("access-control list")),
            "{refused:?}"
        );
        assert_eq!(
            files_under(&tree.root),
            before,
            "nothing was written or taken"
        );
        assert_eq!(std::fs::read(&document).expect("the document"), bytes);
        assert_eq!(access_of(&document), access);
    }

    /// KR-REQ-11.50: on Windows a configuration its directory made is replaced by one that reads
    /// back the same owner and lists, by an installation and again by a removal.
    #[cfg(windows)]
    #[test]
    fn a_configuration_its_directory_made_is_replaced_with_the_same_access() {
        let tree = Tree::create();
        let document = tree.home().join(".claude.json");
        std::fs::write(&document, r#"{"theme":"dark"}"#).expect("writes the configuration");
        let before = access_of(&document);
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);

        installer.install(&params).expect("installs");
        let written = std::fs::read_to_string(&document).expect("the document");
        assert!(written.contains(SERVER_NAME), "{written}");
        assert_eq!(
            access_of(&document),
            before,
            "the installation kept who can read it"
        );

        installer.remove(&params).expect("removes");
        let written = std::fs::read_to_string(&document).expect("the document");
        assert!(!written.contains(SERVER_NAME), "{written}");
        assert_eq!(access_of(&document), before, "and so did the removal");
    }

    /// On Windows a configuration moved in from a directory that gives its files more than this
    /// one does records nothing set on it, so it passes the check before the change; the write
    /// compares the copy it made with it, refuses, and leaves the document's bytes and access as
    /// they were. The installation that stopped there is reported as unfinished.
    #[cfg(windows)]
    #[test]
    fn a_configuration_moved_in_from_elsewhere_is_refused_where_it_would_be_replaced() {
        let tree = Tree::create();
        let elsewhere = tree.root.join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("another directory");
        run(
            "icacls.exe",
            &[
                elsewhere.as_os_str(),
                "/grant".as_ref(),
                "*S-1-1-0:(OI)(R)".as_ref(),
            ],
        );
        let made = elsewhere.join("settings.json");
        std::fs::write(&made, r#"{"theme":"dark"}"#).expect("writes the configuration");
        let document = tree.home().join(".claude.json");
        std::fs::rename(&made, &document).expect("moves it in, with what it was given there");
        let bytes = std::fs::read(&document).expect("the document");
        let access = access_of(&document);
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);

        installer
            .check(&params)
            .expect("nothing it records is set on it");
        let refused = installer
            .install(&params)
            .expect_err("refused where the copy would replace it");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("another owner or access-control list")),
            "{refused:?}"
        );
        let refused = write_atomically(&document, b"anything", PRIVATE).expect_err("refuses");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { .. }),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(&document).expect("the document"), bytes);
        assert_eq!(access_of(&document), access);
        assert!(
            !installer.status(&params).expect("reads").installed,
            "the installation did not finish"
        );
    }

    /// On Windows an encrypted configuration is refused before anything is written: who can read
    /// it depends on keys, which a copy written beside it would not carry.
    #[cfg(windows)]
    #[test]
    fn an_encrypted_configuration_is_refused_before_anything_is_written() {
        let tree = Tree::create();
        let document = tree.home().join(".claude.json");
        std::fs::write(&document, "{}").expect("writes the configuration");
        run(
            "cipher.exe",
            &["/e".as_ref(), "/a".as_ref(), document.as_os_str()],
        );
        let before = files_under(&tree.root);
        let refused = tree
            .installer()
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
            .expect_err("refuses");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("encrypted") && detail.ends_with(CONFIGURATION_BY_HAND)),
            "{refused:?}"
        );
        assert_eq!(files_under(&tree.root), before, "nothing was written");
    }

    /// The access-control list a test put on a document, taken off again when this is dropped.
    #[cfg(target_os = "macos")]
    struct Restriction(PathBuf);

    #[cfg(target_os = "macos")]
    impl Drop for Restriction {
        fn drop(&mut self) {
            // An empty list leaves the document with its mode bits alone.
            let _ = exacl::setfacl(&[&self.0], &[], None);
        }
    }

    /// Every Mac gives the home folder, `Library` and `Library/Application Support` one entry from
    /// the system (a deny of delete for everyone), and the store lies under the last two. The
    /// program check reads the mode and the owner of each step, so a program under such folders is
    /// accepted; the server entry's guard reads the home folder's list once the configuration file
    /// exists there, and the system's entry is not one that files made in the folder inherit, so
    /// the hooks are written and the installation reads as finished. Only this platform can set
    /// the entry.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_under_folders_that_carry_the_systems_entry_is_accepted_and_the_hooks_are_written()
    {
        use std::os::unix::fs::PermissionsExt as _;

        let tree = Tree::create();
        let program = tree.make_store("Library/Application Support/.kr-test-store");
        let store_folders = ["Library", "Library/Application Support"];
        for folder in store_folders {
            std::fs::set_permissions(
                tree.home().join(folder),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("sets the mode");
        }
        // The configuration file exists before the installation, so the guard of the server entry
        // reads the list of the home folder it stands in.
        std::fs::write(tree.home().join(".claude.json"), "{}").expect("a configuration");
        // Declared after the tree, so they are dropped first: a folder this account may not delete
        // would keep the tree it is in from ever being removed.
        let entries: Vec<Restriction> = std::iter::once(tree.home().to_path_buf())
            .chain(store_folders.iter().map(|folder| tree.home().join(folder)))
            .map(Restriction)
            .collect();
        for entry in &entries {
            exacl::setfacl(
                &[&entry.0],
                &[exacl::AclEntry::deny_group(
                    "everyone",
                    exacl::Perm::DELETE,
                    None,
                )],
                None,
            )
            .expect("puts the system's entry on the folder");
        }
        let installer = Installer::new(
            tree.home(),
            tree.root.join("state").join("agent-tools"),
            program.display().to_string(),
        );
        assert!(
            installer.hook_program().is_ok(),
            "the program check passes: {:?}",
            installer.hook_program()
        );
        let result = installer.install(&claude_params()).expect("installs");
        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        assert!(
            result
                .manifest
                .operations
                .iter()
                .any(hooks::is_hook_operation),
            "the hook elements are in the record"
        );
        let text = std::fs::read_to_string(settings(&tree)).expect("reads");
        assert_eq!(
            owned(&text).len(),
            hooked_events().len(),
            "every element is written: {text}"
        );
        let status = installer.status(&claude_params()).expect("status");
        assert!(status.installed, "the installation reads as finished");
        assert!(status.drift.is_empty(), "{:?}", status.drift);
    }

    #[test]
    fn a_predicted_record_from_an_earlier_build_becomes_uncertain_rather_than_owned() {
        // The shape that recorded what an installation *meant* to do. Those operations may or may
        // not have happened, so they become evidence of uncertainty instead of ownership.
        let text = serde_json::json!({
            "state": "installing",
            "manifest": manifest_value(),
        })
        .to_string();
        let record = read_record(&text).expect("reads the earlier shape");
        assert!(!record.is_complete());
        assert!(record.manifest.operations.is_empty(), "nothing is owned");
        assert_eq!(record.pending.len(), 1, "everything is uncertain");
    }

    #[test]
    fn a_user_record_an_earlier_build_named_after_a_project_is_still_found() {
        let tree = Tree::create();
        let installer = tree.installer();
        // An ordinary user request: no project directory, which is what the command line sends.
        let params = params(AgentTarget::Codex, InstallScope::User);
        installer.install(&params).expect("installs");
        let modern = installer.record_path(&params);
        // The name an earlier build gave it, after a project directory that request happened to
        // carry. Nothing in an ordinary request can work that name out again.
        let legacy =
            installer
                .records
                .join(format!("{}-user-{}.json", params.agent, hex(&[0xab, 0xcd])));
        std::fs::rename(&modern, &legacy).expect("wears the earlier name");

        let record = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(record.is_complete(), "the claim still counts");
        assert!(
            is_record_name(&legacy.file_name().expect("a name").to_string_lossy()),
            "and a shared document still sees it"
        );

        // A removal is a mutation, so it carries the record onto the name this build gives one.
        installer.remove(&params).expect("removes");
        assert!(!legacy.exists(), "the earlier name is gone");
        assert!(modern.exists());
        let removed = installer
            .recorded(&params)
            .expect("reads")
            .expect("removal");
        assert_eq!(removed.state, InstallationState::Removed);
        assert!(removed.manifest.operations.is_empty() && removed.pending.is_empty());
    }

    #[test]
    fn two_records_from_an_earlier_build_are_reported_rather_than_guessed_between() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::Codex, InstallScope::User);
        std::fs::create_dir_all(&installer.records).expect("a records directory");
        for hash in ["aa", "bb"] {
            std::fs::write(
                installer
                    .records
                    .join(format!("{}-user-{hash}.json", params.agent)),
                "{}",
            )
            .expect("writes");
        }

        let error = installer
            .recorded(&params)
            .expect_err("reports the ambiguity");

        assert!(
            matches!(error, ControllerError::InvalidArgument(ref detail) if detail.contains("move the others")),
            "{error:?}"
        );
    }

    #[test]
    fn a_record_from_a_newer_build_is_refused_rather_than_migrated() {
        let newer = InstallationRecord::VERSION + 1;
        let text = serde_json::json!({
            "version": newer,
            "state": "installed",
            "manifest": manifest_value(),
            "pending": [],
        })
        .to_string();

        let error = read_record(&text).expect_err("refuses");

        assert!(error.contains(&format!("version {newer}")), "{error}");
    }

    #[test]
    fn installation_records_survive_the_addition_of_hooks_and_removal_states() {
        for version in [
            InstallationRecord::BEFORE_HOOKS,
            InstallationRecord::WITH_HOOKS,
            InstallationRecord::VERSION,
        ] {
            let text = serde_json::json!({
                "version": version,
                "state": "installed",
                "manifest": manifest_value(),
                "pending": [],
            })
            .to_string();
            let record = read_record(&text).expect("reads it");
            assert!(
                record.is_complete(),
                "version {version} finished, and still says so"
            );
            assert_eq!(record.version, version.max(InstallationRecord::WITH_HOOKS));
        }
    }

    #[test]
    fn a_journal_from_an_earlier_build_keeps_what_it_confirmed() {
        // The shape before the version field: the same journal, without a version to name it.
        let text = serde_json::json!({
            "state": "installed",
            "manifest": manifest_value(),
            "pending": [],
        })
        .to_string();

        let record = read_record(&text).expect("reads the earlier journal");

        assert!(record.is_complete(), "it finished, and still says so");
        assert_eq!(
            record.manifest.operations.len(),
            1,
            "what it did is its own"
        );
        assert!(record.pending.is_empty());
    }

    #[test]
    fn a_directory_that_was_already_there_is_not_claimed() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        // Somebody else's directory, in the place this installation would have made one.
        let skills = tree.home().join(".claude/skills/kalareach-contact");
        std::fs::create_dir_all(&skills).expect("a directory");
        installer.install(&params).expect("installs");
        let recorded = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record");
        assert!(
            !recorded
                .manifest
                .operations
                .iter()
                .any(|operation| matches!(operation, ChangeOperation::CreateDirectory { .. })),
            "no directory is claimed: {:?}",
            recorded.manifest.operations
        );
        installer.remove(&params).expect("removes");
        assert!(skills.is_dir(), "somebody else's directory is still there");
    }

    #[test]
    fn a_record_from_an_earlier_build_is_read_as_unfinished() {
        // The shape an earlier build of this host wrote: the manifest alone. It says what was
        // written and not whether the installation finished, so it is read as unfinished rather
        // than claimed as complete.
        let manifest = ChangeManifest {
            skill_version: SKILL_VERSION.to_owned(),
            agent: AgentTarget::Codex,
            scope: InstallScope::User,
            root: "/somewhere".to_owned(),
            entry_point: vec!["kr".to_owned()],
            operations: vec![ChangeOperation::CreateDirectory {
                path: "/somewhere".to_owned(),
            }],
        };
        let text = serde_json::to_string(&manifest).expect("encodes");
        let record = read_record(&text).expect("reads the earlier shape");
        assert!(!record.is_complete());
        assert_eq!(record.manifest.operations.len(), 1);
        assert!(record.pending.is_empty());
    }

    #[test]
    fn a_removal_takes_a_directory_after_what_is_inside_it() {
        // Record order is the order things were written, and a repair can append a directory after
        // the files inside it. Undoing in record order would leave the directory behind.
        let operations = vec![
            ChangeOperation::WriteFile {
                path: display(Path::new("/a/b/SKILL.md")),
                digest: digest_of(b""),
                replaced_digest: Nullable::null(),
            },
            ChangeOperation::CreateDirectory {
                path: display(Path::new("/a")),
            },
            ChangeOperation::CreateDirectory {
                path: display(Path::new("/a/b")),
            },
        ];
        let ordered: Vec<&str> = removal_order(&operations)
            .into_iter()
            .map(ChangeOperation::path)
            .collect();
        assert_eq!(ordered, vec!["/a/b/SKILL.md", "/a/b", "/a"]);
    }

    #[test]
    fn a_user_installation_is_recorded_under_its_own_name() {
        let tree = Tree::create();
        let installer = tree.installer();
        // A project directory on a user-scope request changes nothing about where the record goes,
        // so the record keeps a name the reader recognises.
        let named = AgentToolsParams {
            agent: AgentTarget::Codex,
            scope: InstallScope::User,
            project_dir: Nullable::some("/somewhere".to_owned()),
        };
        assert_eq!(
            installer.record_path(&named),
            installer.record_path(&params(AgentTarget::Codex, InstallScope::User))
        );
        assert!(is_record_name(
            &installer
                .record_path(&named)
                .file_name()
                .expect("a name")
                .to_string_lossy()
        ));
    }

    #[test]
    fn an_unreadable_installation_record_stops_a_shared_removal() {
        let tree = Tree::create();
        let installer = tree.installer();
        let project = tree.root.join("project");
        std::fs::create_dir_all(&project).expect("a project");
        let with_project = |agent| AgentToolsParams {
            agent,
            scope: InstallScope::Project,
            project_dir: Nullable::some(display(&project)),
        };
        installer
            .install(&with_project(AgentTarget::ClaudeCode))
            .expect("installs");
        installer
            .install(&with_project(AgentTarget::QoderCli))
            .expect("installs");
        // Somebody's record is now unreadable. It still claims the shared entry, and a removal
        // that treated it as absent would take a server that installation is using.
        std::fs::write(
            installer.record_path(&with_project(AgentTarget::QoderCli)),
            "not a record",
        )
        .expect("writes");
        let error = installer
            .remove(&with_project(AgentTarget::ClaudeCode))
            .expect_err("refuses");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::StorageUnavailable
        );
    }

    #[test]
    fn the_planned_entry_matches_the_entry_that_is_written() {
        // The plan is written before the entry exists, and a removal after an interrupted
        // installation compares that planned digest with what it finds. The two renderings have to
        // agree, for the JSON documents and for the TOML one.
        let tree = Tree::create();
        let installer = tree.installer();
        for agent in AgentTarget::ALL {
            let params = params(*agent, InstallScope::User);
            let layout = installer.layout(&params).expect("a layout");
            let Some(configuration) = layout.configuration.as_ref() else {
                continue;
            };
            let planned = installer.planned_entry_digest(configuration, *agent);
            installer.install(&params).expect("installs");
            let written = installer
                .entry_digest_under(&configuration.path, configuration.format.key())
                .expect("reads")
                .expect("the entry");
            assert_eq!(planned, written, "{agent}'s planned entry is what it wrote");
        }
    }

    /// KR-REQ-23.33: a project-scope change needs its project directory, and a refused one
    /// changes nothing: the home tree and the installation records are as they were.
    #[test]
    fn a_project_scope_installation_needs_the_project_directory() {
        let tree = Tree::create();
        tree.installer()
            .install(&params(AgentTarget::Codex, InstallScope::User))
            .expect("an earlier installation");
        let before = files_under(&tree.root);
        let error = tree
            .installer()
            .install(&params(AgentTarget::ClaudeCode, InstallScope::Project))
            .expect_err("refuses");
        assert_eq!(
            error.to_protocol_error().code,
            kr_protocol::error::ErrorCode::InvalidArgument
        );
        assert_eq!(files_under(&tree.root), before, "a refusal changes no file");
    }

    #[test]
    fn every_agent_has_a_user_layout() {
        let tree = Tree::create();
        let installer = tree.installer();
        for agent in AgentTarget::ALL {
            installer
                .install(&params(*agent, InstallScope::User))
                .unwrap_or_else(|error| panic!("{agent} installs: {error}"));
            let status = installer
                .status(&params(*agent, InstallScope::User))
                .expect("reads");
            assert!(status.installed, "{agent} is installed");
            assert!(status.drift.is_empty(), "{agent} has no drift");
        }
    }

    /// KR-REQ-11.50: a configuration document that names a member twice, at its root and inside
    /// its servers, is refused before anything is written, naming the member and the document,
    /// and the document keeps every byte. Which of the two a reader keeps is the reader's choice,
    /// so a rewrite would keep one of the person's settings and lose the other.
    #[test]
    fn a_document_that_names_a_member_twice_is_refused_before_anything_is_written() {
        let tree = Tree::create();
        let installer = tree.installer();
        let document = tree.home().join(".claude.json");
        let text = "{\"theme\": \"dark\", \"theme\": \"light\", \"mcpServers\": {\"theirs\": \
                    {\"command\": \"a\"}, \"theirs\": {\"command\": \"b\"}}}\n";
        std::fs::write(&document, text).expect("writes");
        let before = files_under(&tree.root);
        let refused = match installer.install(&params(AgentTarget::ClaudeCode, InstallScope::User))
        {
            Ok(_) => panic!(
                "installed, and the document is now {:?}",
                std::fs::read_to_string(&document).expect("reads")
            ),
            Err(refused) => refused,
        };
        let said = refused.to_string();
        assert!(
            said.contains("\"theme\"") && said.contains(&display(&document)),
            "names the member and the document: {said}"
        );
        assert_eq!(
            std::fs::read_to_string(&document).expect("reads"),
            text,
            "the document keeps every byte"
        );
        assert_eq!(files_under(&tree.root), before, "nothing is written");
    }

    /// KR-REQ-11.50: a removal whose document came to name a member twice after the installation
    /// is refused before anything is removed, so the agent is not left with an entry for a skill
    /// that is gone, and the document keeps every byte.
    #[test]
    fn a_removal_is_refused_before_anything_is_removed_when_its_document_names_a_member_twice() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        installer.install(&params).expect("installs");
        let document = tree.home().join(".claude.json");
        let installed = std::fs::read_to_string(&document).expect("reads");
        let repeated = installed.replacen('{', "{\"theme\": \"dark\", \"theme\": \"light\", ", 1);
        std::fs::write(&document, &repeated).expect("writes");
        let before = files_under(&tree.root);
        let refused = installer.remove(&params).expect_err("refuses");
        assert!(
            refused.to_string().contains("\"theme\""),
            "names the member: {refused}"
        );
        assert_eq!(files_under(&tree.root), before, "nothing is removed");
    }

    /// KR-REQ-11.50, the control: a document in the person's own layout, indented with tabs and
    /// its members in their own order, keeps every byte of it through an installation, and is
    /// byte for byte what it was after the removal. Where it had no server container, the one the
    /// installation added stays behind, empty, and nothing else changes.
    #[test]
    fn a_document_in_the_persons_own_layout_survives_an_installation_and_its_removal() {
        for (original, removed) in [
            (
                "{\n\t\"theme\": \"dark\",\n\t\"mcpServers\": {\n\t\t\"theirs\": {\"command\": \
                 \"their-server\"}\n\t},\n\t\"autoUpdates\": false\n}\n",
                None,
            ),
            (
                "{\n\t\"theme\": \"dark\",\n\t\"autoUpdates\": false\n}\n",
                Some(
                    "{\n\t\"theme\": \"dark\",\n\t\"autoUpdates\": false,\n\t\"mcpServers\": {}\n}\n",
                ),
            ),
        ] {
            let tree = Tree::create();
            let installer = tree.installer();
            let params = params(AgentTarget::ClaudeCode, InstallScope::User);
            let document = tree.home().join(".claude.json");
            std::fs::write(&document, original).expect("writes");
            installer.install(&params).expect("installs");
            let installed = std::fs::read_to_string(&document).expect("reads");
            for line in original.lines() {
                assert!(
                    installed.contains(line),
                    "{line:?} is still there: {installed}"
                );
            }
            let written: Value = serde_json::from_str(&installed).expect("json");
            assert_eq!(
                written["mcpServers"]["kalareach"],
                installer.entry_value(Format::JsonCommandArgs, Some(AgentTarget::ClaudeCode))
            );
            installer.remove(&params).expect("removes");
            assert_eq!(
                std::fs::read_to_string(&document).expect("reads"),
                removed.unwrap_or(original),
                "the document is byte for byte what it was, and an added container stays empty"
            );
        }
    }

    /// KR-REQ-11.50: a project's `.mcp.json` two installations share, in either removal order. The
    /// entry goes only with the last of them. A document this host created goes with it when the
    /// installation that created it is the last one removed; otherwise, as with a document that was
    /// somebody's to begin with, the server container stays behind, empty, and the person's own
    /// settings are byte for byte what they were.
    #[test]
    fn a_shared_document_ends_the_same_in_either_removal_order() {
        let with_project = |project: &Path, agent| AgentToolsParams {
            agent,
            scope: InstallScope::Project,
            project_dir: Nullable::some(display(project)),
        };
        for (original, first, last, expected) in [
            (
                Some("{\n  \"theirs\": true\n}\n"),
                AgentTarget::ClaudeCode,
                AgentTarget::QoderCli,
                Some("{\n  \"theirs\": true,\n  \"mcpServers\": {}\n}\n"),
            ),
            (
                Some("{\n  \"theirs\": true\n}\n"),
                AgentTarget::QoderCli,
                AgentTarget::ClaudeCode,
                Some("{\n  \"theirs\": true,\n  \"mcpServers\": {}\n}\n"),
            ),
            (None, AgentTarget::QoderCli, AgentTarget::ClaudeCode, None),
            (
                None,
                AgentTarget::ClaudeCode,
                AgentTarget::QoderCli,
                Some("{\n  \"mcpServers\": {\n  }\n}\n"),
            ),
        ] {
            let tree = Tree::create();
            let installer = tree.installer();
            let project = tree.root.join("project");
            std::fs::create_dir_all(&project).expect("a project");
            let shared = project.join(".mcp.json");
            if let Some(original) = original {
                std::fs::write(&shared, original).expect("writes");
            }
            // Claude Code's installation comes first, so it is the one that creates a document
            // that was not there.
            for agent in [AgentTarget::ClaudeCode, AgentTarget::QoderCli] {
                installer
                    .install(&with_project(&project, agent))
                    .expect("installs");
            }
            installer
                .remove(&with_project(&project, first))
                .expect("removes");
            let kept: Value =
                serde_json::from_str(&std::fs::read_to_string(&shared).expect("the file"))
                    .expect("json");
            assert!(
                kept["mcpServers"].get("kalareach").is_some(),
                "{first} goes first and the entry stays"
            );
            installer
                .remove(&with_project(&project, last))
                .expect("removes");
            assert_eq!(
                std::fs::read_to_string(&shared).ok().as_deref(),
                expected,
                "{first} then {last}"
            );
        }
    }

    /// An entry this host wrote that another build of it would write differently, here because the
    /// command moved, is replaced in its place: the rest of the document keeps every byte, and the
    /// removal still leaves the document as it was before the first installation.
    #[test]
    fn an_entry_this_host_wrote_is_replaced_in_its_place() {
        let tree = Tree::create();
        let params = params(AgentTarget::ClaudeCode, InstallScope::User);
        let document = tree.home().join(".claude.json");
        let original = "{\n\t\"mcpServers\": {\n\t\t\"theirs\": {\"command\": \"their-server\"}\n\t},\n\t\
                        \"theme\": \"dark\"\n}\n";
        std::fs::write(&document, original).expect("writes");
        tree.installer().install(&params).expect("installs");
        let first = std::fs::read_to_string(&document).expect("reads");
        let moved_program = tree.program_outside_a_store("moved");
        let moved = Installer::new(
            tree.home(),
            tree.root.join("state").join("agent-tools"),
            moved_program.clone(),
        );
        // A file the first installation wrote goes missing, so the second one repairs rather than
        // finding everything in place.
        std::fs::remove_file(
            tree.home()
                .join(".claude")
                .join("skills")
                .join(SKILL_NAME)
                .join("TOOLS.md"),
        )
        .expect("removes one file");
        moved.install(&params).expect("repairs");
        let second = std::fs::read_to_string(&document).expect("reads");
        assert_eq!(
            second,
            first.replace(&json_text(&tree.program_text()), &json_text(&moved_program)),
            "only the entry changed"
        );
        moved.remove(&params).expect("removes");
        assert_eq!(
            std::fs::read_to_string(&document).expect("reads"),
            original,
            "the document is byte for byte what it was"
        );
    }

    /// KR-REQ-11.50: on macOS and Linux a configuration document whose group is not the one its
    /// replacement would get is refused before anything is written, naming both, and keeps its
    /// bytes and its group. The control is every other installation here: the person's own
    /// document is replaced as before. A host that gives no second group stands the case down,
    /// with the line that says why; a run that sets `KR_REQUIRE_SECOND_GROUP` fails it instead.
    #[cfg(unix)]
    #[test]
    fn a_configuration_of_another_group_is_refused_before_anything_is_written() {
        use std::os::unix::fs::MetadataExt as _;

        let tree = Tree::create();
        let Some(group) = kr_ipc::testing::second_group::another_group_where_possible(&tree.home())
        else {
            return;
        };
        let document = tree.home().join(".claude.json");
        std::fs::write(&document, "{\"theme\": \"dark\"}\n").expect("writes");
        std::os::unix::fs::chown(&document, None, Some(group))
            .expect("the document is given another group of this user's");
        let group_of = |path: &Path| std::fs::metadata(path).expect("reads").gid();
        let before = files_under(&tree.root);
        match tree
            .installer()
            .install(&params(AgentTarget::ClaudeCode, InstallScope::User))
        {
            Ok(_) => panic!(
                "installed, and the document's group is now {} rather than {group}",
                group_of(&document)
            ),
            Err(refused) => assert!(
                matches!(refused, ControllerError::PermissionDenied { ref detail }
                    if detail.contains(&format!("group {group}"))),
                "{refused:?}"
            ),
        }
        assert_eq!(files_under(&tree.root), before, "nothing is written");
        assert_eq!(group_of(&document), group);
    }

    /// Where each agent's skills and configuration live under a user's home, name by name.
    fn user_layout(agent: AgentTarget) -> (&'static [&'static str], &'static [&'static str]) {
        match agent {
            AgentTarget::Codex => (&[".agents", "skills"], &[".codex", "config.toml"]),
            AgentTarget::ClaudeCode => (&[".claude", "skills"], &[".claude.json"]),
            AgentTarget::Opencode => (
                &[".config", "opencode", "skills"],
                &[".config", "opencode", "opencode.json"],
            ),
            AgentTarget::GeminiCli => (&[".gemini", "skills"], &[".gemini", "settings.json"]),
            AgentTarget::KimiCodeCli => (&[".kimi-code", "skills"], &[".kimi-code", "mcp.json"]),
            AgentTarget::QoderCli => (&[".qoder", "skills"], &[".qoder", "settings.json"]),
        }
    }

    /// KR-REQ-11.50: every path an installation records, reports and prints is spelled with one
    /// separator, the platform's own, whichever agent it is for: the skill root, each file and
    /// directory it wrote, and the configuration document. On macOS and Linux that is the spelling
    /// it always had.
    #[test]
    fn every_path_an_installation_records_is_spelled_with_one_separator() {
        let tree = Tree::create();
        let installer = tree.installer();
        let foreign = if cfg!(windows) { '/' } else { '\\' };
        for agent in AgentTarget::ALL {
            let params = params(*agent, InstallScope::User);
            let installed = installer.install(&params).expect("installs");
            let status = installer.status(&params).expect("reads");
            let (skills, configuration) = user_layout(*agent);
            let mut spelled = vec![installed.manifest.root.clone(), status.root.clone()];
            spelled.extend(
                installed
                    .manifest
                    .operations
                    .iter()
                    .chain(&status.removal)
                    .map(|operation| operation.path().to_owned()),
            );
            spelled.extend(status.files.iter().map(|file| file.path.clone()));
            let removed = installer.remove(&params).expect("removes");
            spelled.extend(
                removed
                    .removed
                    .iter()
                    .map(|operation| operation.path().to_owned()),
            );
            for path in &spelled {
                assert!(
                    !path.contains(foreign),
                    "{agent}: {path} is spelled with one separator"
                );
            }
            let configured = installed
                .manifest
                .operations
                .iter()
                .find_map(|operation| match operation {
                    ChangeOperation::AddConfigurationEntry { path, .. } => Some(path.clone()),
                    _ => None,
                })
                .expect("a configuration entry");
            if cfg!(unix) {
                // The spelling a path joined in one piece has here, which is the one it always had.
                let home = display(&tree.home());
                assert_eq!(
                    installed.manifest.root,
                    format!("{home}/{}/{SKILL_NAME}", skills.join("/")),
                    "{agent}"
                );
                assert_eq!(
                    configured,
                    format!("{home}/{}", configuration.join("/")),
                    "{agent}"
                );
            }
        }
    }

    /// Rewrites the paths in an installation's record the way an earlier build spelled them, which
    /// joined two names at a time: each path under `from` is spelled under `to` instead. On
    /// Windows that puts both separators into one path; elsewhere the two spellings are the same.
    fn spell_record_under(
        installer: &Installer,
        params: &AgentToolsParams,
        from: &Path,
        to: &Path,
    ) {
        fn respell(value: &mut Value, from: &str, to: &str) {
            match value {
                Value::String(text) => {
                    if let Some(rest) = text.strip_prefix(from) {
                        *text = format!("{to}{rest}");
                    }
                }
                Value::Array(items) => items.iter_mut().for_each(|item| respell(item, from, to)),
                Value::Object(members) => members
                    .values_mut()
                    .for_each(|member| respell(member, from, to)),
                _ => {}
            }
        }
        let path = installer.record_path(params);
        let mut record: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("the record"))
                .expect("a record");
        respell(&mut record, &display(from), &display(to));
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&record).expect("a record"),
        )
        .expect("rewrites the record");
    }

    /// A record an earlier build wrote, whose paths join two names at a time, is still this host's:
    /// an installation that repairs it claims what it names rather than refusing it, and records
    /// each path once, and a removal undoes everything it names. Paths are compared as paths.
    #[test]
    fn a_record_an_earlier_build_spelled_is_repaired_and_removed() {
        let tree = Tree::create();
        let installer = tree.installer();
        let params = params(AgentTarget::GeminiCli, InstallScope::User);
        let gemini = tree.home().join(".gemini");
        let skill = gemini.join("skills").join(SKILL_NAME);
        let respelled = |installer: &Installer| {
            spell_record_under(
                installer,
                &params,
                &gemini.join("skills"),
                &tree.home().join(".gemini/skills"),
            );
            spell_record_under(
                installer,
                &params,
                &gemini.join("settings.json"),
                &tree.home().join(".gemini/settings.json"),
            );
        };

        // A repair over the earlier spelling: one file is gone, and the rest are this host's.
        installer.install(&params).expect("installs");
        respelled(&installer);
        std::fs::remove_file(skill.join("TOOLS.md")).expect("removes one file");
        let repaired = installer.install(&params).expect("repairs");
        assert!(repaired.unresolved.is_empty(), "{:?}", repaired.unresolved);
        assert!(skill.join("TOOLS.md").is_file());
        let recorded: Vec<PathBuf> = installer
            .recorded(&params)
            .expect("reads")
            .expect("a record")
            .manifest
            .operations
            .iter()
            .map(|operation| PathBuf::from(operation.path()))
            .collect();
        let mut distinct = recorded.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            recorded.len(),
            "each path once: {recorded:?}"
        );

        // A removal from the earlier spelling.
        respelled(&installer);
        let removed = installer.remove(&params).expect("removes");
        assert!(removed.retained.is_empty(), "{:?}", removed.retained);
        assert!(!skill.exists(), "the skill is removed");
        assert!(
            !gemini.join("settings.json").exists(),
            "the document this host created is removed with its entry"
        );
    }
}
