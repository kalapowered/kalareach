//! The "Changes and diffs" method group through the real control daemon.
//!
//! The six methods run under the daemon's own authority, with the rights and the version checks
//! section 23 names; an immutable version is delivered exactly while the source keeps changing;
//! a preflight conflict returns `DRAFT_CONFLICT` with no writes; and an independent
//! materialisation of an exact version is made.
//!
//! These run the real endpoint, the real handshake, the real envelope checks and real repositories
//! built with installed Git. The daemon starts on an environment under the platform's temporary
//! directory, which is on the internal disk, and its secrets go to a file store rather than to the
//! operator's login keychain.

#![cfg(not(windows))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::changeset::{
    ApplyOutcomeClass, ChangesetCaptureParams, ChangesetCaptureResult, ChangesetMaterializeParams,
    ChangesetMaterializeResult, ChangesetReadParams, ChangesetReadResult, DestinationClass,
    DiffApplyParams, DiffApplyResult, DiffReadParams, DiffReadResult, FileGrant,
    MaterialisationPurpose, PathClass, SourceConsistency,
};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::project::{
    AdoptionFlow, DestinationRequest, InclusionChoice, InclusionPolicy, ProjectAdoptParams,
    ProjectAdoptResult, WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceKind,
};
use kr_protocol::scalars::Nullable;

/// A supervisor that starts nothing. These tests create no sessions.
#[derive(Debug)]
struct RefusingSupervisor;

impl WorkerSupervisor for RefusingSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

struct Host {
    controller: Arc<Controller>,
    environment_id: EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    work: tempfile::TempDir,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    fn work(&self) -> &Path {
        self.work.path()
    }

    fn destination(&self, name: &str) -> DestinationRequest {
        DestinationRequest {
            environment_id: self.environment_id,
            parent: kr_protocol::project::DestinationParent::Host {
                path: self.work().display().to_string(),
            },
            name: name.to_owned(),
        }
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host() -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let controller = kr_controller::testing::taken_over(|| {
        let secrets = environment.secrets_dir();
        kr_controller::testing::with_git_read_bound(
            kr_controller::testing::HUNG_GIT_READ,
            Controller::start(ControllerSetup {
                paths: environment.clone(),
                environment_id,
                identity: Box::new(move || {
                    let store =
                        open_store_in(&secrets).expect("a secret store for the test environment");
                    Ok(
                        ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                            .expect("an identity"),
                    )
                }),
                secret_store: StoreSelection::File,
                boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                supervisor: Box::new(RefusingSupervisor),
                worker_program: PathBuf::from("/nonexistent/kr-worker"),
                build_id: build(),
                release: "0".to_owned(),
                shell_packages: None,
                terminal: Box::new(kr_controller::supervision::NoTerminal),
            }),
        )
    })
    .await
    .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    Host {
        _temp: temp,
        controller,
        environment_id,
        endpoint,
        clients,
        work: tempfile::TempDir::new().expect("a working directory on the internal disk"),
    }
}

async fn client(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the control endpoint")
}

fn typed<T: kr_protocol::wire::WireMessage>(value: &ParamsValue) -> T {
    value.to_typed().expect("a result of the declared shape")
}

fn failure(outcome: std::result::Result<ParamsValue, ProtocolError>) -> ProtocolError {
    outcome.expect_err("this call is refused")
}

/// Runs installed Git directly, to build a repository for the daemon to find.
fn git_raw<I: IntoIterator<Item = S>, S: AsRef<std::ffi::OsStr>>(directory: &Path, arguments: I) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .arg("-c")
        .arg("user.name=KalaReach Fixture")
        .arg("-c")
        .arg("user.email=fixture@example.invalid")
        .arg("-c")
        .arg("commit.gpgSign=false")
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("LC_ALL", "C")
        .output()
        .expect("installed Git runs");
    assert!(
        output.status.success(),
        "the fixture could not be built: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with one commit, a dirty file, an untracked one and a secret.
fn repository(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).expect("a directory for the repository");
    git_raw(&path, ["init", "--initial-branch=main"]);
    std::fs::write(path.join("README.md"), "a repository\n").expect("a tracked file");
    git_raw(&path, ["add", "-A"]);
    git_raw(&path, ["commit", "-m", "the first commit"]);
    std::fs::write(path.join("README.md"), "changed after the commit\n").expect("a dirty file");
    std::fs::write(path.join("notes.txt"), "the user's own untracked file\n")
        .expect("an untracked file");
    std::fs::write(path.join(".env"), "API_TOKEN=nobody-should-capture-this\n")
        .expect("a secret the user keeps in the tree");
    path
}

/// The parameters one capture of a workspace carries.
fn capture_params(
    workspace_id: kr_protocol::ids::WorkspaceId,
    change_set_id: Nullable<kr_protocol::ids::ChangeSetId>,
    note: &str,
) -> ChangesetCaptureParams {
    ChangesetCaptureParams {
        workspace_id,
        change_set_id,
        label: "the work".to_owned(),
        policy: include_everything(),
        grant: FileGrant::default(),
        quiescence_declared: false,
        required_consistency: Nullable::null(),
        pin: false,
        session_id: Nullable::null(),
        workflow_run_id: Nullable::null(),
        note: note.to_owned(),
    }
}

fn include_everything() -> InclusionPolicy {
    InclusionPolicy {
        dirty_files: InclusionChoice::Include,
        untracked_files: InclusionChoice::Include,
        submodules: InclusionChoice::Include,
        binary_files: InclusionChoice::Include,
        generated_artefacts: InclusionChoice::Include,
    }
}

/// KR-REQ-23.44, KR-REQ-14.31, KR-REQ-14.34 and KR-ACC-031: the six methods reach the service
/// through the daemon's own admission path, and each one does what its row says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_change_set_method_runs_end_to_end_through_the_daemon() {
    let host = host().await;
    let mut control = client(&host).await;
    let source = repository(host.work(), "source");

    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination("source"),
                    label: "source".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the user's own tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;

    // `diff.read` is a read: identity, base, head and both content revisions.
    let read: DiffReadResult = typed(
        &control
            .request(
                Method::DiffRead,
                &DiffReadParams {
                    workspace_id: Nullable::some(workspace),
                    change_set_id: Nullable::null(),
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("diff.read succeeds"),
    );
    assert_eq!(read.workspace_id, workspace);
    assert!(!read.base_revision.is_empty());
    assert!(
        read.tracked
            .iter()
            .any(|entry| entry.path == "README.md" && entry.class == PathClass::DirtyFile)
    );

    // `changeset.capture` produces an immutable version, and the secret never enters it.
    let captured: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ChangesetCaptureParams {
                    workspace_id: workspace,
                    change_set_id: Nullable::null(),
                    label: "the work".to_owned(),
                    policy: include_everything(),
                    grant: FileGrant::default(),
                    quiescence_declared: false,
                    required_consistency: Nullable::null(),
                    pin: true,
                    session_id: Nullable::null(),
                    workflow_run_id: Nullable::null(),
                    note: "captured through the daemon".to_owned(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );
    assert_eq!(captured.version.version.get(), 1);
    assert!(captured.pinned);
    assert!(
        captured
            .version
            .changes
            .iter()
            .all(|entry| entry.path != ".env"),
        "the secret is not in the version"
    );
    assert!(
        captured
            .version
            .exclusions
            .iter()
            .any(|entry| entry.path == ".env"),
        "and it is named as left out"
    );
    let change_set = captured.version.change_set_id;

    // KR-ACC-031: the agent keeps working, and the captured version is unmoved.
    std::fs::write(source.join("README.md"), "the agent has moved on\n").expect("a later edit");
    let reread: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: change_set,
                    version: Nullable::some(captured.version.version),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        reread.version.content_digest,
        captured.version.content_digest
    );

    // The daemon has nowhere to reserve a workspace from yet, so a caller that requires the
    // quiesced class is told so rather than served a weaker class under that name.
    let err = control
        .mutate(
            Method::ChangesetCapture,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &ChangesetCaptureParams {
                workspace_id: workspace,
                change_set_id: Nullable::null(),
                label: "requiring quiesced".to_owned(),
                policy: include_everything(),
                grant: FileGrant::default(),
                quiescence_declared: false,
                required_consistency: Nullable::some(SourceConsistency::QuiescedCapture),
                pin: true,
                session_id: Nullable::null(),
                workflow_run_id: Nullable::null(),
                note: "requiring quiesced capture without reservation".to_owned(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("requiring quiesced capture without reservation must fail");
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    assert!(
        err.message.contains("nowhere to reserve this workspace"),
        "the refusal says what is missing: {}",
        err.message
    );

    // A second capture is a second version, and both are visible.
    let second: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ChangesetCaptureParams {
                    workspace_id: workspace,
                    change_set_id: Nullable::some(change_set),
                    label: "the work".to_owned(),
                    policy: include_everything(),
                    grant: FileGrant::default(),
                    quiescence_declared: false,
                    required_consistency: Nullable::null(),
                    pin: false,
                    session_id: Nullable::null(),
                    workflow_run_id: Nullable::null(),
                    note: String::new(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the second capture succeeds"),
    );
    assert_eq!(second.version.version.get(), 2);
    assert_ne!(
        second.version.content_digest,
        captured.version.content_digest
    );
    let listed: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: change_set,
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(listed.version.version.get(), 2, "no version is the latest");
    assert_eq!(listed.versions.len(), 2);

    // `changeset.materialize` writes the exact version somewhere of this host's own.
    let materialised: ChangesetMaterializeResult = typed(
        &control
            .mutate(
                Method::ChangesetMaterialize,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ChangesetMaterializeParams {
                    change_set_id: change_set,
                    version: captured.version.version,
                    purpose: MaterialisationPurpose::Review,
                    label: "the reviewer's copy".to_owned(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.materialize succeeds"),
    );
    let directory = Path::new(&materialised.materialisation.directory_path);
    assert_eq!(
        std::fs::read(directory.join("README.md")).expect("the file is there"),
        b"changed after the commit\n",
        "version one's content, not the tree's"
    );
    assert!(
        !directory.join(".env").exists(),
        "the secret is in no materialisation either"
    );
    assert!(!materialised.limitations.is_empty());

    // `diff.apply` to a proposal writes to no working tree.
    let applied: DiffApplyResult = typed(
        &control
            .mutate(
                Method::DiffApply,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &DiffApplyParams {
                    change_set_id: change_set,
                    version: captured.version.version,
                    destination: DestinationClass::Proposal,
                    workspace_id: Nullable::some(workspace),
                    expected_reference: Nullable::null(),
                    affected: vec![kr_protocol::changeset::AffectedVersion {
                        path: "README.md".to_owned(),
                        expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(
                            b"the agent has moved on\n",
                        )),
                        expected_index_object_id: Nullable::null(),
                        expected_index_mode: Nullable::null(),
                        check_index: false,
                    }],
                    paths: vec!["README.md".to_owned()],
                    preflight_only: false,
                    acknowledged_limitations: Vec::new(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("diff.apply succeeds"),
    );
    assert_eq!(applied.outcome, Nullable::some(ApplyOutcomeClass::Applied));
    assert!(applied.proposal_version.0.is_some());
    assert_eq!(
        std::fs::read(source.join("README.md")).expect("the tree is there"),
        b"the agent has moved on\n",
        "a proposal writes to no working tree"
    );

    // KR-REQ-14.26: a preflight conflict is DRAFT_CONFLICT.
    let refusal = failure(
        control
            .mutate(
                Method::DiffApply,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &DiffApplyParams {
                    change_set_id: change_set,
                    version: captured.version.version,
                    destination: DestinationClass::Proposal,
                    workspace_id: Nullable::some(workspace),
                    expected_reference: Nullable::null(),
                    affected: vec![kr_protocol::changeset::AffectedVersion {
                        path: "README.md".to_owned(),
                        expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(
                            b"something else entirely\n",
                        )),
                        expected_index_object_id: Nullable::null(),
                        expected_index_mode: Nullable::null(),
                        check_index: false,
                    }],
                    paths: vec!["README.md".to_owned()],
                    preflight_only: false,
                    acknowledged_limitations: Vec::new(),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::DraftConflict);

    // The pin the capture recorded is one the project service holds, so a workspace removal has to
    // account for it.
    let retained = host
        .controller
        .project()
        .service()
        .retained(workspace)
        .expect("the project service holds the pin");
    assert!(
        retained.iter().any(|item| {
            item.kind == kr_protocol::project::RetainedKind::PinnedChangeSet
                && item.change_set_id == Some(change_set)
        }),
        "the pin names the change set"
    );

    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-23.44: a repeat of one capture action is answered from its own record rather than
/// captured twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_capture_action_is_answered_from_its_record() {
    let host = host().await;
    let mut control = client(&host).await;
    let source = repository(host.work(), "repeated");

    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination("repeated"),
                    label: "repeated".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the user's own tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let params = ChangesetCaptureParams {
        workspace_id: workspace,
        change_set_id: Nullable::null(),
        label: "the work".to_owned(),
        policy: include_everything(),
        grant: FileGrant::default(),
        quiescence_declared: false,
        required_consistency: Nullable::null(),
        pin: false,
        session_id: Nullable::null(),
        workflow_run_id: Nullable::null(),
        note: String::new(),
    };
    let action = ActionId::new(kr_ipc::new_uuid());
    let first: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the capture succeeds"),
    );
    // The tree moves on, and the repeat still answers with the version the first call made.
    std::fs::write(source.join("README.md"), "moved on again\n").expect("a later edit");
    let repeated: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat succeeds"),
    );
    assert_eq!(repeated.version.version, first.version.version);
    assert_eq!(
        repeated.version.content_digest,
        first.version.content_digest
    );
    let listed: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: first.version.change_set_id,
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        listed.versions.len(),
        1,
        "one action captured one version, however many times it was sent"
    );

    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-14.26 and 23.44: a preflight conflict through the daemon leaves **no KR writes**,
/// including no action record, so the caller can ask again with what it now knows is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preflight_conflict_through_the_daemon_records_nothing() {
    let host = host().await;
    let mut control = client(&host).await;
    let source = repository(host.work(), "conflicting");

    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination("conflicting"),
                    label: "conflicting".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the user's own tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let captured: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ChangesetCaptureParams {
                    workspace_id: workspace,
                    change_set_id: Nullable::null(),
                    label: "the work".to_owned(),
                    policy: include_everything(),
                    grant: FileGrant::default(),
                    quiescence_declared: false,
                    required_consistency: Nullable::null(),
                    pin: false,
                    session_id: Nullable::null(),
                    workflow_run_id: Nullable::null(),
                    note: String::new(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );

    let action = ActionId::new(kr_ipc::new_uuid());
    let params = DiffApplyParams {
        change_set_id: captured.version.change_set_id,
        version: captured.version.version,
        destination: DestinationClass::Proposal,
        workspace_id: Nullable::some(workspace),
        expected_reference: Nullable::null(),
        affected: vec![kr_protocol::changeset::AffectedVersion {
            path: "README.md".to_owned(),
            expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(
                b"something that is not there\n",
            )),
            expected_index_object_id: Nullable::null(),
            expected_index_mode: Nullable::null(),
            check_index: false,
        }],
        paths: vec!["README.md".to_owned()],
        preflight_only: false,
        acknowledged_limitations: Vec::new(),
    };
    let refusal = failure(
        control
            .mutate(
                Method::DiffApply,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::DraftConflict);
    // Nothing of that request is in the journal: the same action identifier with a request that
    // now matches the tree goes through rather than being answered from a record of the refusal.
    let digest = kr_changeset::objects::digest_of(b"changed after the commit\n");
    let second = DiffApplyParams {
        affected: vec![kr_protocol::changeset::AffectedVersion {
            path: "README.md".to_owned(),
            expected_worktree_digest: Nullable::some(digest),
            expected_index_object_id: Nullable::null(),
            expected_index_mode: Nullable::null(),
            check_index: false,
        }],
        ..params
    };
    let applied: DiffApplyResult = typed(
        &control
            .mutate(
                Method::DiffApply,
                action,
                ActionTarget::environment(host.environment_id),
                &second,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the apply succeeds once the request matches the tree"),
    );
    assert_eq!(applied.outcome, Nullable::some(ApplyOutcomeClass::Applied));
    assert_eq!(
        std::fs::read(source.join("README.md")).expect("the tree is there"),
        b"changed after the commit\n",
        "a proposal writes to no working tree"
    );

    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-23.44: a change-set mutation whose authority has gone leaves nothing behind.
///
/// The daemon's answer to "is this still admitted?" travels into the change-set store, which asks
/// it inside the transaction that records the claim every effect of this service follows. So a
/// first attempt whose authority ran out writes no claim row, and the very same action can still
/// be performed once the authority holds.
#[tokio::test]
async fn a_change_set_mutation_whose_authority_has_gone_writes_nothing() {
    let host = host().await;
    let mut control = client(&host).await;
    repository(host.work(), "admission");

    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination("admission"),
                    label: "admission".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;

    // One capture, offered twice under one action identifier: first under an authority that has
    // gone, then under one that holds. The identifier is what makes the second attempt the **same**
    // action rather than a new one.
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = capture_params(workspace, Nullable::null(), "a capture nothing admits");

    // The environment's authority is withdrawn before it is offered. Every registration admitted
    // under it goes with it, this connection's included.
    host.controller
        .revoke_authority()
        .await
        .expect("the revocation is recorded");
    let refusal = failure(
        control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("withdrawn"),
        "the daemon's own sentence reaches the caller: {}",
        refusal.message
    );

    // Nothing was claimed and nothing was captured. A fresh connection is admitted again, because
    // what was withdrawn was the registration rather than the person's right to use this host,
    // and the very same action performs cleanly on it.
    let mut admitted = client(&host).await;
    let captured: ChangesetCaptureResult = typed(
        &admitted
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the same action runs once its authority holds"),
    );
    assert_eq!(captured.version.version.get(), 1);

    host.clients.abort();
}

/// KR-REQ-23.44 through the daemon's own dispatch: authority withdrawn between the claim and the
/// effect stops the effect, and the answer is the daemon's own.
///
/// The mutation arrives on a real connection and is served by the daemon's ordinary path, so the
/// admission the change-set store asks is the one the daemon builds for it: the connection's
/// registration, the authority revision it was admitted under, and the deadline this host
/// accepted. The environment's authority is revoked the instant the apply's claim is taken, which
/// is the interval a claim cannot cover, and nothing of the apply is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn authority_revoked_after_the_claim_stops_the_effect_through_the_daemon() {
    let host = host().await;
    let mut control = client(&host).await;
    repository(host.work(), "source");
    repository(host.work(), "destination");

    let mut workspaces = Vec::new();
    for name in ["source", "destination"] {
        let adopted: ProjectAdoptResult = typed(
            &control
                .mutate(
                    Method::ProjectAdopt,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host.environment_id),
                    &ProjectAdoptParams {
                        destination: host.destination(name),
                        label: name.to_owned(),
                        flow: AdoptionFlow::ExistingCheckout,
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("project.adopt succeeds"),
        );
        let created: WorkspaceCreateResult = typed(
            &control
                .mutate(
                    Method::WorkspaceCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host.environment_id),
                    &WorkspaceCreateParams {
                        project_repository_id: adopted.project.project_repository_id,
                        label: name.to_owned(),
                        kind: WorkspaceKind::SharedExisting,
                        isolation: Nullable::null(),
                        policy: include_everything(),
                        base_revision: Nullable::null(),
                        base_change_set_id: Nullable::null(),
                        destination: Nullable::null(),
                        preview_only: false,
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("workspace.create succeeds"),
        );
        workspaces.push(
            created
                .workspace
                .0
                .expect("a creation returns the workspace")
                .workspace_id,
        );
    }
    let captured: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &capture_params(workspaces[0], Nullable::null(), "the work to apply"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );

    // The instant the apply's claim is taken, the environment's authority is revoked: the
    // daemon's own revocation, which withdraws every registration admitted under it.
    let controller = Arc::clone(&host.controller);
    host.controller
        .changesets()
        .service()
        .inject(Some(kr_changeset::apply::Fault {
            after_paths: usize::MAX,
            act: None,
            before_rename: None,
            before_checks: None,
            trace: None,
            after_claim: Some(Arc::new(move || {
                tokio::runtime::Handle::current().block_on(async {
                    controller
                        .revoke_authority()
                        .await
                        .expect("the revocation is recorded");
                });
            })),
            refuse_staging_record: false,
            stop: false,
            detail: String::new(),
        }));
    let outcome = control
        .mutate(
            Method::DiffApply,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &DiffApplyParams {
                change_set_id: captured.version.change_set_id,
                version: captured.version.version,
                destination: DestinationClass::SharedExisting,
                workspace_id: Nullable::some(workspaces[1]),
                expected_reference: Nullable::null(),
                // What the destination holds now, which is what the fixture wrote into it.
                affected: vec![kr_protocol::changeset::AffectedVersion {
                    path: "README.md".to_owned(),
                    expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(
                        b"changed after the commit\n",
                    )),
                    expected_index_object_id: Nullable::null(),
                    expected_index_mode: Nullable::null(),
                    check_index: false,
                }],
                paths: vec!["README.md".to_owned()],
                preflight_only: false,
                acknowledged_limitations: kr_changeset::apply::limitations(
                    DestinationClass::SharedExisting,
                ),
            },
        )
        .await
        .expect("the call reaches the daemon");
    host.controller.changesets().service().inject(None);

    let refusal = failure(outcome);
    assert_eq!(
        refusal.code,
        ErrorCode::PermissionDenied,
        "the refusal is the admission's: {}",
        refusal.message
    );
    assert!(
        refusal.message.contains("withdrawn"),
        "the daemon's own sentence reaches the caller: {}",
        refusal.message
    );
    // Nothing of the destination was touched: the claim was taken, and the reading this apply
    // takes of its destination is the first thing the store refuses.
    assert_eq!(
        std::fs::read(host.work().join("destination").join("README.md"))
            .expect("the destination's own file"),
        b"changed after the commit\n",
        "the destination is exactly as it was"
    );

    host.clients.abort();
}

/// The output of installed Git in `directory`, for the values a case reads back.
fn git_output(directory: &Path, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("LC_ALL", "C")
        .output()
        .expect("installed Git runs");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository adopted by the daemon, with a second commit on `main` to move the reference
/// between, and the workspace over it and a version captured from it.
///
/// Returns the path, the two commits (the older first) and the version to apply.
async fn adopted_repository_with_two_commits(
    host: &Host,
    control: &mut LocalClient,
    name: &str,
) -> (
    PathBuf,
    [String; 2],
    kr_protocol::ids::WorkspaceId,
    ChangesetCaptureResult,
) {
    let path = repository(host.work(), name);
    git_raw(
        &path,
        ["commit", "--allow-empty", "-m", "the second commit"],
    );
    let older = git_output(&path, &["rev-parse", "HEAD~1"]);
    let newer = git_output(&path, &["rev-parse", "HEAD"]);
    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination(name),
                    label: name.to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: name.to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let captured: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &capture_params(workspace, Nullable::null(), "the work to apply"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );
    (path, [older, newer], workspace, captured)
}

/// The request to move `main` from `old` to `new` in `workspace`.
fn moving_main(
    captured: &ChangesetCaptureResult,
    workspace: kr_protocol::ids::WorkspaceId,
    old: &str,
    new: &str,
) -> DiffApplyParams {
    DiffApplyParams {
        change_set_id: captured.version.change_set_id,
        version: captured.version.version,
        destination: DestinationClass::VersionedReference,
        workspace_id: Nullable::some(workspace),
        expected_reference: Nullable::some(kr_protocol::changeset::ExpectedReference {
            name: "refs/heads/main".to_owned(),
            expected_old_value: Nullable::some(old.to_owned()),
            new_value: Nullable::some(new.to_owned()),
        }),
        affected: Vec::new(),
        paths: Vec::new(),
        preflight_only: false,
        acknowledged_limitations: Vec::new(),
    }
}

/// KR-REQ-14.27 and KR-REQ-23.44: a versioned reference moves through the daemon, the same action
/// asked again is answered from its record and moves nothing, and a new action with the same
/// request finds the reference moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_versioned_reference_moves_through_the_daemon_and_a_repeat_is_answered_from_its_record() {
    let host = host().await;
    let mut control = client(&host).await;
    let (path, [older, newer], workspace, captured) =
        adopted_repository_with_two_commits(&host, &mut control, "moves").await;

    let action = ActionId::new(kr_ipc::new_uuid());
    let params = moving_main(&captured, workspace, &newer, &older);
    let first: DiffApplyResult = typed(
        &control
            .mutate(
                Method::DiffApply,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the reference moves"),
    );
    assert_eq!(first.outcome, Nullable::some(ApplyOutcomeClass::Applied));
    assert_eq!(
        git_output(&path, &["rev-parse", "refs/heads/main"]),
        older,
        "the reference holds the object the request named"
    );

    // The same action again is answered from the record of the first. The request would now be a
    // conflict, so an answer that equals the first was not made by asking the reference again.
    let repeat: DiffApplyResult = typed(
        &control
            .mutate(
                Method::DiffApply,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered"),
    );
    assert_eq!(repeat, first, "the answer is the one the first request got");
    assert_eq!(
        git_output(&path, &["rev-parse", "refs/heads/main"]),
        older,
        "and the repeat moved nothing"
    );

    // A new action with the same request finds the reference moved, which is a conflict.
    let conflict = failure(
        control
            .mutate(
                Method::DiffApply,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(conflict.code, ErrorCode::DraftConflict, "{conflict:?}");

    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-23.44: authority withdrawn after the claim stops a reference move, and the answer is the
/// daemon's own.
///
/// The environment's authority is revoked the instant the apply's claim is taken. The reference is
/// the only thing the apply would have changed, and it holds what it held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn authority_revoked_after_the_claim_stops_a_reference_move_through_the_daemon() {
    let host = host().await;
    let mut control = client(&host).await;
    let (path, [older, newer], workspace, captured) =
        adopted_repository_with_two_commits(&host, &mut control, "revoked").await;

    let controller = Arc::clone(&host.controller);
    host.controller
        .changesets()
        .service()
        .inject(Some(kr_changeset::apply::Fault {
            after_paths: usize::MAX,
            act: None,
            before_rename: None,
            before_checks: None,
            trace: None,
            after_claim: Some(Arc::new(move || {
                tokio::runtime::Handle::current().block_on(async {
                    controller
                        .revoke_authority()
                        .await
                        .expect("the revocation is recorded");
                });
            })),
            refuse_staging_record: false,
            stop: false,
            detail: String::new(),
        }));
    let outcome = control
        .mutate(
            Method::DiffApply,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &moving_main(&captured, workspace, &newer, &older),
        )
        .await
        .expect("the call reaches the daemon");
    host.controller.changesets().service().inject(None);

    let refusal = failure(outcome);
    assert_eq!(
        refusal.code,
        ErrorCode::PermissionDenied,
        "the refusal is the admission's: {}",
        refusal.message
    );
    assert!(
        refusal.message.contains("withdrawn"),
        "the daemon's own sentence reaches the caller: {}",
        refusal.message
    );
    assert_eq!(
        git_output(&path, &["rev-parse", "refs/heads/main"]),
        newer,
        "the reference holds what it held"
    );

    host.clients.abort();
    let _ = host.clients.await;
}

/// A second connection to the change-set store, for a case that puts a fault in it.
fn beside_the_store(host: &Host) -> rusqlite::Connection {
    let store = kr_changeset::ChangeSetService::root_of(&host._temp.environment())
        .join(kr_changeset::store::STORE_FILE_NAME);
    let connection = rusqlite::Connection::open(store).expect("opens the change-set store");
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    connection
}

/// A capture of a workspace the host does not hold. Its service refuses it for that, once the
/// record of the action has been looked for.
fn a_capture_of_no_workspace() -> ChangesetCaptureParams {
    capture_params(
        kr_protocol::ids::WorkspaceId::new(kr_protocol::scalars::Uuid::from_bytes([0x5c; 16])),
        Nullable::null(),
        "",
    )
}

/// KR-REQ-09.09: a change-set action whose record of actions cannot be read is told that what
/// became of it is not known, and not a transient word, which says nothing took effect: a repeat of
/// an action that ran cannot be told from a first action when the record cannot be read. Once the
/// record can be read the action is decided as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_set_action_whose_record_cannot_be_read_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let store = beside_the_store(&host);
    store
        .execute_batch("ALTER TABLE actions RENAME TO actions_aside;")
        .expect("the records cannot be read");
    let told = failure(
        control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &a_capture_of_no_workspace(),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute_batch("ALTER TABLE actions_aside RENAME TO actions;")
        .expect("the records can be read again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    let decided = failure(
        control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(host.environment_id),
                &a_capture_of_no_workspace(),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_ne!(
        decided.code,
        ErrorCode::OutcomeUnknown,
        "the action is decided once its record can be read: {decided:?}"
    );
    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-09.09: the same where the service looks again for the record, after the door found none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_set_action_whose_record_cannot_be_read_by_the_service_is_told_the_outcome_is_unknown()
 {
    let host = host().await;
    let mut control = client(&host).await;
    let environment_id = host.environment_id;
    let store = beside_the_store(&host);

    let (arrived, go) = host.controller.pause_retained_lookup();
    let sending = tokio::spawn(async move {
        control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &a_capture_of_no_workspace(),
            )
            .await
    });
    arrived.await.expect("the mutation has looked for a record");
    store
        .execute_batch("ALTER TABLE actions RENAME TO actions_aside;")
        .expect("the records cannot be read");
    let _ = go.send(());
    let told = sending.await.expect("the mutation ran");
    store
        .execute_batch("ALTER TABLE actions_aside RENAME TO actions;")
        .expect("the records can be read again");
    let told = failure(told.expect("the call reaches the daemon"));
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-09.09, an apply's deferred claim: an apply whose preflight passes and that meets the
/// claim another copy of its action made an instant before its own is told that what became of the
/// action is not known only under the authority it arrived under, asked with that answer in hand.
/// The other copy makes its claim inside the apply's own claim write, which a trigger of the store
/// arranges, so the door's look cannot have found it. The control: with nothing owed the apply is
/// told so and moves nothing. A fence that lands once the apply has the answer stops it: the caller
/// is told that what became of the action is not shown, which is not the claim's word and not the
/// fence's, the refusal of the authority being a definite word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_that_loses_its_claim_to_another_copy_is_told_so_only_under_its_authority() {
    let host = host().await;
    let mut control = client(&host).await;
    let (path, [older, newer], workspace, captured) =
        adopted_repository_with_two_commits(&host, &mut control, "claim-lost").await;
    let params = moving_main(&captured, workspace, &newer, &older);
    let environment_id = host.environment_id;
    let store = beside_the_store(&host);
    // From here every claim a copy writes meets another copy's claim for the same request, made an
    // instant before: the door's look has already found nothing.
    store
        .execute_batch(
            "CREATE TRIGGER another_copy_claims_first BEFORE INSERT ON actions
             WHEN NEW.result IS NULL AND NEW.error_code IS NULL
             BEGIN
                 INSERT OR IGNORE INTO actions (actor_id, action_id, method, payload_digest,
                                                result, error_code, error_detail, recorded_at_ms)
                 VALUES (NEW.actor_id, NEW.action_id, NEW.method, NEW.payload_digest,
                         NULL, NULL, NULL, 1);
             END;",
        )
        .expect("another copy is made to claim first");

    let told = failure(
        control
            .mutate(
                Method::DiffApply,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert_eq!(
        git_output(&path, &["rev-parse", "refs/heads/main"]),
        newer,
        "an apply that lost its claim moved nothing"
    );

    // The pause fires once, at the door's own look first. The apply is let through it, and the
    // next stop is the service's check with the answer in hand, where the fence lands.
    let (looked, goes_on) = host.controller.pause_retained_lookup();
    let mut late = tokio::spawn(async move {
        control
            .mutate(
                Method::DiffApply,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(30), looked)
        .await
        .expect("the apply reaches the door's look")
        .expect("the pause is armed");
    let (answered, release) = host.controller.pause_retained_lookup();
    goes_on.send(()).expect("the apply goes on");
    tokio::select! {
        reached = tokio::time::timeout(std::time::Duration::from_secs(30), answered) => {
            reached
                .expect("the apply reaches the place it is stopped at")
                .expect("the pause is armed");
        }
        outcome = &mut late => panic!(
            "the apply was answered without the check being asked with the answer in hand: \
             {outcome:?}"
        ),
    }
    host.controller.hold_fence(true);
    release.send(()).expect("the apply goes on");
    let outcome = late.await.expect("the apply finishes");
    host.controller.hold_fence(false);
    let refused = failure(outcome.expect("the call reaches the daemon"));
    assert_eq!(refused.code, ErrorCode::OutcomeUnknown, "{refused:?}");
    assert_ne!(
        refused.message, told.message,
        "the caller is not told what the claim said: {refused:?}"
    );
    assert_eq!(
        refused.message,
        kr_controller::error::ControllerError::outcome_not_shown()
            .to_protocol_error()
            .message,
        "the caller is told that what became of the action is not shown: {refused:?}"
    );
    assert_eq!(
        git_output(&path, &["rev-parse", "refs/heads/main"]),
        newer,
        "the refused apply moved nothing"
    );
    store
        .execute_batch("DROP TRIGGER another_copy_claims_first;")
        .expect("the store is whole again");
    host.clients.abort();
    let _ = host.clients.await;
}

/// KR-REQ-09.09, 09.12: the result of a capture whose effect has run is told only while the
/// authority it ended with stands. A fence this host comes to owe once the route has answered keeps
/// the version from the caller, who is told that what became of the action is not shown; the
/// version stands, and the same request asked once the fence is gone is answered with the version
/// the first attempt captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_captured_is_not_shown_when_a_fence_lands_after_the_route_answers_and_the_version_stands()
 {
    let host = host().await;
    let mut control = client(&host).await;
    let _source = repository(host.work(), "source");
    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &ProjectAdoptParams {
                    destination: host.destination("source"),
                    label: "source".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the user's own tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let environment_id = host.environment_id;
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = capture_params(workspace, Nullable::null(), "taken under a fence");

    let (arrived, release) = host.controller.pause_after_a_route_answers();
    let telling = tokio::spawn({
        let params = params.clone();
        async move {
            let told = control
                .mutate(
                    Method::ChangesetCapture,
                    action,
                    ActionTarget::environment(environment_id),
                    &params,
                )
                .await;
            (control, told)
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived)
        .await
        .expect("the route answers")
        .expect("the pause is armed");
    host.controller.hold_fence(true);
    release.send(()).expect("the door goes on");
    let (mut control, told) = telling.await.expect("the door tells it");
    host.controller.hold_fence(false);
    let told = failure(told.expect("the call reaches the daemon"));
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "what is told is that what became of the action is not shown: {told:?}"
    );

    let captured: ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                action,
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the same request is answered once the fence is gone"),
    );
    let read: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: captured.version.change_set_id,
                    version: Nullable::some(captured.version.version),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        read.version.content_digest, captured.version.content_digest,
        "the version the first attempt captured stands"
    );
    // A capture that names no change set makes one, so a repeat that captured again would have left
    // a second: the workspace holds the one the first attempt made.
    let held = host
        .controller
        .changesets()
        .service()
        .newest_versions_after(&std::collections::BTreeMap::new())
        .expect("the change set store reads");
    assert_eq!(
        held.len(),
        1,
        "the repeat was answered from the first capture and made no change set of its own"
    );
    host.clients.abort();
    let _ = host.clients.await;
}
