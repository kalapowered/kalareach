//! The change-set service of one environment.
//!
//! It owns the versions, their content, their materialisations and the applies. What it does
//! **not** own is anything to do with Git or with a repository's identity: that is the project
//! service's, and every repository this service reads is opened through
//! [`kr_project::OpenedRepository`] under [`kr_project::ProjectService::profile`], inside the
//! execution boundary that profile carries.
//!
//! ```text
//! changeset.capture ─▶ an immutable version ─▶ pinned against its workspace
//!         │                     │
//!         │                     ├─▶ changeset.materialize ─▶ a private directory
//!         │                     │            │
//!         │                     │            └─▶ a result: the version, or a derived
//!         │                     │                 version, or an indeterminate source
//!         │                     │
//!         └─▶ diff.read         └─▶ diff.apply / diff.revert ─▶ one of five outcomes
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use kr_ipc::paths::EnvironmentPaths;
use kr_project::store::RetainedRow;
use kr_project::{OpenedRepository, ProjectService};
use kr_protocol::changeset::{
    CaptureCount, CapturedPath, ChangeSetVersionRecord, ChangeSetVersionSummary, EvidenceKind,
    EvidenceReference, Exclusion, MAX_CHANGESET_ENTRIES, Provenance, SourceConsistency,
    TreeSummary, VersionRef,
};
use kr_protocol::ids::{
    ChangeSetId, ChangeSetVersion, EnvironmentId, GrantId, ProjectRepositoryId, SessionId,
    WorkspaceId,
};
use kr_protocol::project::{
    FilesystemIdentity, IsolationMechanism, RetainedKind, WorkspaceReadParams, WorkspaceSummary,
};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};
use kr_transfer::{AuthorisedDirectory, RelativeName};

use crate::capture::{CaptureRequest, capture};
use crate::error::{ChangeSetError, Result};
use crate::objects::ObjectStore;
use crate::store::{
    CHANGESETS_DIRECTORY, ChangeSetRow, EvidenceRow, STORE_FILE_NAME, Store, VersionRow,
};
use crate::version::{Manifest, Subject, identity_digest};

/// The directory, under this service's own root, that materialisations live in.
pub const MATERIALISATIONS_DIRECTORY: &str = "materialisations";

/// The directory, under this service's own root, that an apply stages validated content in.
pub const STAGING_DIRECTORY: &str = "staging";

/// The bounds a stored record is decoded under.
///
/// A manifest is not a control frame: it holds one entry per path of a captured tree, and a
/// working tree with a hundred thousand files is an ordinary working tree. The wire's own bounds
/// still apply to what a caller receives, which is the bounded record rather than the manifest.
pub fn stored_limits() -> kr_cbor::Limits {
    kr_cbor::Limits {
        max_message_len: 1 << 30,
        max_depth: 32,
        max_items: 64 << 20,
        max_collection_len: 8 << 20,
        max_bytes_len: 1 << 20,
        max_text_len: 1 << 20,
    }
}

/// What one workspace resolves to: where its tree is, and whether it shares its project's
/// repository.
#[derive(Clone, Debug)]
pub struct ResolvedWorkspace {
    /// The workspace, as the project service holds it.
    pub summary: WorkspaceSummary,
    /// The repository it is a working copy of.
    pub project_repository_id: ProjectRepositoryId,
    /// The path its working tree is at.
    pub path: PathBuf,
    /// Whether the workspace's Git directory is the project's.
    ///
    /// False for an independent clone, which is its own repository: requiring the project's Git
    /// directory there would refuse a workspace this host created itself.
    pub shares_repository: bool,
}

/// Who a request is performed for: the owner, who reaches a workspace by its recorded path, or a
/// caller bounded by one grant, who reaches it only through a location the owner authorised for
/// that grant, with every Git invocation of the request bounded to what that location reaches.
pub type Caller = Option<GrantId>;

/// What one capture is asked for.
#[derive(Clone)]
pub struct CaptureOrder<'a> {
    /// The workspace to capture.
    pub workspace_id: WorkspaceId,
    /// The change set to append a version to, or nothing to start a new one.
    pub change_set_id: Option<ChangeSetId>,
    /// The label a new change set is given.
    pub label: &'a str,
    /// What the capture reads.
    pub request: CaptureRequest<'a>,
    /// Pin the version against the workspace.
    pub pin: bool,
    /// Where it came from.
    pub provenance: Provenance,
    /// The authority this capture arrived under, asked again inside the transactions that record
    /// it.
    ///
    /// A capture reads a whole working tree between the claim and the version it writes, and
    /// authority can run out inside that read. A request with none is one nothing arbitrates,
    /// which is what a direct in-process caller and every test are.
    pub admitted: Option<&'a dyn crate::store::StillAdmitted>,
    /// Who the capture is performed for.
    pub caller: Caller,
}

impl std::fmt::Debug for CaptureOrder<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CaptureOrder")
            .field("workspace_id", &self.workspace_id)
            .field("change_set_id", &self.change_set_id)
            .field("label", &self.label)
            .field("request", &self.request)
            .field("pin", &self.pin)
            .field("caller", &self.caller)
            .field("provenance", &self.provenance)
            .field("admitted", &self.admitted.is_some())
            .finish()
    }
}

/// What one recovery resolved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// How many applies an earlier daemon left undecided and this one settled.
    pub applies_settled: u64,
    /// How many decided applies an earlier daemon left without an answer to their action.
    pub actions_settled: u64,
    /// How many staged temporaries this host took away because the journal proved they were its
    /// own.
    pub staged_removed: u64,
    /// How many names an interrupted apply recorded for staging keep their record: a name holding
    /// something this host cannot prove it made, or one it could not look at, where it removed
    /// nothing; and a name this host could not show is durably clear.
    pub staged_left: u64,
}

/// The newest version one change set holds, and the session it was recorded for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionHead {
    /// The change set.
    pub change_set_id: ChangeSetId,
    /// Its newest version.
    pub version: ChangeSetVersion,
    /// When that version was recorded.
    pub captured_at_ms: TimestampMs,
    /// The session it was recorded for, when it was recorded for one.
    pub session_id: Option<SessionId>,
}

/// What the host asked to be told each time a version is recorded.
#[derive(Default)]
struct VersionHook(OnceLock<Box<dyn Fn() + Send + Sync>>);

impl std::fmt::Debug for VersionHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VersionHook")
            .field("set", &self.0.get().is_some())
            .finish()
    }
}

/// What a record carries that needs neither the number nor the date of its version.
///
/// Collected before the transaction that gives a version both, so that the transaction itself only
/// cuts the changes to the entries a record holds, writes the fixed fields and encodes.
struct Gathered {
    /// Every change of the manifest, before the cut to the entries a record holds.
    changes: Vec<CapturedPath>,
    /// What the whole tree held.
    summary: TreeSummary,
    /// How many paths of each class the tree held.
    counts: Vec<CaptureCount>,
}

impl Gathered {
    fn of(manifest: &Manifest) -> Self {
        Self {
            changes: manifest.changes().into_iter().cloned().collect(),
            summary: manifest.summary(),
            counts: manifest.counts(),
        }
    }
}

/// What a test sets to act where a version is dated, numbered and stored.
///
/// Compiled with the fault-injection feature; nothing in the service sets it.
#[cfg(feature = "fault-injection")]
#[derive(Default)]
struct AllocationSeams {
    /// The moments versions are dated by, in place of the wall clock.
    clock: Option<Arc<dyn Fn() -> TimestampMs + Send + Sync>>,
    /// Runs where a capture or a derive is about to take its number and its date.
    parked: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Makes the next record this service encodes fail.
    record_fault: bool,
}

#[cfg(feature = "fault-injection")]
impl std::fmt::Debug for AllocationSeams {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AllocationSeams")
            .field("clock", &self.clock.is_some())
            .field("parked", &self.parked.is_some())
            .field("record_fault", &self.record_fault)
            .finish()
    }
}

/// The change-set service of one environment.
#[derive(Debug)]
pub struct ChangeSetService {
    environment_id: EnvironmentId,
    project: Arc<ProjectService>,
    store: Mutex<Store>,
    objects: ObjectStore,
    root: AuthorisedDirectory,
    version_hook: VersionHook,
    /// Runs immediately after one apply has written this many paths, so a test can stop an apply
    /// where a crash would stop it. Nothing in production sets it.
    #[cfg(feature = "fault-injection")]
    fault: Mutex<Option<crate::apply::Fault>>,
    /// What a test sets to act where a version is dated, numbered and stored. Nothing in
    /// production sets it.
    #[cfg(feature = "fault-injection")]
    allocation: Mutex<AllocationSeams>,
}

impl ChangeSetService {
    /// Opens the service for an environment, creating its store and directories on first use.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StorageUnavailable`] or [`ChangeSetError::StoreUnavailable`] when
    /// either cannot be prepared.
    pub fn open(paths: &EnvironmentPaths, project: Arc<ProjectService>) -> Result<Self> {
        let environment_id = paths.environment_id();
        let root_path = Self::root_of(paths);
        kr_ipc::paths::create_private_tree(paths.state_root(), &root_path)
            .map_err(ChangeSetError::storage)?;
        let root = AuthorisedDirectory::open_root(environment_id, &root_path)?;
        let objects = ObjectStore::open(&root, environment_id)?;
        for name in [MATERIALISATIONS_DIRECTORY, STAGING_DIRECTORY] {
            root.create_subdirectory(&RelativeName::parse(name)?)?;
        }
        let store = Store::open(root_path.join(STORE_FILE_NAME), environment_id)?;
        Ok(Self {
            environment_id,
            project,
            store: Mutex::new(store),
            objects,
            root,
            version_hook: VersionHook::default(),
            #[cfg(feature = "fault-injection")]
            fault: Mutex::new(None),
            #[cfg(feature = "fault-injection")]
            allocation: Mutex::new(AllocationSeams::default()),
        })
    }

    /// Returns the directory, under the environment's state directory, that this service owns.
    #[must_use]
    pub fn root_of(paths: &EnvironmentPaths) -> PathBuf {
        paths.state_dir().join(CHANGESETS_DIRECTORY)
    }

    /// Whether this environment's change-set store holds a record of the actor's action, read
    /// through a connection of its own that waits for nothing the service is doing.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the store cannot be read.
    pub fn holds_action(
        paths: &EnvironmentPaths,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::scalars::Uuid,
    ) -> Result<bool> {
        crate::store::Store::holds_action(
            &Self::root_of(paths).join(STORE_FILE_NAME),
            actor_id,
            action_id,
        )
    }

    /// Returns the environment this service owns.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Has `hook` run each time a version has been recorded, for a capture and for a version this
    /// service derives, and once for a version whose pin then failed.
    ///
    /// It runs on the thread that recorded the version, after the store's transaction committed and
    /// its lock was let go of, so it must not wait for anything. Only the first hook set is kept.
    pub fn on_version_recorded(&self, hook: impl Fn() + Send + Sync + 'static) {
        let _ = self.version_hook.0.set(Box::new(hook));
    }

    fn version_recorded(&self) {
        if let Some(hook) = self.version_hook.0.get() {
            hook();
        }
    }

    /// Returns the newest version of each change set whose newest version is above what `seen`
    /// holds for it, with the session that version was recorded for.
    ///
    /// Only the newest record of such a change set is decoded and no manifest is read, so asking
    /// again after nothing was recorded costs one pass over the version numbers. A change set whose
    /// newest version was deleted answers with the newest it still holds, and a version deleted
    /// between the two reads is left for the next call.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the store cannot be read.
    pub fn newest_versions_after(
        &self,
        seen: &BTreeMap<ChangeSetId, ChangeSetVersion>,
    ) -> Result<Vec<VersionHead>> {
        let records = {
            let store = self.locked()?;
            let mut records = Vec::new();
            for (change_set_id, version) in store.newest_versions()? {
                if seen
                    .get(&change_set_id)
                    .is_some_and(|held| *held >= version)
                {
                    continue;
                }
                if let Some((record, captured_at_ms)) =
                    store.version_record(change_set_id, version)?
                {
                    records.push((change_set_id, version, captured_at_ms, record));
                }
            }
            records
        };
        Ok(records
            .into_iter()
            .map(
                |(change_set_id, version, captured_at_ms, record)| VersionHead {
                    change_set_id,
                    version,
                    captured_at_ms,
                    // A record that does not decode names no session, so one damaged version leaves
                    // every other change set's review work alone.
                    session_id: decode_stored::<ChangeSetVersionRecord>(&record)
                        .ok()
                        .and_then(|record| record.provenance.session_id.0),
                },
            )
            .collect())
    }

    /// Returns the project service every repository read goes through.
    #[must_use]
    pub const fn project(&self) -> &Arc<ProjectService> {
        &self.project
    }

    /// Returns the content-addressed store.
    #[must_use]
    pub const fn objects(&self) -> &ObjectStore {
        &self.objects
    }

    /// Returns this service's own directory handle.
    #[must_use]
    pub const fn root(&self) -> &AuthorisedDirectory {
        &self.root
    }

    /// Runs something after one apply has written a given number of paths.
    ///
    /// Compiled with the fault-injection feature, so a test can stop an apply exactly where a
    /// crash would stop it and then prove what the journal says about it. Nothing in the service
    /// sets it.
    #[cfg(feature = "fault-injection")]
    pub fn inject(&self, fault: Option<crate::apply::Fault>) {
        if let Ok(mut held) = self.fault.lock() {
            *held = fault;
        }
    }

    #[cfg(feature = "fault-injection")]
    pub(crate) fn fault(&self) -> Option<crate::apply::Fault> {
        self.fault.lock().ok().and_then(|held| held.clone())
    }

    /// Dates versions by a clock of the test's own, or by the wall clock again.
    ///
    /// Compiled with the fault-injection feature, so a test can step the clock back and forward
    /// between the moments two captures read it. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn inject_clock(&self, clock: Option<Arc<dyn Fn() -> TimestampMs + Send + Sync>>) {
        if let Ok(mut store) = self.store.lock() {
            store.set_clock(clock.clone());
        }
        if let Ok(mut seams) = self.allocation.lock() {
            seams.clock = clock;
        }
    }

    /// Runs something where a capture or a derive is about to take its number and its date.
    ///
    /// Compiled with the fault-injection feature, so a test can hold one call there while others
    /// run to their end. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn inject_park(&self, park: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Ok(mut seams) = self.allocation.lock() {
            seams.parked = park;
        }
    }

    /// Makes the next record this service encodes fail, once.
    ///
    /// Compiled with the fault-injection feature, so a test can fail a capture or a derive after
    /// its number is taken. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn fail_next_record(&self) {
        if let Ok(mut seams) = self.allocation.lock() {
            seams.record_fault = true;
        }
    }

    /// Returns the next version number one change set hands out, or nothing when there is no
    /// such change set.
    ///
    /// Compiled with the fault-injection feature, so a test can read the counter itself.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    #[cfg(feature = "fault-injection")]
    pub fn counter(&self, change_set_id: ChangeSetId) -> Result<Option<u64>> {
        self.locked()?.next_version(change_set_id)
    }

    /// Counts what the store's lists of retained versions and their dates do, or stops counting.
    ///
    /// Compiled with the fault-injection feature, so a test can tell a list that was kept in step
    /// from one that was built again. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn inject_probe(&self, probe: Option<Arc<crate::store::DatesProbe>>) {
        if let Ok(mut store) = self.store.lock() {
            store.set_probe(probe);
        }
    }

    /// Runs something after a change set's dates are current and before the transaction that
    /// stores its next version opens.
    ///
    /// Compiled with the fault-injection feature, so a test can write through another connection
    /// at the one moment the dates can be moved under a call. Nothing in the service sets it.
    #[cfg(feature = "fault-injection")]
    pub fn inject_between(&self, between: Option<Box<dyn FnMut() + Send>>) {
        if let Ok(mut store) = self.store.lock() {
            store.set_between(between);
        }
    }

    /// Returns the dates the store holds for one change set, when it holds them.
    ///
    /// Compiled with the fault-injection feature, so a test can compare them with the rows.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the store was left poisoned.
    #[cfg(feature = "fault-injection")]
    pub fn dates_snapshot(
        &self,
        change_set_id: ChangeSetId,
    ) -> Result<Option<crate::store::DatesSnapshot>> {
        Ok(self.locked()?.dates_snapshot(change_set_id))
    }

    /// Reads the clock a version is dated by.
    fn now(&self) -> TimestampMs {
        #[cfg(feature = "fault-injection")]
        {
            let clock = self
                .allocation
                .lock()
                .ok()
                .and_then(|seams| seams.clock.clone());
            if let Some(clock) = clock {
                return clock();
            }
        }
        kr_ipc::now_ms()
    }

    /// Where a capture or a derive is about to take its number and its date.
    fn park(&self) {
        #[cfg(feature = "fault-injection")]
        {
            let park = self
                .allocation
                .lock()
                .ok()
                .and_then(|seams| seams.parked.clone());
            if let Some(park) = park {
                park();
            }
        }
    }

    /// Encodes the record of a version this service is about to store.
    fn encode_record(&self, record: &ChangeSetVersionRecord) -> Result<Vec<u8>> {
        #[cfg(feature = "fault-injection")]
        {
            let failing = self
                .allocation
                .lock()
                .is_ok_and(|mut seams| std::mem::take(&mut seams.record_fault));
            if failing {
                return Err(ChangeSetError::StoreUnavailable {
                    detail: "the record of this version could not be encoded".into(),
                });
            }
        }
        encode_stored(record)
    }

    pub(crate) fn locked(&self) -> Result<MutexGuard<'_, Store>> {
        self.store
            .lock()
            .map_err(|_| ChangeSetError::StoreUnavailable {
                detail: "the change-set store was left poisoned by an earlier failure".into(),
            })
    }

    // ----- resolving a workspace ---------------------------------------------------------------

    /// Returns where one workspace's tree is and which objects its record named.
    ///
    /// # Errors
    ///
    /// Returns whatever the project service returns for an unknown workspace, and
    /// [`ChangeSetError::WrongState`] when the workspace has no working tree this host can prove
    /// it made.
    pub fn resolve(&self, workspace_id: WorkspaceId) -> Result<ResolvedWorkspace> {
        let read = self
            .project
            .workspace_read(&WorkspaceReadParams { workspace_id })?;
        let summary = read.workspace;
        let Nullable(Some(_)) = summary.filesystem_identity else {
            return Err(ChangeSetError::WrongState {
                detail: "this workspace has no working tree this host recorded an identity for, \
                         so there is nothing to capture from"
                    .into(),
            });
        };
        // An independent clone is its own repository, so its Git directory is not the project's
        // and requiring it to be would refuse a workspace this host itself created. A shared tree
        // and a linked worktree do share the project's Git directory, and there the identity is
        // checked as well as the tree's.
        let shares_repository = summary.isolation.0 != Some(IsolationMechanism::IndependentClone);
        Ok(ResolvedWorkspace {
            project_repository_id: summary.project_repository_id,
            path: PathBuf::from(&summary.display_path),
            shares_repository,
            summary,
        })
    }

    /// Refuses a write for a caller bounded by a grant to a workspace that is the repository's own
    /// tree.
    ///
    /// Such a caller reaches that tree only through the source location its repository is bound
    /// to, which the owner authorised for reading. A write is not something that location lends.
    ///
    /// # Errors
    ///
    /// Returns [`kr_project::ProjectError::PermissionDenied`] for that workspace and caller.
    pub fn require_a_tree_the_caller_may_write(
        resolved: &ResolvedWorkspace,
        caller: Caller,
    ) -> Result<()> {
        if let Some(grant) = caller
            && matches!(
                resolved.summary.kind,
                kr_protocol::project::WorkspaceKind::SharedExisting
            )
        {
            return Err(kr_project::ProjectError::PermissionDenied {
                detail: format!(
                    "workspace {} is the repository's own tree, which a caller bounded by grant \
                     {grant} reaches through the source location for reading and does not write",
                    resolved.summary.workspace_id
                )
                .into(),
            }
            .into());
        }
        Ok(())
    }

    /// Opens one workspace's repository under the project service's profile, and writes nothing.
    ///
    /// This is the open of everything that reads, and of a preflight: a preflight that stops at a
    /// conflict leaves this host's journals, the project service's records of the workspace
    /// included, as they were. What the open decides about those records waits for the next open
    /// that writes ([`Self::open_repository_recording`]).
    ///
    /// # Errors
    ///
    /// Returns whatever the project service returns, including `SOURCE_CHANGED` when the objects
    /// at the recorded path are not the ones the record named.
    pub fn open_repository(
        &self,
        resolved: &ResolvedWorkspace,
        caller: Caller,
    ) -> Result<OpenedRepository> {
        // The workspace's tree, and the project's Git directory where the workspace shares it, are
        // held to what the project service recorded, by the rule every recorded directory is
        // decided by.
        let workspace_id = resolved.summary.workspace_id;
        let opened = match caller {
            None => self.project.open_workspace_repository(workspace_id)?,
            Some(grant) => self
                .project
                .open_workspace_repository_for(workspace_id, grant)?,
        };
        self.require_first_repository_of(resolved, opened)
    }

    /// Opens one workspace's repository like [`Self::open_repository`], and has the project
    /// service write what the open decides about its records: for a caller that is writing anyway.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::open_repository`] returns, and whatever the write returns.
    pub fn open_repository_recording(
        &self,
        resolved: &ResolvedWorkspace,
        caller: Caller,
    ) -> Result<OpenedRepository> {
        let workspace_id = resolved.summary.workspace_id;
        let opened = match caller {
            None => self
                .project
                .open_workspace_repository_recording(workspace_id)?,
            Some(grant) => self
                .project
                .open_workspace_repository_recording_for(workspace_id, grant)?,
        };
        self.require_first_repository_of(resolved, opened)
    }

    /// Opens one workspace's repository where it was made, for the recovery that runs before the
    /// daemon serves anything, and has the project service write what the open decides about its
    /// records.
    ///
    /// The owner's own work is reached by its recorded path, as the owner always has. A
    /// workspace made through a location the owner authorised for a device's grant is not opened:
    /// a recovery runs when no request is running and no location is held, so it has no
    /// authority to start Git in that tree, and its leftovers are reported rather than looked at.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::open_repository_recording`] returns, and the project service's
    /// refusal for a workspace made through a device's location.
    pub fn open_repository_where_made(
        &self,
        resolved: &ResolvedWorkspace,
    ) -> Result<OpenedRepository> {
        let opened = self
            .project
            .open_workspace_repository_recording_where_made(resolved.summary.workspace_id)?;
        self.require_first_repository_of(resolved, opened)
    }

    /// Requires what an independent clone's repository must be besides the one the project service
    /// recorded, and returns the repository.
    fn require_first_repository_of(
        &self,
        resolved: &ResolvedWorkspace,
        opened: OpenedRepository,
    ) -> Result<OpenedRepository> {
        // An independent clone is its own repository, and the project service holds the clone's
        // own Git directory to the record it made of it, so the repository it opened is the one
        // that was recorded. Two things are required of it as well. The first is what makes it
        // an independent clone: its repository is **inside its own working tree**. A `.git`
        // file rewritten to point at somebody else's repository fails that, and so does a
        // working tree whose repository is elsewhere.
        if !resolved.shares_repository {
            if !opened.git_dir_path().starts_with(opened.top_level()) {
                return Err(kr_project::ProjectError::IdentityChanged {
                    detail: "this workspace is an independent clone, and the tree at its \
                             recorded path belongs to a repository outside it"
                        .into(),
                }
                .into());
            }
            // The second is that it is still the repository this host read the first time. A
            // repository inside the working tree satisfies the containment rule whatever its
            // name, so a second one put there under another name would pass it. What this
            // host itself found is therefore kept, and every later read is against that.
            // **Nothing is recorded here**: opening a repository is the first thing a
            // read-only preflight does, and a preflight writes nothing at all. The first
            // observation is written by the capture that follows, through
            // [`Self::remember_repository`].
            if let Some(first) = self
                .locked()?
                .clone_repository(resolved.summary.workspace_id)?
            {
                Self::require_first_repository(&opened, first)?;
            }
        }
        Ok(opened)
    }

    /// Refuses when the repository behind an independent clone is not the one this host first
    /// found there, and says what the record is to become when it is.
    fn require_first_repository(
        opened: &OpenedRepository,
        first: kr_transfer::RecordedIdentity,
    ) -> Result<kr_transfer::Settled> {
        opened.require_git_dir(first).map_err(|refusal| {
            kr_project::ProjectError::IdentityChanged {
                detail: format!(
                    "this workspace is an independent clone, and the repository at its recorded \
                     path is not the one this host first found there: {refusal}"
                )
                .into(),
            }
            .into()
        })
    }

    /// Records what repository this host found behind one independent clone, the first time.
    ///
    /// Only a caller that is already writing calls this. The project service records an
    /// independent clone's own Git directory when it makes the clone, and takes the one it finds
    /// the first time an open that writes (a capture, a removal's measurement, a recovery) meets a
    /// clone made before that; this record is what the first capture found, which still refuses a
    /// repository substituted before the project service took its own. A record that is the same
    /// repository under another device number, or that was made before filesystems were recorded,
    /// takes what the repository is now. A shared workspace needs none of it: the project
    /// service's own record is what that one is compared with.
    ///
    /// # Errors
    ///
    /// Returns whatever the store returns for the write.
    fn remember_repository(
        &self,
        resolved: &ResolvedWorkspace,
        repository: &OpenedRepository,
        admitted: Option<&dyn crate::store::StillAdmitted>,
    ) -> Result<()> {
        if resolved.shares_repository {
            return Ok(());
        }
        let now = repository.recorded()?.git_dir;
        let first = self
            .locked()?
            .clone_repository(resolved.summary.workspace_id)?;
        let revised = match first {
            Some(first) => Self::require_first_repository(repository, first)?
                .revision()
                .map(|(was, _)| was),
            None => None,
        };
        self.locked()?.record_clone_repository(
            resolved.summary.workspace_id,
            now,
            revised,
            kr_ipc::now_ms(),
            admitted,
        )
    }

    /// Returns true when nothing this host knows of holds one workspace.
    ///
    /// The project service records every session and every automation run bound to a workspace.
    /// This is a reading at one instant and decides no consistency class: what makes a capture a
    /// quiesced capture is a reservation that held the workspace across the whole read.
    ///
    /// # Errors
    ///
    /// Returns whatever the project service returns for the read.
    pub fn nothing_holds(&self, workspace_id: WorkspaceId) -> Result<bool> {
        let read = self
            .project
            .workspace_read(&WorkspaceReadParams { workspace_id })?;
        Ok(read.workspace.bound_sessions.is_empty() && read.workspace.bound_runs.is_empty())
    }

    // ----- capture ------------------------------------------------------------------------------

    /// Captures one immutable version of one workspace.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::SourceChanged`] when the source kept changing past the bound, and
    /// whatever the project service or the store returns.
    pub fn capture(&self, order: &CaptureOrder<'_>) -> Result<(ChangeSetVersionRecord, bool)> {
        // A reservation is only worth anything over the workspace this capture is about to read.
        // The repository below is resolved from the order's workspace, so a request that asks for
        // a different one to be held still is refused rather than served a grant that covers
        // nothing of it.
        if let Some(quiescence) = order.request.quiescence
            && quiescence.workspace_id != order.workspace_id
        {
            return Err(ChangeSetError::InvalidArgument(
                "this capture would read one workspace and reserve another, so the reservation \
                 would hold nothing of it still"
                    .into(),
            ));
        }
        let resolved = self.resolve(order.workspace_id)?;
        let repository = self.open_repository_recording(&resolved, order.caller)?;
        // A capture writes, so this is where the first observation of an independent clone's own
        // repository is fixed. Every later open is compared against it.
        self.remember_repository(&resolved, &repository, order.admitted)?;
        let workspace_id = order.workspace_id;
        let quiet = || self.nothing_holds(workspace_id);
        let captured = capture(
            self.project.profile(),
            &repository,
            &self.objects,
            &order.request,
            &quiet,
        )?;
        let now = self.now();
        self.park();
        let (change_set_id, label) = {
            let mut store = self.locked()?;
            match order.change_set_id {
                Some(existing) => {
                    let row = store.change_set(existing)?.ok_or_else(|| {
                        ChangeSetError::UnknownVersion {
                            detail: format!("no change set {existing}").into(),
                        }
                    })?;
                    if row.workspace_id != order.workspace_id {
                        return Err(ChangeSetError::InvalidArgument(
                            "this change set was captured from another workspace, and a version \
                             of it is a version of that work rather than of this one"
                                .into(),
                        ));
                    }
                    (existing, row.label)
                }
                None => {
                    let fresh = ChangeSetId::new(kr_ipc::new_uuid());
                    store.insert_change_set(
                        &ChangeSetRow {
                            change_set_id: fresh,
                            environment_id: self.environment_id,
                            project_repository_id: resolved.project_repository_id,
                            workspace_id: order.workspace_id,
                            label: order.label.to_owned(),
                            created_at_ms: now,
                        },
                        order.admitted,
                    )?;
                    (fresh, order.label.to_owned())
                }
            }
        };
        // Both identities come from the repository this capture actually read, which for an
        // independent clone is the clone's own Git directory rather than the project's.
        let opened = repository.identity();
        let repository_identity = kr_project::identity::wire_identity(opened.git_dir);
        let worktree_identity = kr_project::identity::wire_identity(opened.work_tree);
        // Two different facts, recorded apart: what the caller said about its own work, and
        // whether a reservation actually held this workspace still for the read. Only the second
        // decides the class, and a reader is owed both.
        let quiescence_held = captured.consistency == SourceConsistency::QuiescedCapture;
        let policy = kr_protocol::changeset::CapturePolicy {
            inclusion: *order.request.policy,
            grant: crate::grant::recorded(order.request.grant),
            quiescence_declared: order.request.quiescence_declared,
            quiescence_held,
            required_consistency: Nullable(order.request.required_consistency),
        };
        let mut included = policy.grant.included_paths.clone();
        included.sort();
        let mut excluded = policy.grant.excluded_paths.clone();
        excluded.sort();
        let digest = identity_digest(
            &Subject {
                environment_id: self.environment_id,
                project_repository_id: resolved.project_repository_id,
                workspace_id: order.workspace_id,
                repository_identity,
                worktree_identity,
                base_revision: &captured.base_revision,
                consistency: captured.consistency,
                policy: order.request.policy,
                included_paths: &included,
                excluded_paths: &excluded,
                quiescence_declared: order.request.quiescence_declared,
                quiescence_held,
            },
            &captured.manifest,
        );
        // What needs neither the number nor the date is made before the transaction that gives the
        // version both: the manifest's encoding and every change the record is then cut from.
        let mut manifest_bytes = Some(encode_stored(&captured.manifest)?);
        let gathered = Gathered::of(&captured.manifest);
        let derived_from = order
            .provenance
            .derived_from
            .0
            .map(|reference| reference.version);
        let mut stored = None;
        let version = self.locked()?.insert_next_version(
            change_set_id,
            &captured.objects,
            order.admitted,
            |version, captured_at_ms| {
                let record = self.build_record(
                    change_set_id,
                    version,
                    digest,
                    &label,
                    &resolved,
                    repository_identity,
                    worktree_identity,
                    &captured,
                    &gathered,
                    policy.clone(),
                    order.provenance.clone(),
                    captured_at_ms,
                );
                let row = VersionRow {
                    change_set_id,
                    version,
                    content_digest: digest,
                    consistency: captured.consistency,
                    base_revision: captured.base_revision.clone(),
                    derived_from,
                    record: self.encode_record(&record)?,
                    manifest: take_manifest(&mut manifest_bytes)?,
                    captured_at_ms,
                };
                stored = Some(record);
                Ok(row)
            },
        )?;
        let record = stored.ok_or_else(|| ChangeSetError::StoreUnavailable {
            detail: "the record of the version just stored was not built".into(),
        })?;
        self.version_recorded();
        let mut pinned = false;
        if order.pin {
            // The pin goes through the project service, so a workspace removal accounts for it
            // exactly as it accounts for dirty content and review evidence. It is the one write
            // of a capture whose transaction is not this store's, so the authority this capture
            // carries cannot be asked inside it; it follows a version that is already committed,
            // and a version left unpinned by a late refusal would be a worse half-effect than the
            // pin. The project store's own half of the admission rule is its service's.
            self.project.retain(
                order.workspace_id,
                &RetainedRow {
                    kind: RetainedKind::PinnedChangeSet,
                    detail: format!(
                        "change set {change_set_id} version {} is pinned against this workspace",
                        version.get()
                    ),
                    change_set_id: Some(change_set_id),
                },
            )?;
            pinned = true;
        }
        Ok((record, pinned))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_record(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
        digest: kr_protocol::scalars::Digest256,
        label: &str,
        resolved: &ResolvedWorkspace,
        repository_identity: FilesystemIdentity,
        worktree_identity: FilesystemIdentity,
        captured: &crate::capture::Captured,
        gathered: &Gathered,
        policy: kr_protocol::changeset::CapturePolicy,
        provenance: Provenance,
        captured_at_ms: TimestampMs,
    ) -> ChangeSetVersionRecord {
        let omitted_changes = gathered.changes.len().saturating_sub(MAX_CHANGESET_ENTRIES);
        let omitted_exclusions = captured
            .manifest
            .exclusions
            .len()
            .saturating_sub(MAX_CHANGESET_ENTRIES);
        ChangeSetVersionRecord {
            change_set_id,
            version,
            content_digest: digest,
            label: label.to_owned(),
            environment_id: self.environment_id,
            project_repository_id: resolved.project_repository_id,
            workspace_id: resolved.summary.workspace_id,
            repository_identity,
            worktree_identity,
            base_revision: captured.base_revision.clone(),
            base_reference: Nullable(captured.base_reference.clone()),
            consistency: captured.consistency,
            consistency_detail: captured.consistency_detail.clone(),
            policy,
            provenance,
            summary: gathered.summary,
            counts: gathered.counts.clone(),
            changes: gathered
                .changes
                .iter()
                .take(MAX_CHANGESET_ENTRIES)
                .cloned()
                .collect(),
            omitted_changes: U64::new(omitted_changes as u64),
            exclusions: captured
                .manifest
                .exclusions
                .iter()
                .take(MAX_CHANGESET_ENTRIES)
                .cloned()
                .collect::<Vec<Exclusion>>(),
            omitted_exclusions: U64::new(omitted_exclusions as u64),
            limitations: crate::version::limitations(),
            captured_at_ms,
        }
    }

    // ----- reads ---------------------------------------------------------------------------------

    /// Returns the lowest version of one change set that a viewer whose history begins at `bound`
    /// reaches, or nothing when no retained version is that far, there is no version at all or
    /// there is no such change set.
    ///
    /// Dates are not assumed to rise with numbers: the floor is the lowest retained version above
    /// the highest one dated before `bound`, so every version from the floor up is dated at or
    /// after it. The first call about a change set, and the first after another writer changed it,
    /// reads every retained version's date to build the list the answer comes from; a caller
    /// that holds an authority of its own asks before it takes the hold, and the call takes this
    /// service's lock.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn reach_floor(
        &self,
        change_set_id: ChangeSetId,
        bound: TimestampMs,
    ) -> Result<Option<ChangeSetVersion>> {
        self.locked()?.reach_floor(change_set_id, bound)
    }

    /// Returns one exact version's record.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::UnknownVersion`] when there is no such version.
    pub fn record(
        &self,
        change_set_id: ChangeSetId,
        version: Option<ChangeSetVersion>,
    ) -> Result<ChangeSetVersionRecord> {
        let store = self.locked()?;
        let version = match version {
            Some(named) => named,
            None => store.latest_version(change_set_id)?.ok_or_else(|| {
                ChangeSetError::UnknownVersion {
                    detail: format!("no change set {change_set_id}").into(),
                }
            })?,
        };
        let row = store.version(change_set_id, version)?.ok_or_else(|| {
            ChangeSetError::UnknownVersion {
                detail: format!("no version {} of change set {change_set_id}", version.get())
                    .into(),
            }
        })?;
        drop(store);
        decode_stored(&row.record)
    }

    /// Returns one exact version's whole manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::UnknownVersion`] when there is no such version.
    pub fn manifest(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Manifest> {
        let row = self
            .locked()?
            .version(change_set_id, version)?
            .ok_or_else(|| ChangeSetError::UnknownVersion {
                detail: format!("no version {} of change set {change_set_id}", version.get())
                    .into(),
            })?;
        decode_stored(&row.manifest)
    }

    /// Returns every version of one change set, oldest first.
    ///
    /// This is what attention reads to say that one version passed its tests and was reviewed
    /// while a later one has changes: the earlier version is exactly as it was, and the later one
    /// is visible beside it.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn versions(&self, change_set_id: ChangeSetId) -> Result<Vec<ChangeSetVersionSummary>> {
        Ok(self
            .locked()?
            .versions(change_set_id)?
            .into_iter()
            .map(|row| ChangeSetVersionSummary {
                change_set_id: row.change_set_id,
                version: row.version,
                content_digest: row.content_digest,
                consistency: row.consistency,
                base_revision: row.base_revision,
                derived_from: Nullable(row.derived_from.map(|version| VersionRef {
                    change_set_id: row.change_set_id,
                    version,
                })),
                captured_at_ms: row.captured_at_ms,
            })
            .collect())
    }

    /// Returns everything that names one version and has to be accounted for before it is deleted.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
    pub fn evidence(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<EvidenceReference>> {
        Ok(self
            .locked()?
            .evidence(change_set_id, version)?
            .into_iter()
            .map(|row| EvidenceReference {
                version: VersionRef {
                    change_set_id: row.change_set_id,
                    version: row.version,
                },
                kind: row.kind,
                detail: row.detail,
                recorded_at_ms: row.recorded_at_ms,
            })
            .collect())
    }

    /// Records one piece of evidence against a version.
    ///
    /// A review acknowledgement arrives here. It records that somebody acknowledged **this
    /// version** and does nothing else: no commit, no push, no revert, and no write to any working
    /// tree. Promotion is [`apply`](crate::apply::apply) under an authority of its own.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::UnknownVersion`] when there is no such version.
    pub fn record_evidence(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
        kind: EvidenceKind,
        detail: &str,
    ) -> Result<()> {
        let store = self.locked()?;
        if store.version(change_set_id, version)?.is_none() {
            return Err(ChangeSetError::UnknownVersion {
                detail: format!("no version {} of change set {change_set_id}", version.get())
                    .into(),
            });
        }
        store.record_evidence(&EvidenceRow {
            change_set_id,
            version,
            kind,
            detail: detail.to_owned(),
            recorded_at_ms: kr_ipc::now_ms(),
        })
    }

    /// Records one version and returns its record, for a version this service derives itself.
    ///
    /// Used by a modified materialisation and by a proposal apply: both produce a version whose
    /// content this host already holds, so there is nothing to read from a working tree.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub(crate) fn derive(
        &self,
        from: &ChangeSetVersionRecord,
        manifest: &Manifest,
        provenance: Provenance,
        consistency: SourceConsistency,
        consistency_detail: String,
        admitted: Option<&dyn crate::store::StillAdmitted>,
    ) -> Result<ChangeSetVersionRecord> {
        let mut included = from.policy.grant.included_paths.clone();
        included.sort();
        let mut excluded = from.policy.grant.excluded_paths.clone();
        excluded.sort();
        // A derived version is a reading of a materialisation this host did not hold still, so
        // whatever held the workspace still for the capture it came from says nothing about it.
        let policy = kr_protocol::changeset::CapturePolicy {
            quiescence_held: false,
            ..from.policy.clone()
        };
        let digest = identity_digest(
            &Subject {
                environment_id: self.environment_id,
                project_repository_id: from.project_repository_id,
                workspace_id: from.workspace_id,
                repository_identity: from.repository_identity,
                worktree_identity: from.worktree_identity,
                base_revision: &from.base_revision,
                consistency,
                policy: &from.policy.inclusion,
                included_paths: &included,
                excluded_paths: &excluded,
                quiescence_declared: policy.quiescence_declared,
                quiescence_held: policy.quiescence_held,
            },
            manifest,
        );
        // What needs neither the number nor the date is made before the transaction that gives the
        // version both.
        let gathered = Gathered::of(manifest);
        let objects: Vec<_> = crate::capture::distinct_objects(manifest);
        let mut manifest_bytes = Some(encode_stored(manifest)?);
        let mut stored = None;
        self.park();
        // The number comes from the counter a capture takes its number from, in the same kind of
        // transaction, so a derived version never collides with one and never reuses a number a
        // deleted version used.
        self.locked()?.insert_next_version(
            from.change_set_id,
            &objects,
            admitted,
            |version, captured_at_ms| {
                let record = ChangeSetVersionRecord {
                    change_set_id: from.change_set_id,
                    version,
                    content_digest: digest,
                    label: from.label.clone(),
                    environment_id: self.environment_id,
                    project_repository_id: from.project_repository_id,
                    workspace_id: from.workspace_id,
                    repository_identity: from.repository_identity,
                    worktree_identity: from.worktree_identity,
                    base_revision: from.base_revision.clone(),
                    base_reference: from.base_reference.clone(),
                    consistency,
                    consistency_detail: consistency_detail.clone(),
                    policy: policy.clone(),
                    provenance: provenance.clone(),
                    summary: gathered.summary,
                    counts: gathered.counts.clone(),
                    changes: gathered
                        .changes
                        .iter()
                        .take(MAX_CHANGESET_ENTRIES)
                        .cloned()
                        .collect(),
                    omitted_changes: U64::new(
                        gathered.changes.len().saturating_sub(MAX_CHANGESET_ENTRIES) as u64,
                    ),
                    exclusions: manifest
                        .exclusions
                        .iter()
                        .take(MAX_CHANGESET_ENTRIES)
                        .cloned()
                        .collect(),
                    omitted_exclusions: U64::new(
                        manifest
                            .exclusions
                            .len()
                            .saturating_sub(MAX_CHANGESET_ENTRIES) as u64,
                    ),
                    limitations: crate::version::limitations(),
                    captured_at_ms,
                };
                let row = VersionRow {
                    change_set_id: from.change_set_id,
                    version,
                    content_digest: digest,
                    consistency,
                    base_revision: from.base_revision.clone(),
                    derived_from: Some(from.version),
                    record: self.encode_record(&record)?,
                    manifest: take_manifest(&mut manifest_bytes)?,
                    captured_at_ms,
                };
                stored = Some(record);
                Ok(row)
            },
        )?;
        let record = stored.ok_or_else(|| ChangeSetError::StoreUnavailable {
            detail: "the record of the version just stored was not built".into(),
        })?;
        self.version_recorded();
        Ok(record)
    }
}

/// One thing that still holds a version, so a deletion has to account for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// True when it is a pin the project service holds against the workspace.
    ///
    /// A pin lives in the project service's own store rather than this one, which is why it is
    /// distinguished: it is checked before the transaction that removes a version rather than
    /// inside it.
    pub pinned: bool,
    /// What it is, in this host's own words.
    pub detail: String,
}

impl ChangeSetService {
    /// Returns one action's retained outcome, when this service has one.
    ///
    /// The change-set service keeps its own action record rather than sharing the project
    /// service's: a stored reply is read back through the rule by the code that knows which of its
    /// fields are this host's own explanations, and only this service knows that about its own
    /// results.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::IdConflict`] when the identifier was used for a different
    /// request.
    pub fn retained_action(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::scalars::Uuid,
        method: &str,
        payload_digest: kr_protocol::scalars::Digest256,
    ) -> Result<Option<crate::store::RetainedOutcome>> {
        self.locked()?
            .retained_action(actor_id, action_id, method, payload_digest)
    }

    /// Claims one action before its effect runs, returning true when this caller may act.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::IdConflict`] when the identifier was used for a different
    /// request.
    pub fn claim_action(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::scalars::Uuid,
        method: &str,
        payload_digest: kr_protocol::scalars::Digest256,
        admitted: Option<&dyn crate::store::StillAdmitted>,
    ) -> Result<bool> {
        self.locked()?
            .claim_action(actor_id, action_id, method, payload_digest, admitted)
    }

    /// Settles one action this caller claimed.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn settle_action(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::scalars::Uuid,
        method: &str,
        payload_digest: kr_protocol::scalars::Digest256,
        outcome: &crate::store::RetainedOutcome,
    ) -> Result<()> {
        self.locked()?
            .settle_action(actor_id, action_id, method, payload_digest, outcome)
    }

    /// Records one action's outcome, leaving an existing row alone.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the write fails.
    pub fn record_action(
        &self,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: kr_protocol::scalars::Uuid,
        method: &str,
        payload_digest: kr_protocol::scalars::Digest256,
        outcome: &crate::store::RetainedOutcome,
    ) -> Result<Option<crate::store::RetainedOutcome>> {
        self.locked()?
            .record_action(actor_id, action_id, method, payload_digest, outcome)
    }

    /// Resolves whatever an earlier daemon left unfinished, **before this one serves anything**.
    ///
    /// See [`crate::apply::recover_before_serving`] for why the moment is part of the contract.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the journal cannot be read or written.
    pub fn recover_before_serving(&self) -> Result<Recovery> {
        crate::apply::recover_before_serving(self)
    }

    /// Returns everything that still holds one version.
    ///
    /// Section 14: retention and pinning account for every materialisation and evidence reference
    /// before deletion. This is that account for a caller that wants to show it. What acts on it
    /// is [`Self::delete_version`], which counts again inside the transaction that removes the
    /// version, so nothing recorded in between is lost.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::StoreUnavailable`] when the journal cannot be read, and whatever
    /// the project service returns when its own pins cannot be read. A pin this host could not
    /// read is never treated as no pin.
    pub fn holders(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Result<Vec<Holder>> {
        let mut held = Vec::new();
        for pin in self.pins(change_set_id)? {
            held.push(Holder {
                pinned: true,
                detail: pin,
            });
        }
        for detail in self.locked()?.held_by_anything(change_set_id, version)? {
            held.push(Holder {
                pinned: false,
                detail,
            });
        }
        Ok(held)
    }

    /// Returns every pin the project service holds against this change set.
    ///
    /// A failure to read them is a failure, never an empty list: treating a store this host could
    /// not reach as one holding nothing is how a pinned version gets deleted.
    fn pins(&self, change_set_id: ChangeSetId) -> Result<Vec<String>> {
        let row = self.locked()?.change_set(change_set_id)?.ok_or_else(|| {
            ChangeSetError::UnknownVersion {
                detail: format!("no change set {change_set_id}").into(),
            }
        })?;
        Ok(self
            .project
            .retained(row.workspace_id)?
            .into_iter()
            .filter(|item| {
                item.kind == RetainedKind::PinnedChangeSet
                    && item.change_set_id == Some(change_set_id)
            })
            .map(|item| item.detail)
            .collect())
    }

    /// Deletes one version, once nothing holds it.
    ///
    /// The pin the project service holds is checked first, because it lives in another store; then
    /// the change-set store counts what it holds and removes the version **in one transaction**,
    /// so a materialisation, a result, an apply or a piece of evidence recorded in between is
    /// counted rather than lost. What is left, and is written down rather than hidden: a pin
    /// recorded in the project service between this host's reading of it and that transaction is
    /// not covered, because the two stores do not share one.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeSetError::WrongState`] naming everything that still holds it.
    pub fn delete_version(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
        admitted: Option<&dyn crate::store::StillAdmitted>,
    ) -> Result<()> {
        let pinned = self.pins(change_set_id)?;
        if !pinned.is_empty() {
            return Err(ChangeSetError::WrongState {
                detail: format!(
                    "this version is pinned against its workspace, so it is not deleted: {}",
                    pinned.join("; ")
                )
                .into(),
            });
        }
        self.locked()?
            .delete_version_if_unheld(change_set_id, version, admitted)
    }
}

/// Encodes something this service stores.
pub(crate) fn encode_stored<T: serde::Serialize>(value: &T) -> Result<Vec<u8>> {
    kr_cbor::to_canonical_vec(value).map_err(|error| ChangeSetError::StoreUnavailable {
        detail: error.to_string().into(),
    })
}

/// Takes the encoded manifest a version row is made with.
///
/// The store makes a version's row once for each call, so the bytes are taken once; a second take is
/// refused rather than stored as an empty manifest.
fn take_manifest(bytes: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
    bytes
        .take()
        .ok_or_else(|| ChangeSetError::StoreUnavailable {
            detail: "the manifest of this version was already used for an earlier row".into(),
        })
}

/// Decodes something this service stored.
pub(crate) fn decode_stored<T: serde::de::DeserializeOwned + serde::Serialize>(
    bytes: &[u8],
) -> Result<T> {
    kr_cbor::from_canonical_slice(bytes, &stored_limits()).map_err(|error| {
        ChangeSetError::StoreUnavailable {
            detail: error.to_string().into(),
        }
    })
}
