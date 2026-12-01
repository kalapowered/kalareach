//! What the change-set tests build their repositories and services out of.
//!
//! Everything lives on the internal disk: the host tree, the repositories, both journals and every
//! materialisation. A repository is built with plain installed Git rather than through the
//! restricted profile, because the profile refuses the subcommands a fixture needs (`add`,
//! `commit`) and that refusal is one of the things the project service exists for.

// Each test binary compiles this module on its own and uses the part of it it needs.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use kr_changeset::ChangeSetService;
use kr_changeset::capture::CaptureRequest;
use kr_changeset::service::CaptureOrder;
use kr_ipc::testing::TempHost;
use kr_project::ProjectService;
use kr_protocol::changeset::{
    ChangeSetVersionRecord, FileGrant, Provenance, SourceConsistency, VersionRef,
};
use kr_protocol::ids::{ActorId, ProjectRepositoryId, WorkspaceId};
use kr_protocol::project::{
    AdoptionFlow, DestinationRequest, InclusionChoice, InclusionPolicy, ProjectAdoptParams,
    WorkspaceCreateParams, WorkspaceKind,
};
use kr_protocol::scalars::Nullable;

/// A host tree with both services open on it.
pub struct Fixture {
    project: Arc<ProjectService>,
    changesets: ChangeSetService,
    work: tempfile::TempDir,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: TempHost,
}

impl Fixture {
    /// Opens a fresh host and both services.
    #[must_use]
    pub fn create() -> Self {
        Self::with_interposition(None)
    }

    /// Opens a fresh host whose Git invocations run something first.
    ///
    /// The seam fires immediately before each Git child, which is where a test that has to change
    /// the working tree *while a capture is reading it* has to act: the capture reads the index
    /// and the status, reads the content, and reads both again, and the interposition is the only
    /// place a test can get between them.
    #[must_use]
    pub fn with_interposition(interposition: Option<kr_project::git::Interposition>) -> Self {
        Self::open(TempHost::create(), interposition)
    }

    /// Opens a fresh host whose tree, and so every materialisation, is under `parent`.
    ///
    /// A test that needs the copy on a filesystem of its own, such as a memory-backed one, names
    /// the directory that is on it. The working directory stays on the internal disk.
    #[must_use]
    pub fn create_in(parent: &Path) -> Self {
        Self::open(TempHost::create_in(parent), None)
    }

    fn open(host: TempHost, interposition: Option<kr_project::git::Interposition>) -> Self {
        let mut service =
            ProjectService::open(&host.environment()).expect("the project service opens");
        if let Some(interposition) = interposition {
            service.interpose(interposition);
        }
        let project = Arc::new(service);
        let changesets = ChangeSetService::open(&host.environment(), Arc::clone(&project))
            .expect("the change-set service opens");
        let work = tempfile::TempDir::new().expect("a working directory on the internal disk");
        Self {
            host,
            project,
            changesets,
            work,
        }
    }

    /// Returns the change-set service.
    #[must_use]
    pub const fn service(&self) -> &ChangeSetService {
        &self.changesets
    }

    /// Returns the project service.
    #[must_use]
    pub const fn project(&self) -> &Arc<ProjectService> {
        &self.project
    }

    /// Reopens the change-set service on the same environment, the way a replacement daemon does.
    #[must_use]
    pub fn reopen(&self) -> ChangeSetService {
        ChangeSetService::open(&self.host.environment(), Arc::clone(&self.project))
            .expect("a replacement change-set service opens")
    }

    /// Returns the directory repositories are built in.
    #[must_use]
    pub fn work(&self) -> &Path {
        self.work.path()
    }

    /// Returns the host tree, so a test can read what the journals hold.
    #[must_use]
    pub const fn host(&self) -> &TempHost {
        &self.host
    }

    /// Opens the project journal of this host, so a test can read or rewrite what the project
    /// service recorded.
    #[must_use]
    pub fn project_journal(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(
            ProjectService::root_of(&self.host.environment())
                .join(kr_project::store::STORE_FILE_NAME),
        )
        .expect("the project journal opens")
    }

    /// Opens a second connection to the change-set journal of this host, so a test can write to it
    /// as another process would.
    #[must_use]
    pub fn changeset_journal(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(
            ChangeSetService::root_of(&self.host.environment())
                .join(kr_changeset::store::STORE_FILE_NAME),
        )
        .expect("the change-set journal opens")
    }

    /// Returns the environment this host owns.
    #[must_use]
    pub fn environment_id(&self) -> kr_protocol::ids::EnvironmentId {
        self.host.environment_id()
    }

    /// Adopts a repository at `name` and selects the user's own working tree as a workspace.
    #[must_use]
    pub fn workspace(&self, name: &str) -> WorkspaceId {
        let project = self.adopt(name);
        self.shared_workspace(project, name)
    }

    /// Returns what this host refuses to do with a repository at all, or nothing where it runs one.
    ///
    /// A platform whose application container cannot hold the guarantees the boundary makes runs no
    /// repository tool, so every case that needs a checkout would fail for a reason that has
    /// nothing to do with what it checks. Asked once, at the top of such a case, on a checkout made
    /// for the asking.
    #[must_use]
    pub fn repository_tool_refusal(&self) -> Option<String> {
        let probe = "repository-tool-probe";
        crate::support::ordinary_repository(self.work(), probe);
        self.try_adopt(probe).err()
    }

    /// Adopts the checkout at `name`, reporting a refusal rather than ending the case.
    ///
    /// What a host will not do with a repository is part of what it promises, and a platform that
    /// refuses says so here rather than through a panic in every case that needs a checkout.
    ///
    /// # Errors
    ///
    /// Returns what the adoption refused with.
    pub fn try_adopt(&self, name: &str) -> std::result::Result<ProjectRepositoryId, String> {
        self.project
            .project_adopt(
                &actor(),
                &ProjectAdoptParams {
                    destination: destination(self.environment_id(), self.work(), name),
                    label: name.to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
                Some(&action(&format!("project.adopt:{name}"))),
            )
            .map(|adopted| adopted.project.project_repository_id)
            .map_err(|error| error.to_string())
    }

    /// Adopts the checkout at `name`.
    #[must_use]
    pub fn adopt(&self, name: &str) -> ProjectRepositoryId {
        self.project
            .project_adopt(
                &actor(),
                &ProjectAdoptParams {
                    destination: destination(self.environment_id(), self.work(), name),
                    label: name.to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
                Some(&action(&format!("project.adopt:{name}"))),
            )
            .expect("the checkout is adopted")
            .project
            .project_repository_id
    }

    /// Selects the user's own working tree as a workspace.
    #[must_use]
    pub fn shared_workspace(&self, project: ProjectRepositoryId, name: &str) -> WorkspaceId {
        self.project
            .workspace_create(
                &actor(),
                &WorkspaceCreateParams {
                    project_repository_id: project,
                    label: name.to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable(None),
                    policy: include_everything(),
                    base_revision: Nullable(None),
                    base_change_set_id: Nullable(None),
                    destination: Nullable(None),
                    preview_only: false,
                },
                Some(&action(&format!("workspace.create:{name}"))),
            )
            .expect("the workspace is created")
            .workspace
            .0
            .expect("a creation returns one")
            .workspace_id
    }

    /// Captures one version of a workspace under a policy.
    ///
    /// # Panics
    ///
    /// Panics when the capture fails.
    #[must_use]
    pub fn capture(
        &self,
        workspace_id: WorkspaceId,
        policy: &InclusionPolicy,
    ) -> ChangeSetVersionRecord {
        self.capture_with(workspace_id, policy, &FileGrant::default(), None, None)
            .expect("the capture succeeds")
    }

    /// Captures one version with a quiescence declaration.
    ///
    /// # Errors
    ///
    /// Returns whatever the capture returns.
    pub fn capture_declaring_quiescence(
        &self,
        workspace_id: WorkspaceId,
    ) -> kr_changeset::Result<ChangeSetVersionRecord> {
        let policy = include_everything();
        let grant = FileGrant::default();
        let order = CaptureOrder {
            workspace_id,
            change_set_id: None,
            label: "the work",
            request: CaptureRequest {
                policy: &policy,
                grant: &grant,
                quiescence_declared: true,
                required_consistency: None,
                quiescence: None,
            },
            pin: false,
            provenance: provenance(),
            admitted: None,
            caller: None,
        };
        self.changesets.capture(&order).map(|(record, _)| record)
    }

    /// Captures one version, with every knob the tests turn.
    ///
    /// # Errors
    ///
    /// Returns whatever the capture returns.
    pub fn capture_with(
        &self,
        workspace_id: WorkspaceId,
        policy: &InclusionPolicy,
        grant: &FileGrant,
        change_set_id: Option<kr_protocol::ids::ChangeSetId>,
        required: Option<SourceConsistency>,
    ) -> kr_changeset::Result<ChangeSetVersionRecord> {
        self.capture_with_authority(workspace_id, policy, grant, change_set_id, required, None)
    }

    /// Captures one version, asking the given authority to hold the workspace still.
    ///
    /// # Errors
    ///
    /// Returns whatever the capture returns.
    pub fn capture_with_authority(
        &self,
        workspace_id: WorkspaceId,
        policy: &InclusionPolicy,
        grant: &FileGrant,
        change_set_id: Option<kr_protocol::ids::ChangeSetId>,
        required: Option<SourceConsistency>,
        authority: Option<&dyn kr_changeset::capture::QuiescenceAuthority>,
    ) -> kr_changeset::Result<ChangeSetVersionRecord> {
        let order = CaptureOrder {
            workspace_id,
            change_set_id,
            label: "the work",
            request: CaptureRequest {
                policy,
                grant,
                quiescence_declared: false,
                required_consistency: required,
                quiescence: authority.map(|authority| kr_changeset::capture::Quiescence {
                    authority,
                    workspace_id,
                }),
            },
            pin: false,
            provenance: provenance(),
            admitted: None,
            caller: None,
        };
        self.changesets.capture(&order).map(|(record, _)| record)
    }

    /// Captures one version recorded for a session, or for none, into a change set or a new one.
    ///
    /// # Panics
    ///
    /// Panics when the capture fails.
    #[must_use]
    pub fn capture_for(
        &self,
        workspace_id: WorkspaceId,
        change_set_id: Option<kr_protocol::ids::ChangeSetId>,
        session_id: Option<kr_protocol::ids::SessionId>,
    ) -> ChangeSetVersionRecord {
        let policy = include_everything();
        let grant = FileGrant::default();
        let order = CaptureOrder {
            workspace_id,
            change_set_id,
            label: "the work",
            request: CaptureRequest {
                policy: &policy,
                grant: &grant,
                quiescence_declared: false,
                required_consistency: None,
                quiescence: None,
            },
            pin: false,
            provenance: Provenance {
                session_id: Nullable(session_id),
                ..provenance()
            },
            admitted: None,
            caller: None,
        };
        self.changesets
            .capture(&order)
            .map(|(record, _)| record)
            .expect("the capture succeeds")
    }

    /// Captures one version under an admission the daemon can withdraw while it runs.
    ///
    /// # Errors
    ///
    /// Returns whatever the capture returns.
    pub fn capture_admitted(
        &self,
        workspace_id: WorkspaceId,
        change_set_id: Option<kr_protocol::ids::ChangeSetId>,
        admitted: &dyn kr_changeset::store::StillAdmitted,
    ) -> kr_changeset::Result<ChangeSetVersionRecord> {
        let policy = include_everything();
        let grant = FileGrant::default();
        let order = CaptureOrder {
            workspace_id,
            change_set_id,
            label: "the work",
            request: CaptureRequest {
                policy: &policy,
                grant: &grant,
                quiescence_declared: false,
                required_consistency: None,
                quiescence: None,
            },
            pin: false,
            provenance: provenance(),
            admitted: Some(admitted),
            caller: None,
        };
        self.changesets.capture(&order).map(|(record, _)| record)
    }
}

/// An authority a test takes away between one call and the next.
///
/// It stands for what the daemon answers when the registration a mutation arrived under is
/// withdrawn, or its window passes, while the mutation is being served. The count is what a test
/// uses to show that the claim and the effect ask **separately**: a claim that carried its answer
/// forward would leave the count at one.
#[derive(Debug, Default)]
pub struct Authority {
    withdrawn: std::sync::atomic::AtomicBool,
    asked: std::sync::atomic::AtomicUsize,
    holding: std::sync::atomic::AtomicBool,
}

impl Authority {
    /// An authority that is in force.
    #[must_use]
    pub fn held() -> Self {
        Self::default()
    }

    /// Takes the authority away, as a revocation does.
    pub fn withdraw(&self) {
        self.withdrawn
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many times it has been asked.
    #[must_use]
    pub fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether an effect is running inside its hold right now.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.holding.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_changeset::store::StillAdmitted for Authority {
    fn hold(
        &self,
        effect: &mut dyn FnMut() -> kr_changeset::Result<()>,
    ) -> kr_changeset::Result<()> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.withdrawn.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(kr_changeset::ChangeSetError::NotAdmitted {
                code: kr_protocol::error::ErrorCode::PermissionDenied,
                detail: "the authority this action was admitted under has been withdrawn".into(),
            });
        }
        // What a hold is for: while the effect runs, nothing this authority would answer
        // differently can happen, so what commits committed under authority that was in force
        // throughout rather than under an answer given a moment before it.
        self.holding
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let outcome = effect();
        self.holding
            .store(false, std::sync::atomic::Ordering::SeqCst);
        outcome
    }
}

/// Takes the durable claim one action is performed under, as the daemon does before the effect.
///
/// # Panics
///
/// Panics when the claim cannot be taken.
pub fn claim(service: &ChangeSetService, method: &str, authority: &Authority) {
    let claimed = service
        .claim_action(
            &actor(),
            kr_ipc::new_uuid(),
            method,
            kr_changeset::objects::digest_of(method.as_bytes()),
            Some(authority),
        )
        .expect("the claim is taken");
    assert!(claimed, "this copy of the action holds the claim");
}

/// The order one apply is performed under, with everything a test usually leaves alone.
///
/// # Panics
///
/// Panics when the version cannot be read.
#[must_use]
pub fn apply_order<'a>(
    version: VersionRef,
    destination: kr_protocol::changeset::DestinationClass,
    workspace_id: WorkspaceId,
    affected: &'a [kr_protocol::changeset::AffectedVersion],
    acknowledged: &'a [String],
) -> kr_changeset::apply::ApplyOrder<'a> {
    kr_changeset::apply::ApplyOrder {
        action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        version,
        destination,
        workspace_id: Some(workspace_id),
        expected_reference: None,
        affected,
        paths: &[],
        preflight_only: false,
        acknowledged_limitations: acknowledged,
        revert: false,
        provenance: provenance(),
        claim: None,
        admitted: None,
        caller: None,
    }
}

/// What the request expects each path to hold, read from the destination's own files.
///
/// A path that is not there is expected to be absent, which is what a request that adds a file
/// says.
#[must_use]
pub fn expectations(root: &Path, paths: &[&str]) -> Vec<kr_protocol::changeset::AffectedVersion> {
    paths
        .iter()
        .map(|path| kr_protocol::changeset::AffectedVersion {
            path: (*path).to_owned(),
            expected_worktree_digest: Nullable(
                std::fs::read(root.join(path))
                    .ok()
                    .map(|bytes| kr_changeset::objects::digest_of(&bytes)),
            ),
            expected_index_object_id: Nullable(None),
            expected_index_mode: Nullable(None),
            check_index: false,
        })
        .collect()
}

/// The digest of one file in one tree.
///
/// # Panics
///
/// Panics when the file cannot be read.
#[must_use]
pub fn digest_of_file(root: &Path, relative: &str) -> kr_protocol::scalars::Digest256 {
    kr_changeset::objects::digest_of(&read_bytes(root, relative))
}

/// The provenance every test's capture carries.
#[must_use]
pub fn provenance() -> Provenance {
    Provenance {
        actor_id: actor(),
        method: "changeset.capture".to_owned(),
        session_id: Nullable(None),
        workflow_run_id: Nullable(None),
        derived_from: Nullable(None),
        derivation: String::new(),
        note: "a test".to_owned(),
    }
}

/// The version one record names.
#[must_use]
pub const fn reference(record: &ChangeSetVersionRecord) -> VersionRef {
    VersionRef {
        change_set_id: record.change_set_id,
        version: record.version,
    }
}

/// The principal every test acts as.
#[must_use]
pub fn actor() -> ActorId {
    ActorId::new("local:test").expect("a valid principal")
}

/// One action, named by what it does so two of them never collide.
#[must_use]
pub fn action(method: &str) -> kr_project::store::Action {
    kr_project::store::Action {
        actor_id: actor(),
        action_id: kr_ipc::new_uuid(),
        method: method.to_owned(),
        payload_digest: kr_changeset::objects::digest_of(method.as_bytes()),
    }
}

/// A destination a project method names.
#[must_use]
pub fn destination(
    environment_id: kr_protocol::ids::EnvironmentId,
    parent: &Path,
    name: &str,
) -> DestinationRequest {
    DestinationRequest {
        environment_id,
        parent: kr_protocol::project::DestinationParent::Host {
            path: parent.display().to_string(),
        },
        name: name.to_owned(),
    }
}

/// The policy that captures everything uncommitted.
#[must_use]
pub const fn include_everything() -> InclusionPolicy {
    InclusionPolicy {
        dirty_files: InclusionChoice::Include,
        untracked_files: InclusionChoice::Include,
        submodules: InclusionChoice::Include,
        binary_files: InclusionChoice::Include,
        generated_artefacts: InclusionChoice::Include,
    }
}

/// Runs installed Git directly, for building a fixture.
///
/// # Panics
///
/// Panics when the invocation fails, which in a test means the fixture could not be built.
pub fn git_raw<I, S>(directory: &Path, arguments: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    git_raw_fed(directory, arguments, b"")
}

/// Runs installed Git directly with `input` on its standard input, for building a fixture that Git
/// makes only from a list it reads there.
///
/// # Panics
///
/// Panics when the invocation fails, which in a test means the fixture could not be built.
pub fn git_raw_fed<I, S>(directory: &Path, arguments: I, input: &[u8]) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    use std::io::Write as _;
    use std::process::Stdio;
    let arguments: Vec<std::ffi::OsString> = arguments
        .into_iter()
        .map(|argument| argument.as_ref().to_owned())
        .collect();
    let mut child = Command::new("git")
        .arg("-C")
        .arg(directory)
        .arg("-c")
        .arg("user.name=KalaReach Fixture")
        .arg("-c")
        .arg("user.email=fixture@example.invalid")
        .arg("-c")
        .arg("commit.gpgSign=false")
        .arg("-c")
        .arg("init.defaultBranch=main")
        .arg("-c")
        .arg("core.autocrlf=false")
        .args(&arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("installed Git runs");
    // The input is small and Git reads it before it answers, so writing it first cannot block.
    child
        .stdin
        .take()
        .expect("Git's input is piped")
        .write_all(input)
        .expect("Git reads its input");
    let output = child.wait_with_output().expect("installed Git finishes");
    assert!(
        output.status.success(),
        "git {arguments:?} in {} failed: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Builds an ordinary repository with one commit.
///
/// # Panics
///
/// Panics when the repository cannot be built.
pub fn ordinary_repository(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).expect("a directory for the repository");
    git_raw(&path, ["init", "--initial-branch=main"]);
    write(&path, "README.md", "a repository\n");
    write(&path, "src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    git_raw(&path, ["add", "-A"]);
    git_raw(&path, ["commit", "-m", "the first commit"]);
    path
}

/// Writes one file, creating the directories above it.
///
/// # Panics
///
/// Panics when the file cannot be written.
pub fn write(root: &Path, relative: &str, contents: &str) {
    write_bytes(root, relative, contents.as_bytes());
}

/// Writes one file of bytes, creating the directories above it.
///
/// # Panics
///
/// Panics when the file cannot be written.
pub fn write_bytes(root: &Path, relative: &str, contents: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the directories above the file");
    }
    std::fs::write(&path, contents).expect("the file is written");
}

/// Reads one file's bytes.
///
/// # Panics
///
/// Panics when the file cannot be read.
#[must_use]
pub fn read_bytes(root: &Path, relative: &str) -> Vec<u8> {
    std::fs::read(root.join(relative))
        .unwrap_or_else(|error| panic!("{relative} could not be read: {error}"))
}

/// Returns true when one file is executable.
#[cfg(unix)]
#[must_use]
pub fn is_executable(root: &Path, relative: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(root.join(relative))
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Makes one file executable.
#[cfg(unix)]
pub fn make_executable(root: &Path, relative: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = root.join(relative);
    let mut permissions = std::fs::metadata(&path)
        .expect("the file is there")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).expect("the mode is set");
}

/// Returns the captured path with this name, or fails the test.
///
/// # Panics
///
/// Panics when the record does not name the path.
#[must_use]
pub fn change<'a>(
    record: &'a ChangeSetVersionRecord,
    path: &str,
) -> &'a kr_protocol::changeset::CapturedPath {
    record
        .changes
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| {
            panic!(
                "the version names {path} as a change; it names {:?}",
                record
                    .changes
                    .iter()
                    .map(|entry| entry.path.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

/// Returns the exclusion for one path, or fails the test.
///
/// # Panics
///
/// Panics when the record does not exclude the path.
#[must_use]
pub fn exclusion<'a>(
    record: &'a ChangeSetVersionRecord,
    path: &str,
) -> &'a kr_protocol::changeset::Exclusion {
    record
        .exclusions
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| {
            panic!(
                "the version excludes {path}; it excludes {:?}",
                record
                    .exclusions
                    .iter()
                    .map(|entry| entry.path.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

/// Fails the test unless nothing at all is at the path, and says what it found instead.
///
/// `Path::exists` answers false when the platform will not say and follows a link, so an
/// assertion that something was removed has to ask about the name itself.
///
/// # Panics
///
/// Panics when something is at the path, and when the platform will not say whether anything is.
pub fn assert_absent(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(found) => panic!("{} still holds {:?}", path.display(), found.file_type()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "whether {} is there could not be established: {error}",
            path.display()
        ),
    }
}

/// The two ways a journal fails to record a filesystem a check found, where it had none.
#[derive(Clone, Copy, Debug)]
pub enum Unrecorded {
    /// The write fails.
    Fails,
    /// The write finds nothing to replace, as it does when the record changed under it.
    FindsNothing,
}

impl Unrecorded {
    /// Both of them.
    pub const BOTH: [Self; 2] = [Self::Fails, Self::FindsNothing];

    /// Makes the journal refuse, from now until [`Self::lift`], to give `column` of `table` a
    /// filesystem where it holds none: a record decided by its numbers can then be checked and
    /// found right, and cannot be settled.
    ///
    /// # Panics
    ///
    /// Panics when the journal refuses the trigger.
    pub fn impose(self, journal: &rusqlite::Connection, table: &str, column: &str) {
        let action = match self {
            Self::Fails => "RAISE(ABORT, 'the journal cannot be written')",
            Self::FindsNothing => "RAISE(IGNORE)",
        };
        journal
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_{column} BEFORE UPDATE OF {column} ON {table}
                   WHEN OLD.{column} IS NULL AND NEW.{column} IS NOT NULL
                 BEGIN SELECT {action}; END"
            ))
            .expect("the journal takes the trigger");
    }

    /// Ends what [`Self::impose`] made for `column`.
    ///
    /// # Panics
    ///
    /// Panics when the journal refuses.
    pub fn lift(journal: &rusqlite::Connection, column: &str) {
        journal
            .execute_batch(&format!("DROP TRIGGER refuse_{column}"))
            .expect("the journal drops the trigger");
    }
}

/// What the request expects each path to hold, with the index's own object and mode checked as
/// well.
///
/// A path the index does not hold is expected to be absent from it.
///
/// # Panics
///
/// Panics when Git cannot list the index.
#[must_use]
pub fn expectations_with_index(
    root: &Path,
    paths: &[&str],
) -> Vec<kr_protocol::changeset::AffectedVersion> {
    let mut every = expectations(root, paths);
    for expected in &mut every {
        let listed = git_raw(root, ["ls-files", "--stage", "--", expected.path.as_str()]);
        let mut fields = listed.split_whitespace();
        expected.expected_index_mode = Nullable(fields.next().map(str::to_owned));
        expected.expected_index_object_id = Nullable(fields.next().map(str::to_owned));
        expected.check_index = true;
    }
    every
}

/// A fault that does nothing: a test sets the one field it acts through.
#[must_use]
pub fn quiet_fault() -> kr_changeset::apply::Fault {
    kr_changeset::apply::Fault {
        after_paths: usize::MAX,
        act: None,
        stop: false,
        before_rename: None,
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        detail: String::new(),
    }
}

/// What a hook does for the one path it is named for, and lets every other path go on.
#[must_use]
pub fn for_path(
    named: &'static str,
    act: impl Fn() + Send + Sync + 'static,
) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
    Arc::new(move |path: &str| {
        if path == named {
            act();
        }
        true
    })
}

/// The variable that names the part a test program started again plays.
pub const CHILD_ROLE: &str = "KR_APPLY_CASES_ROLE";

/// The test that plays that part. It does nothing when the variable is not set.
pub const CHILD_TEST: &str = "a_child_of_the_apply_cases_acts_by_its_role";

/// How long a case waits for a child before it gives up on it. A child that has not ended by then
/// is stuck, and the case fails instead of waiting for it.
pub const CHILD_BOUND: std::time::Duration = std::time::Duration::from_secs(300);

/// Starts this test program again to play one part, waits for it, and returns how it ended.
///
/// The child ends itself, by finishing or with an exit code of its own. Its standard output goes
/// nowhere, so that an unfinished line of the test program's own report is never joined to the
/// parent's next line; its standard error is the parent's. The wait is bounded by
/// [`CHILD_BOUND`]: a child that is still running then is the case's own process, which the case
/// ends, and the case fails.
///
/// # Panics
///
/// Panics when the test program cannot be started again, and when the child has not ended within
/// the bound.
#[must_use]
pub fn run_child(role: &str, variables: &[(&str, std::ffi::OsString)]) -> std::process::ExitStatus {
    let mut child = Command::new(std::env::current_exe().expect("the test program's own path"))
        .args(["--exact", "--nocapture", "--test-threads=1", CHILD_TEST])
        .env(CHILD_ROLE, role)
        .envs(variables.iter().map(|(name, value)| (name, value)))
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("the test program runs again");
    let began = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("the child's state is readable") {
            return status;
        }
        if began.elapsed() >= CHILD_BOUND {
            child.kill().expect("the case ends its own child");
            child.wait().expect("the ended child is collected");
            panic!(
                "the child had not ended within {} seconds, so the case ended it",
                CHILD_BOUND.as_secs()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// What one variable of a child holds.
///
/// # Panics
///
/// Panics when the parent did not set it.
#[must_use]
pub fn child_variable(name: &str) -> std::ffi::OsString {
    std::env::var_os(name).unwrap_or_else(|| panic!("the parent did not set {name}"))
}

/// Opens the change-set service of a host that another process made, from the host's own folders.
///
/// # Panics
///
/// Panics when the folders hold no host or a service does not open on them.
#[must_use]
pub fn open_host_of(runtime: &Path, state: &Path) -> ChangeSetService {
    let paths = kr_ipc::paths::HostPaths::new(runtime, state).expect("the host's roots");
    let environment_id = paths
        .recorded_environment_id()
        .expect("the host's identity is readable")
        .expect("the host has an identity");
    let environment = paths.environment(environment_id);
    let project = Arc::new(ProjectService::open(&environment).expect("the project service opens"));
    ChangeSetService::open(&environment, project).expect("the change-set service opens")
}

/// What one path held in the version an apply captured of the destination before it wrote.
///
/// # Panics
///
/// Panics when the answer names no such version or the version does not hold the path.
#[must_use]
pub fn before_version_content(
    service: &ChangeSetService,
    result: &kr_protocol::changeset::DiffApplyResult,
    path: &str,
) -> Vec<u8> {
    let Nullable(Some(before)) = &result.recovery.before_version else {
        panic!("an apply records what the destination held");
    };
    let manifest = service
        .manifest(before.change_set_id, before.version)
        .expect("its manifest");
    service
        .objects()
        .get(manifest.path(path).expect("it is there").content_digest)
        .expect("its content")
}

/// The three paths of [`apply_three_paths`], in the order the apply takes them.
pub const THREE_PATHS: [&str; 3] = ["README.md", "src/lib.rs", "src/main.rs"];

/// Applies a version of three paths to a repository that holds the first two, and returns the
/// repository and what the apply answered.
///
/// The second path is a file the destination already holds, so an apply carries its permissions
/// across, and the third does not exist there. `fault` is given the destination and returns what
/// the apply is made to meet.
///
/// # Panics
///
/// Panics when a fixture cannot be built or the apply returns an error.
pub fn apply_three_paths(
    fixture: &Fixture,
    name: &str,
    check_index: bool,
    fault: impl FnOnce(&Path) -> kr_changeset::apply::Fault,
) -> (PathBuf, kr_protocol::changeset::DiffApplyResult) {
    let source = ordinary_repository(fixture.work(), &format!("{name}-source"));
    write(&source, "README.md", "the first change\n");
    write(&source, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    write(&source, "src/main.rs", "fn main() {}\n");
    let source_workspace = fixture.workspace(&format!("{name}-source"));
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), &format!("{name}-destination"));
    let workspace = fixture.workspace(&format!("{name}-destination"));
    let affected = if check_index {
        expectations_with_index(&destination, &THREE_PATHS)
    } else {
        expectations(&destination, &THREE_PATHS)
    };
    let limitations =
        kr_changeset::apply::limitations(kr_protocol::changeset::DestinationClass::SharedExisting);
    fixture.service().inject(Some(fault(&destination)));
    let order = apply_order(
        reference(&record),
        kr_protocol::changeset::DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = kr_changeset::apply::apply(fixture.service(), &order)
        .expect("the apply reports what happened");
    (destination, result)
}
