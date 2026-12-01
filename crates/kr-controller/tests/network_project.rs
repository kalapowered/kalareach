//! The project and workspace methods over the network path.
//!
//! What these demonstrate, for the paired-device ingress.
//! The registry admits a device to all ten methods, and the grant is what it is additionally held
//! to.
//!
//! `project.init`, `project.clone`, `project.adopt`, `workspace.create` and `workspace.remove`
//! each run the Git program, and one rule decides all five at the door: a host that has proved it
//! confines what that program reads (on Linux, inside one boundary the project service builds for
//! a caller bounded by a grant) serves them to a device, inside the locations the owner authorised
//! for the device's grant and nowhere else; any other host refuses them with one sentence. The
//! owner's own path is untouched. The four reads answer a device and the owner alike for the same
//! subject, narrowed to what the grant admits, and a device that submits its own action again is
//! given the answer its first submission produced rather than the answer performing it now would
//! give.
//!
//! The tests that need a host that proves the boundary say so by name when theirs does not, and
//! count as not run there. The refusals run on every host, holding the daemon as one that did not
//! prove it.
//!
//! No worker is started here. A project acts on a repository rather than on a session, so the
//! daemon answers all ten itself; the repositories are real ones built with installed Git in a
//! temporary directory on the internal disk.

mod net_support;

use std::path::{Path, PathBuf};

use kr_client::error::ClientError;
use kr_client::session::Session;
use kr_crypto::keys::DeviceKeys;
use kr_ipc::client::LocalClient;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::project::{
    AdoptionFlow, CloneSource, DestinationRequest, InclusionChoice, InclusionPolicy,
    IsolationMechanism, OperationState, ProjectAdoptParams, ProjectAdoptResult, ProjectCloneParams,
    ProjectCloneResult, ProjectInitParams, ProjectInitResult, ProjectListParams, ProjectListResult,
    ProjectOperationCancelParams, ProjectOperationCancelResult, ProjectReadParams,
    ProjectReadResult, RemoteSpecification, RemoteTransport, RetentionPolicy,
    WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceKind, WorkspaceListParams,
    WorkspaceListResult, WorkspaceReadParams, WorkspaceReadResult, WorkspaceRemoveParams,
    WorkspaceRemoveResult,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable};
use net_support::Host;

/// The rights a device needs to reach every project and workspace method.
const PROJECT_RIGHTS: &[ActionRight] = &[
    ActionRight::SessionView,
    ActionRight::ProjectCreate,
    ActionRight::WorkspaceManage,
];

/// What a device is paired with when it holds `rights`. A device that may change a working copy
/// reaches back to the start of time (moment zero, which is shown the host's own version numbers),
/// since the versions it captures and applies are read by the rule a recorded version is read by,
/// which refuses a grant whose history reaches back to no moment.
fn a_proposal_holding(rights: &[ActionRight]) -> kr_protocol::pairing::ProposedGrant {
    let mut proposal = net_support::proposal(rights);
    if rights.contains(&ActionRight::ChangesetCreate) {
        proposal.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    }
    proposal
}

/// The rights a device needs to capture a working copy, read its diff, and apply or revert a
/// version in one, beside the rights to make the working copy.
const CHANGE_RIGHTS: &[ActionRight] = &[
    ActionRight::SessionView,
    ActionRight::ProjectCreate,
    ActionRight::WorkspaceManage,
    ActionRight::ChangesetCreate,
    ActionRight::FilesRead,
    ActionRight::FilesApplyDiff,
];

/// The whole of what a device is told when it asks for a repository operation on a host that
/// cannot confine what the Git program reads.
///
/// Compared in full rather than by substring: an addition to this message would be a disclosure,
/// and a change to its final clause would be a change of posture. Only the check before dispatch
/// produces it, so a test that sees exactly this has established that nothing was dispatched.
const REFUSAL: &str = "this host cannot confine what the Git program reads to the directories \
                       the owner authorised, so it does not run that program for a paired device";

/// Holds the host as one that did not prove Git's reads confined, which is the state of every host
/// but a Linux one that proved it: the five repository operations are refused at the door.
fn as_unqualified(host: &Host) {
    host.controller()
        .hold_qualification_for_tests(kr_project::service::Qualification::refused(
            kr_project::service::Refusal::Invocation,
            "a host this test holds as one that did not qualify",
        ));
}

/// The message a refusal carried, without the code the client renders in front of it.
fn said(error: &ClientError) -> String {
    let rendered = error.to_string();
    rendered
        .split_once(": ")
        .map_or(rendered.clone(), |(_, message)| message.to_owned())
}

/// Whether a refusal carries none of this host's own words: a refusal that came out of a service
/// reaches a device as its class and length.
fn withheld(error: &ClientError) -> bool {
    said(error).starts_with("[message withheld, ")
}

/// How long a mutation asks for. A clone reaches the filesystem and a materialisation copies it.
const LIFETIME: DurationMs = DurationMs::new(120_000);

/// How many case bodies of this file run at once. Every case takes a place before it starts its
/// daemon.
///
/// The cases are threads of one process and each starts a daemon of its own. The Git invocations a
/// daemon runs for a request fork that process, and while the kernel copies the process's memory
/// map it holds the map against every other thread of the process, for longer the more daemons and
/// threads the process holds. Each invocation also writes three lines to the daemon's record of its
/// temporary directories, each synchronised to the disk under one lock the whole process shares, so
/// a busy disk holds every daemon behind the one that writes. With all the cases running at once,
/// as the standard harness runs them on a machine with many processors, a mutation could outlast the
/// daemon's bound on an effect. A few at a time keep the forks and that lock's queue short, so the
/// cases do not crowd the disk they wait on. The daemons are also given a long wait for an effect
/// ([`Host::start_holding_effects`], ten minutes), so the daemon's own bound does not end a slow
/// case.
///
/// The first limit on a mutation's effect is two minutes. A mutation asks for [`LIFETIME`], and
/// the host refuses one whose effect has not begun by the deadline it accepted it under, which is
/// at most that long after it received it. A raw device (`net_support::RawDevice`) stops waiting
/// for an answer after two minutes as well. A stall of the disk that outlasts that still ends a
/// case.
///
/// On a quiet disk a case alone takes a few seconds. The places count case bodies and nothing
/// else: the tasks a stopped daemon leaves behind and the effects a failed case abandons can
/// overlap the case that follows. A case that never ends keeps its place until the process does, so
/// four of them stop the cases after them from starting.
const CASES_AT_ONCE: usize = 4;

static PLACES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(CASES_AT_ONCE);

/// Waits for a place among the cases that run at once.
///
/// The place is the permit this returns, so a case binds it to a local that lives to the end of its
/// body: a permit dropped at once gives the place back at once.
async fn take_a_place() -> tokio::sync::SemaphorePermit<'static> {
    PLACES.acquire().await.expect("the places are never closed")
}

fn typed<T: kr_protocol::wire::WireMessage>(value: &ParamsValue) -> T {
    value.to_typed().expect("a result of the declared shape")
}

fn destination(host: &Host, name: &str) -> DestinationRequest {
    DestinationRequest {
        environment_id: host.environment_id,
        parent: kr_protocol::project::DestinationParent::Host {
            path: host.work().display().to_string(),
        },
        name: name.to_owned(),
    }
}

/// Runs one read on the owner's own socket.
async fn locally<P, R>(control: &mut LocalClient, method: Method, params: &P) -> R
where
    P: serde::Serialize + ?Sized,
    R: kr_protocol::wire::WireMessage,
{
    typed(
        &control
            .request(method, params)
            .await
            .expect("the call reaches the daemon")
            .unwrap_or_else(|error| panic!("{} succeeds locally: {error}", method.as_str())),
    )
}

/// Runs one mutation on the owner's own socket, and returns whatever the daemon answered.
async fn local_mutation<P>(
    control: &mut LocalClient,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> std::result::Result<ParamsValue, ProtocolError>
where
    P: serde::Serialize + ?Sized,
{
    control
        .mutate(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment_id),
            params,
        )
        .await
        .expect("the call reaches the daemon")
}

/// Runs one mutation over the network, and returns whatever the daemon answered.
async fn remote_mutation<P>(
    session: &Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> std::result::Result<ParamsValue, ClientError>
where
    P: serde::Serialize + ?Sized,
{
    session
        .mutate(
            method,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            params,
            LIFETIME,
        )
        .await
        .map(|settled| {
            settled
                .result()
                .cloned()
                .expect("a project mutation answers with its result")
        })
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

/// A repository with one commit and a dirty file.
fn repository(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).expect("a directory for the repository");
    git_raw(&path, ["init", "--initial-branch=main"]);
    std::fs::write(path.join("README.md"), "a repository\n").expect("a tracked file");
    git_raw(&path, ["add", "-A"]);
    git_raw(&path, ["commit", "-m", "the first commit"]);
    std::fs::write(path.join("README.md"), "changed after the commit\n").expect("a dirty file");
    path
}

fn workspace_params(
    host: &Host,
    project: kr_protocol::ids::ProjectRepositoryId,
    name: &str,
) -> WorkspaceCreateParams {
    WorkspaceCreateParams {
        project_repository_id: project,
        label: name.to_owned(),
        kind: WorkspaceKind::Isolated,
        isolation: Nullable::some(IsolationMechanism::GitWorktree),
        policy: InclusionPolicy {
            dirty_files: InclusionChoice::Include,
            untracked_files: InclusionChoice::Exclude,
            submodules: InclusionChoice::Exclude,
            binary_files: InclusionChoice::Exclude,
            generated_artefacts: InclusionChoice::Exclude,
        },
        base_revision: Nullable::null(),
        base_change_set_id: Nullable::null(),
        destination: Nullable::some(destination(host, name)),
        preview_only: false,
    }
}

/// KR-REQ-23.42 and KR-REQ-23.43: every method a device may reach answers it and the owner alike.
///
/// The owner runs all ten. A device runs the four reads and the cancellation, which is everything
/// this host serves it while it cannot check a device's authority over a destination or a source;
/// the other five are the next test. Each read is asked on both doors for the same subject and the
/// two answers compared, because the answer must not depend on which door asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn every_project_method_a_device_may_reach_answers_it_and_the_owner_alike() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let (_device, session) = net_support::paired_device(&host, &owner, PROJECT_RIGHTS).await;
    let source = repository(host.work(), "source");

    // The owner performs the five creations and the two workspace mutations.
    let initialised: ProjectInitResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectInit,
            &ProjectInitParams {
                destination: destination(&host, "fresh"),
                label: "fresh".to_owned(),
                initial_branch: Nullable::some("main".to_owned()),
            },
        )
        .await
        .expect("project.init succeeds locally"),
    );
    assert_eq!(initialised.operation.state, OperationState::Completed);
    let cloned: ProjectCloneResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectClone,
            &ProjectCloneParams {
                destination: destination(&host, "cloned"),
                label: "cloned".to_owned(),
                source: CloneSource::Remote {
                    remote: RemoteSpecification {
                        remote_name: "origin".to_owned(),
                        transport: RemoteTransport::LocalPath,
                        url: source.display().to_string(),
                        provider: String::new(),
                        credential_broker: String::new(),
                    },
                },
            },
        )
        .await
        .expect("project.clone succeeds locally"),
    );
    assert_eq!(cloned.operation.state, OperationState::Completed);
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds locally"),
    );
    let project = adopted.project.project_repository_id;
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("workspace.create succeeds locally"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace");
    assert_eq!(
        std::fs::read_to_string(host.work().join("review/README.md"))
            .expect("the workspace is there"),
        "changed after the commit\n"
    );

    // The four reads, on both doors, for the same subject.
    let list_params = ProjectListParams {
        environment_id: host.environment_id,
    };
    let owner_list: ProjectListResult =
        locally(&mut control, Method::ProjectList, &list_params).await;
    let device_list: ProjectListResult = session
        .read(Method::ProjectList, &list_params)
        .await
        .expect("project.list is served to the device");
    let mut owner_list = owner_list;
    assert_eq!(owner_list.projects.len(), 3);
    assert!(
        owner_list.projects.iter().any(|project| project
            .remote
            .0
            .as_ref()
            .is_some_and(|remote| remote.transport == RemoteTransport::LocalPath)),
        "a repository was cloned from a place on the host"
    );
    for project in &mut owner_list.projects {
        withhold_the_place(&mut project.display_path);
        withhold_the_source(&mut project.remote);
    }
    assert_eq!(
        owner_list, device_list,
        "project.list is the same answer on both ingresses, but for the places a device is not given"
    );

    let read_params = ProjectReadParams {
        project_repository_id: project,
    };
    let owner_read: ProjectReadResult =
        locally(&mut control, Method::ProjectRead, &read_params).await;
    let device_read: ProjectReadResult = session
        .read(Method::ProjectRead, &read_params)
        .await
        .expect("project.read is served to the device");
    let mut owner_read = owner_read;
    withhold_the_place(&mut owner_read.project.display_path);
    withhold_the_source(&mut owner_read.project.remote);
    for workspace in &mut owner_read.workspaces {
        withhold_the_place(&mut workspace.display_path);
    }
    if let Some(operation) = owner_read.operation.0.as_mut() {
        withhold_the_source(&mut operation.remote);
        operation
            .retained_staging_paths
            .iter_mut()
            .chain(&mut operation.removed_staging_paths)
            .for_each(withhold_the_place);
    }
    assert_eq!(
        owner_read, device_read,
        "project.read is the same answer on both ingresses, but for the places a device is not given"
    );
    assert_eq!(device_read.project.label, "source");

    let list_params = WorkspaceListParams {
        environment_id: host.environment_id,
        project_repository_id: Nullable::some(project),
    };
    let owner_list: WorkspaceListResult =
        locally(&mut control, Method::WorkspaceList, &list_params).await;
    let device_list: WorkspaceListResult = session
        .read(Method::WorkspaceList, &list_params)
        .await
        .expect("workspace.list is served to the device");
    let mut owner_list = owner_list;
    assert_eq!(owner_list.workspaces.len(), 1);
    for workspace in &mut owner_list.workspaces {
        withhold_the_place(&mut workspace.display_path);
    }
    assert_eq!(
        owner_list, device_list,
        "workspace.list is the same answer on both ingresses, but for the places a device is not given"
    );

    let read_params = WorkspaceReadParams {
        workspace_id: workspace.workspace_id,
    };
    let owner_read: WorkspaceReadResult =
        locally(&mut control, Method::WorkspaceRead, &read_params).await;
    let device_read: WorkspaceReadResult = session
        .read(Method::WorkspaceRead, &read_params)
        .await
        .expect("workspace.read is served to the device");
    let mut owner_read = owner_read;
    withhold_the_place(&mut owner_read.workspace.display_path);
    assert_eq!(
        owner_read, device_read,
        "workspace.read is the same answer on both ingresses, but for the places a device is not given"
    );

    // `project.operation.cancel` reaches a device, and section 23 puts it under the resource
    // owner's authority: the operation is the resource, and one the owner started is not the
    // device's to stop. So the device reaches the method and is refused the owner's work.
    let refused = remote_mutation(
        &session,
        host.environment_id,
        Method::ProjectOperationCancel,
        &ProjectOperationCancelParams {
            operation_action_id: cloned.operation.action_id,
            through_location_id: Nullable(None),
        },
    )
    .await
    .expect_err("an operation another actor started is not this device's to stop");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    let cancelled: ProjectOperationCancelResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectOperationCancel,
            &ProjectOperationCancelParams {
                operation_action_id: cloned.operation.action_id,
                through_location_id: Nullable(None),
            },
        )
        .await
        .expect("the owner cancels its own finished work"),
    );
    assert_eq!(cancelled.operation.state, OperationState::Completed);

    // And the owner removes the working copy it made.
    let removed: WorkspaceRemoveResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceRemove,
            &WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            },
        )
        .await
        .expect("workspace.remove succeeds locally"),
    );
    assert!(removed.working_files_removed);

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: an unbounded grant is refused by the same rule, and the owner is
/// unaffected.
///
/// The companion to the bounded case: what a grant bounds makes no difference, because the rule is
/// about running the Git program rather than about what the grant names. The second half is the one
/// that matters most here — the owner's own creation and removal still work while the device's are
/// refused, which is the posture this product has always had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn an_unbounded_grant_is_refused_by_the_same_rule_and_the_owner_is_unaffected() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    as_unqualified(&host);
    let mut control = host.client().await;
    let (_device, session) = net_support::paired_device(&host, &owner, PROJECT_RIGHTS).await;
    let source = repository(host.work(), "source");

    // The owner builds a repository and a workspace, so the two workspace mutations name real
    // subjects and the refusal is about the authority rather than about the subject.
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds locally"),
    );
    let project = adopted.project.project_repository_id;
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("workspace.create succeeds locally"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace");

    for (method, params) in [
        (
            Method::ProjectInit,
            ParamsValue::from_typed(&ProjectInitParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                initial_branch: Nullable::null(),
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectClone,
            ParamsValue::from_typed(&ProjectCloneParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                source: CloneSource::Remote {
                    remote: RemoteSpecification {
                        remote_name: "origin".to_owned(),
                        transport: RemoteTransport::LocalPath,
                        url: source.display().to_string(),
                        provider: String::new(),
                        credential_broker: String::new(),
                    },
                },
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectAdopt,
            ParamsValue::from_typed(&ProjectAdoptParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            })
            .expect("encodes"),
        ),
        (
            Method::WorkspaceCreate,
            ParamsValue::from_typed(&workspace_params(&host, project, "never")).expect("encodes"),
        ),
        (
            Method::WorkspaceRemove,
            ParamsValue::from_typed(&WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            })
            .expect("encodes"),
        ),
    ] {
        let refused = remote_mutation(&session, host.environment_id, method, &params)
            .await
            .unwrap_err();
        assert_eq!(
            refused.code(),
            ErrorCode::PermissionDenied,
            "{} is refused to an unbounded device",
            method.as_str()
        );
        assert_eq!(
            said(&refused),
            REFUSAL,
            "the refusal gives the one reason and no other"
        );
    }
    assert!(
        !host.work().join("never").exists(),
        "a refused creation created nothing"
    );
    assert!(
        host.work().join("review/README.md").is_file(),
        "and a refused removal removed nothing"
    );

    // The owner's own path is unchanged: it still creates and removes.
    let initialised: ProjectInitResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectInit,
            &ProjectInitParams {
                destination: destination(&host, "fresh"),
                label: "fresh".to_owned(),
                initial_branch: Nullable::some("main".to_owned()),
            },
        )
        .await
        .expect("project.init succeeds locally"),
    );
    assert_eq!(initialised.operation.state, OperationState::Completed);
    let removed: WorkspaceRemoveResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceRemove,
            &WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            },
        )
        .await
        .expect("workspace.remove succeeds locally"),
    );
    assert!(removed.working_files_removed);

    // And the device still reads.
    let listed: ProjectListResult = session
        .read(
            Method::ProjectList,
            &ProjectListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("project.list is served to the device");
    assert_eq!(listed.projects.len(), 2);

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: a device is refused every repository operation on a host that
/// cannot confine what Git reads, by one rule.
///
/// The five operations each run the Git program. A host bounds every name **it** resolves to an
/// opened directory handle, and bounds what Git reaches once Git is running only where it has
/// proved it can. A host that has not does not start that program for a paired device, whatever
/// the device's grant says, and a grant that names `project.create` or `workspace.manage` still
/// reaches no repository operation there.
///
/// The refusal carries one sentence, and the assertion is on that exact sentence rather than on the
/// code alone: only the door produces it, so a test that sees it has established that nothing was
/// dispatched, rather than that some later filesystem or Git step happened to fail. What the owner
/// can see afterwards says the same thing from the other side: no repository, no working copy and
/// no directory appeared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_is_refused_all_five_repository_methods() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    as_unqualified(&host);
    let mut control = host.client().await;
    let device = net_support::Device::create().await;
    let mut proposal = net_support::proposal(PROJECT_RIGHTS);
    // The widest grant this host issues for these rights, bounded to this environment: if even
    // this reaches nothing, no narrower grant does.
    proposal.environment_selector = kr_protocol::grant::EnvironmentSelector::These {
        environment_ids: [host.environment_id].into_iter().collect(),
    };
    let record = net_support::pair_with(&host, &device, &owner, proposal).await;
    let session = net_support::connect(&host, &device, &record).await;
    let source = repository(host.work(), "source");

    // The owner adopts a repository and takes a working copy of it, so the two workspace methods
    // name subjects that really exist: the refusal is about the operation, not about the subject.
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("the owner adopts its own checkout"),
    );
    let project = adopted.project.project_repository_id;
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("the owner takes a working copy"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;

    let refusals: Vec<(Method, ParamsValue)> = vec![
        (
            Method::ProjectInit,
            ParamsValue::from_typed(&ProjectInitParams {
                destination: destination(&host, "fresh"),
                label: "fresh".to_owned(),
                initial_branch: Nullable::some("main".to_owned()),
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectClone,
            ParamsValue::from_typed(&ProjectCloneParams {
                destination: destination(&host, "cloned"),
                label: "cloned".to_owned(),
                source: CloneSource::Remote {
                    remote: RemoteSpecification {
                        remote_name: "origin".to_owned(),
                        transport: RemoteTransport::LocalPath,
                        url: source.display().to_string(),
                        provider: String::new(),
                        credential_broker: String::new(),
                    },
                },
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectAdopt,
            ParamsValue::from_typed(&ProjectAdoptParams {
                destination: destination(&host, "second"),
                label: "second".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            })
            .expect("encodes"),
        ),
        (
            Method::WorkspaceCreate,
            ParamsValue::from_typed(&workspace_params(&host, project, "device")).expect("encodes"),
        ),
        (
            Method::WorkspaceRemove,
            ParamsValue::from_typed(&WorkspaceRemoveParams {
                workspace_id: workspace,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            })
            .expect("encodes"),
        ),
    ];

    for (method, params) in refusals {
        let error = remote_mutation(&session, host.environment_id, method, &params)
            .await
            .expect_err("a device reaches no repository operation");
        assert_eq!(
            error.code(),
            ErrorCode::PermissionDenied,
            "{} is refused as an authority failure",
            method.as_str()
        );
        assert_eq!(
            said(&error),
            REFUSAL,
            "{} is refused by the one rule rather than by a later failure",
            method.as_str()
        );
    }

    // Nothing was dispatched, so nothing exists: the owner still sees exactly what it made.
    let listed: ProjectListResult = locally(
        &mut control,
        Method::ProjectList,
        &ProjectListParams {
            environment_id: host.environment_id,
        },
    )
    .await;
    assert_eq!(listed.projects.len(), 1);
    assert_eq!(
        listed.projects[0].project_repository_id, project,
        "and it is the one the owner adopted, not a replacement"
    );
    for name in ["fresh", "cloned", "second", "device"] {
        assert!(
            !host.work().join(name).exists(),
            "{name} is a destination a refused request named, so nothing made it"
        );
    }
    let workspaces: WorkspaceListResult = locally(
        &mut control,
        Method::WorkspaceList,
        &WorkspaceListParams {
            environment_id: host.environment_id,
            project_repository_id: Nullable::null(),
        },
    )
    .await;
    assert_eq!(
        workspaces.workspaces.len(),
        1,
        "the owner's working copy is still there, so the removal never began"
    );
    assert_eq!(
        workspaces.workspaces[0].workspace_id, workspace,
        "and it is the same working copy, by identity"
    );
    assert!(
        host.work().join("review/README.md").is_file(),
        "whose files a refused removal left alone"
    );

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: A device with a grant for another environment or session sees narrowed lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_with_unadmitted_environment_or_session_sees_narrowed_lists() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let _source = repository(host.work(), "source");

    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds"),
    );
    let project = adopted.project.project_repository_id;

    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("workspace.create succeeds"),
    );
    let workspace = created.workspace.0.expect("workspace");

    let admitted_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16]));
    host.controller()
        .project()
        .service()
        .bind_session(workspace.workspace_id, admitted_session, true)
        .expect("binds session");

    // Grant bounded to a different environment and a different session
    let other_env = EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([99; 16]));
    let other_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([98; 16]));
    let device = net_support::Device::create().await;
    let mut proposal = net_support::proposal(PROJECT_RIGHTS);
    proposal.environment_selector = kr_protocol::grant::EnvironmentSelector::These {
        environment_ids: [other_env].into_iter().collect(),
    };
    proposal.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [other_session].into_iter().collect(),
    };
    let record = net_support::pair_with(&host, &device, &owner, proposal).await;
    let session = net_support::connect(&host, &device, &record).await;

    // The device asking for an unadmitted environment is refused PermissionDenied
    let refused_plist = session
        .read::<_, ProjectListResult>(
            Method::ProjectList,
            &ProjectListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_plist.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_plist
            .to_string()
            .contains("does not cover this environment")
    );

    let refused_wlist = session
        .read::<_, WorkspaceListResult>(
            Method::WorkspaceList,
            &WorkspaceListParams {
                environment_id: host.environment_id,
                project_repository_id: Nullable::null(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_wlist.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_wlist
            .to_string()
            .contains("does not cover this environment")
    );

    // A read of one subject is refused for the same reason the listing is narrowed. Otherwise a
    // narrowed listing would only hide an identifier that the read then answered for, and a
    // device that learned one another way would reach the whole record.
    let refused_pread = session
        .read::<_, kr_protocol::project::ProjectReadResult>(
            Method::ProjectRead,
            &kr_protocol::project::ProjectReadParams {
                project_repository_id: project,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_pread.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_pread
            .to_string()
            .contains("does not cover this environment"),
        "{refused_pread}"
    );
    let refused_wread = session
        .read::<_, WorkspaceReadResult>(
            Method::WorkspaceRead,
            &kr_protocol::project::WorkspaceReadParams {
                workspace_id: workspace.workspace_id,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_wread.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_wread
            .to_string()
            .contains("does not cover this environment"),
        "{refused_wread}"
    );

    session.close();
    host.stop().await;
}

/// A grant that covers the environment reads one working copy, and sees only the sessions its own
/// selector admits bound to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_read_of_one_working_copy_carries_only_the_sessions_the_grant_admits() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let _source = repository(host.work(), "bound");
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "bound"),
                label: "bound".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds"),
    );
    let project = adopted.project.project_repository_id;
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "bound-tree"),
        )
        .await
        .expect("workspace.create succeeds"),
    );
    let workspace = created.workspace.0.expect("workspace");
    let admitted_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([11; 16]));
    let hidden_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([12; 16]));
    for session_id in [admitted_session, hidden_session] {
        host.controller()
            .project()
            .service()
            .bind_session(workspace.workspace_id, session_id, true)
            .expect("binds session");
    }

    let device = net_support::Device::create().await;
    let mut proposal = net_support::proposal(PROJECT_RIGHTS);
    proposal.environment_selector = kr_protocol::grant::EnvironmentSelector::These {
        environment_ids: [host.environment_id].into_iter().collect(),
    };
    proposal.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [admitted_session].into_iter().collect(),
    };
    let record = net_support::pair_with(&host, &device, &owner, proposal).await;
    let session = net_support::connect(&host, &device, &record).await;

    let read: WorkspaceReadResult = session
        .read(
            Method::WorkspaceRead,
            &kr_protocol::project::WorkspaceReadParams {
                workspace_id: workspace.workspace_id,
            },
        )
        .await
        .expect("a working copy in an admitted environment reads");
    assert_eq!(
        read.workspace.bound_sessions,
        vec![admitted_session],
        "a read carries only the sessions the grant admits"
    );
    let project_read: kr_protocol::project::ProjectReadResult = session
        .read(
            Method::ProjectRead,
            &kr_protocol::project::ProjectReadParams {
                project_repository_id: project,
            },
        )
        .await
        .expect("the repository reads");
    assert!(
        project_read
            .workspaces
            .iter()
            .all(|summary| summary.bound_sessions == vec![admitted_session]),
        "and so does the repository's own read: {:?}",
        project_read.workspaces
    );

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: A device with an admitted environment but unadmitted session sees the workspace but narrowed bound sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_with_admitted_environment_and_unadmitted_session_sees_narrowed_bound_sessions() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let _source = repository(host.work(), "source");

    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds"),
    );
    let project = adopted.project.project_repository_id;

    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("workspace.create succeeds"),
    );
    let workspace = created.workspace.0.expect("workspace");

    let bound_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16]));
    host.controller()
        .project()
        .service()
        .bind_session(workspace.workspace_id, bound_session, true)
        .expect("binds session");

    // Grant admitting host.environment_id but a different session
    let other_session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([98; 16]));
    let device = net_support::Device::create().await;
    let mut proposal = net_support::proposal(PROJECT_RIGHTS);
    proposal.environment_selector = kr_protocol::grant::EnvironmentSelector::These {
        environment_ids: [host.environment_id].into_iter().collect(),
    };
    proposal.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [other_session].into_iter().collect(),
    };
    let record = net_support::pair_with(&host, &device, &owner, proposal).await;
    let session = net_support::connect(&host, &device, &record).await;

    let list: ProjectListResult = session
        .read(
            Method::ProjectList,
            &ProjectListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("reads");
    assert_eq!(list.projects.len(), 1);

    let ws_list: WorkspaceListResult = session
        .read(
            Method::WorkspaceList,
            &WorkspaceListParams {
                environment_id: host.environment_id,
                project_repository_id: Nullable::null(),
            },
        )
        .await
        .expect("reads");
    assert_eq!(ws_list.workspaces.len(), 1);
    assert!(
        ws_list.workspaces[0].bound_sessions.is_empty(),
        "unadmitted bound session is narrowed away"
    );

    session.close();
    host.stop().await;
}

/// A grant without session.view cannot list projects or workspaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_without_session_view_is_refused_project_and_workspace_lists() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let (_device, session) =
        net_support::paired_device(&host, &owner, &[ActionRight::ProjectCreate]).await;

    let refused_plist = session
        .read::<_, ProjectListResult>(
            Method::ProjectList,
            &ProjectListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_plist.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_plist
            .to_string()
            .contains(ActionRight::SessionView.as_str())
    );

    let refused_wlist = session
        .read::<_, WorkspaceListResult>(
            Method::WorkspaceList,
            &WorkspaceListParams {
                environment_id: host.environment_id,
                project_repository_id: Nullable::null(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_wlist.code(), ErrorCode::PermissionDenied);
    assert!(
        refused_wlist
            .to_string()
            .contains(ActionRight::SessionView.as_str())
    );

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: the grant is what a device is additionally held to.
///
/// The registry admits a paired device to all ten methods. Which of them it may actually perform
/// is the grant's answer: `project.create` for the three creations, `workspace.manage` for the
/// creation and the removal of a working copy. A grant that carries neither still reads, because
/// the reads require no right of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_reaches_only_the_project_methods_its_grant_carries() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let (_device, session) =
        net_support::paired_device(&host, &owner, &[ActionRight::SessionView]).await;

    // The owner builds a repository and a workspace for the device to be refused.
    let source = repository(host.work(), "source");
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: destination(&host, "source"),
                label: "source".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("project.adopt succeeds locally"),
    );
    let project = adopted.project.project_repository_id;
    assert!(source.join(".git").is_dir());
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut control,
            host.environment_id,
            Method::WorkspaceCreate,
            &workspace_params(&host, project, "review"),
        )
        .await
        .expect("workspace.create succeeds locally"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace");

    // The three creations need `project.create`.
    for (method, params) in [
        (
            Method::ProjectInit,
            ParamsValue::from_typed(&ProjectInitParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                initial_branch: Nullable::null(),
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectClone,
            ParamsValue::from_typed(&ProjectCloneParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                source: CloneSource::Remote {
                    remote: RemoteSpecification {
                        remote_name: "origin".to_owned(),
                        transport: RemoteTransport::LocalPath,
                        url: source.display().to_string(),
                        provider: String::new(),
                        credential_broker: String::new(),
                    },
                },
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectAdopt,
            ParamsValue::from_typed(&ProjectAdoptParams {
                destination: destination(&host, "never"),
                label: "never".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            })
            .expect("encodes"),
        ),
    ] {
        let refused = remote_mutation(&session, host.environment_id, method, &params)
            .await
            .expect_err("a grant without project.create reaches no creation");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied);
        assert!(
            refused
                .to_string()
                .contains(ActionRight::ProjectCreate.as_str()),
            "the refusal names the right the grant lacks: {refused}"
        );
    }
    assert!(
        !host.work().join("never").exists(),
        "a refused creation created nothing"
    );

    // The creation and the removal of a working copy need `workspace.manage`.
    for (method, params) in [
        (
            Method::WorkspaceCreate,
            ParamsValue::from_typed(&workspace_params(&host, project, "never")).expect("encodes"),
        ),
        (
            Method::WorkspaceRemove,
            ParamsValue::from_typed(&WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            })
            .expect("encodes"),
        ),
    ] {
        let refused = remote_mutation(&session, host.environment_id, method, &params)
            .await
            .expect_err("a grant without workspace.manage reaches neither");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied);
        assert!(
            refused
                .to_string()
                .contains(ActionRight::WorkspaceManage.as_str()),
            "the refusal names the right the grant lacks: {refused}"
        );
    }
    assert!(
        host.work().join("review/README.md").is_file(),
        "a refused removal removed nothing"
    );

    // And the reads, which need no right of their own, are served.
    let listed: ProjectListResult = session
        .read(
            Method::ProjectList,
            &ProjectListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("project.list is served to the device");
    assert_eq!(listed.projects.len(), 1);
    let read: WorkspaceReadResult = session
        .read(
            Method::WorkspaceRead,
            &WorkspaceReadParams {
                workspace_id: workspace.workspace_id,
            },
        )
        .await
        .expect("workspace.read is served to the device");
    assert_eq!(read.workspace.workspace_id, workspace.workspace_id);

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42: a project acts on a repository, and the envelope check says so on both doors.
///
/// The subject check is the daemon's own, not the ingress's: a target naming a session would
/// produce a receipt against something the effect never touched, and parameters naming another
/// environment would act somewhere the target did not name. Both doors refuse both, with the same
/// code and the same sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_envelope_naming_a_session_or_another_environment_is_refused_on_both_ingresses() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let (_device, session) = net_support::paired_device(&host, &owner, PROJECT_RIGHTS).await;

    let params = ProjectInitParams {
        destination: destination(&host, "never"),
        label: "never".to_owned(),
        initial_branch: Nullable::null(),
    };
    let names_a_session = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(SessionId::new(kr_ipc::new_uuid())),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::new(1)),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let locally_refused = control
        .mutate(
            Method::ProjectInit,
            ActionId::new(kr_ipc::new_uuid()),
            names_a_session.clone(),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a project mutation does not act on a session");
    let remotely_refused = session
        .mutate(
            Method::ProjectInit,
            names_a_session,
            None,
            &ParamsValue::empty(),
            &params,
            LIFETIME,
        )
        .await
        .expect_err("a project mutation does not act on a session");
    assert_eq!(locally_refused.code, ErrorCode::InvalidArgument);
    assert_eq!(remotely_refused.code(), ErrorCode::InvalidArgument);
    assert!(
        remotely_refused
            .to_string()
            .contains(&locally_refused.message),
        "both doors give the same sentence: {} against {remotely_refused}",
        locally_refused.message
    );

    // Parameters naming another environment than the target does.
    let elsewhere = ProjectInitParams {
        destination: DestinationRequest {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            parent: kr_protocol::project::DestinationParent::Host {
                path: host.work().display().to_string(),
            },
            name: "never".to_owned(),
        },
        label: "never".to_owned(),
        initial_branch: Nullable::null(),
    };
    let locally_refused = control
        .mutate(
            Method::ProjectInit,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &elsewhere,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("the target and the parameters have to agree");
    let remotely_refused = remote_mutation(
        &session,
        host.environment_id,
        Method::ProjectInit,
        &elsewhere,
    )
    .await
    .expect_err("the target and the parameters have to agree");
    assert_eq!(locally_refused.code, ErrorCode::InvalidArgument);
    assert_eq!(remotely_refused.code(), ErrorCode::InvalidArgument);
    assert!(
        remotely_refused
            .to_string()
            .contains(&locally_refused.message),
        "both doors give the same sentence: {} against {remotely_refused}",
        locally_refused.message
    );
    assert!(
        !host.work().join("never").exists(),
        "neither refusal created anything"
    );

    session.close();
    host.stop().await;
}

/// KR-REQ-23.42: a device's repeated project mutation is answered from its own record.
///
/// A device whose reply was lost submits the same action again. Section 9 makes that one
/// operation: the service's retained record answers it and nothing is performed twice, and an
/// identifier reused with a different payload is refused outright rather than acted on.
///
/// The action is `project.operation.cancel`, which is the one project mutation a device reaches:
/// the five that name their own destination are refused before the service sees them. It is
/// submitted against an operation that does not exist yet, so the service refuses it, and a
/// refusal is retained exactly as a result is. The owner then *creates* that operation, so
/// performing the same request now would give a different answer — section 23 puts the method
/// under the resource owner's authority and the operation is the owner's. The retry therefore
/// distinguishes the record from what performing it now would say: the record still says the
/// operation was unknown, and a fresh submission of the same request says it belongs to somebody
/// else.
///
/// What this establishes is that the caller is given its own first answer. It does not establish
/// that the service was not entered again, because the service records the first outcome and
/// hands that record back whatever a second entry produced; what keeps a second entry from
/// happening is the retained lookup that returns before the action, and this suite does not count
/// entries. A cancellation of an operation another actor owns has no effect to observe either
/// way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_repeated_project_mutation_from_a_device_is_answered_rather_than_performed_again() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();

    // The window is part of what an action is, and the host renews the one a connection holds
    // every 150 s, which the owner's calls below can take on a stalled disk. The action is
    // presented under the window it was first presented under: under a renewed one the repeat
    // would be a different action.
    let window = raw.action_window_id();

    // The operation this cancellation names does not exist yet.
    let operation_id = ActionId::new(kr_ipc::new_uuid());
    let params = ProjectOperationCancelParams {
        operation_action_id: operation_id,
        through_location_id: Nullable(None),
    };
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let target = ActionTarget::environment(host.environment_id);
    let first = raw
        .mutate_in(
            window.clone(),
            Method::ProjectOperationCancel,
            action_id,
            target.clone(),
            &params,
        )
        .await
        .expect_err("no operation carries that identifier");
    assert_ne!(first.code, ErrorCode::PermissionDenied);

    // The owner now performs the action that identifier names, so the operation exists and is the
    // owner's. Anything executed from here on gets a different answer.
    let initialised: ProjectInitResult = typed(
        &control
            .mutate(
                Method::ProjectInit,
                operation_id,
                target.clone(),
                &ProjectInitParams {
                    destination: destination(&host, "fresh"),
                    label: "fresh".to_owned(),
                    initial_branch: Nullable::some("main".to_owned()),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.init succeeds locally"),
    );
    assert_eq!(initialised.operation.action_id, operation_id);

    // A fresh submission of the same request, under an identifier of its own, is executed and
    // says what executing it now says.
    let fresh = raw
        .mutate(
            Method::ProjectOperationCancel,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &params,
        )
        .await
        .expect_err("an operation the owner started is not this device's to stop");
    assert_eq!(fresh.code, ErrorCode::PermissionDenied);
    assert_ne!(
        fresh.code, first.code,
        "the answer to executing this request has changed, which is what makes the retry a test"
    );

    // And the retry under the original identifier is the record, not another execution.
    let again = raw
        .mutate_in(
            window.clone(),
            Method::ProjectOperationCancel,
            action_id,
            target.clone(),
            &params,
        )
        .await
        .expect_err("the repeat is answered from the record the first submission wrote");
    assert_eq!(again.code, first.code);
    assert_eq!(again.message, first.message);

    // The same identifier with a different payload is a different action, and section 9 refuses it.
    let conflicting = raw
        .mutate_in(
            window,
            Method::ProjectOperationCancel,
            action_id,
            target,
            &ProjectOperationCancelParams {
                operation_action_id: ActionId::new(kr_ipc::new_uuid()),
                through_location_id: Nullable(None),
            },
        )
        .await
        .expect_err("a reused identifier carrying another request is refused");
    assert_eq!(conflicting.code, ErrorCode::IdConflict);

    raw.close();
    host.stop().await;
}

/// KR-REQ-23.42: a device recovers its own project outcome under the authority the subject needs.
///
/// Section 23 has present view authority over the subject decide whether a retained result goes
/// back. The subject of a repository mutation is a repository or an operation, not a session, so a
/// grant that carries no `session.view` at all is given its own outcome back on a repeat.
/// Demanding `session.view` for that would ask for authority over something the answer is not
/// about, and would leave a device that lost its reply unable to recover it. The operation is
/// created between the two submissions for the reason the test above gives: it makes the record
/// and another execution say different things.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_without_session_view_still_recovers_its_own_project_outcome() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[ActionRight::ProjectCreate]),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();

    // Both presentations go under the window the first is made under, as in the test above.
    let window = raw.action_window_id();
    let operation_id = ActionId::new(kr_ipc::new_uuid());
    let params = ProjectOperationCancelParams {
        operation_action_id: operation_id,
        through_location_id: Nullable(None),
    };
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let target = ActionTarget::environment(host.environment_id);
    let first = raw
        .mutate_in(
            window.clone(),
            Method::ProjectOperationCancel,
            action_id,
            target.clone(),
            &params,
        )
        .await
        .expect_err("no operation carries that identifier");
    let _: ProjectInitResult = typed(
        &control
            .mutate(
                Method::ProjectInit,
                operation_id,
                target.clone(),
                &ProjectInitParams {
                    destination: destination(&host, "fresh"),
                    label: "fresh".to_owned(),
                    initial_branch: Nullable::some("main".to_owned()),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.init succeeds locally"),
    );
    let again = raw
        .mutate_in(
            window,
            Method::ProjectOperationCancel,
            action_id,
            target,
            &params,
        )
        .await
        .expect_err("the repeat is answered rather than refused for an unrelated right");
    assert_eq!(first.code, again.code);
    assert_eq!(first.message, again.message);
    assert_ne!(
        again.code,
        ErrorCode::PermissionDenied,
        "the repeat is this action's own answer, neither a refusal about session.view nor the \
         answer executing it now would give: {again:?}"
    );

    raw.close();
    host.stop().await;
}

/// KR-REQ-23.42: a device names no location to reconcile an operation through.
///
/// Naming one is the owner's route to an operation no handle reaches any more, and it reaches any
/// operation in the environment. The network door tells the project service which grant the
/// device holds, so the request is refused as a bounded caller's before the operation it names is
/// even looked for; a door that told the service nothing would have it answer that no such
/// operation exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_is_refused_the_owners_reconciliation_route() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();

    let refusal = raw
        .mutate(
            Method::ProjectOperationCancel,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &ProjectOperationCancelParams {
                operation_action_id: ActionId::new(kr_ipc::new_uuid()),
                through_location_id: Nullable(Some(kr_protocol::ids::ProjectLocationId::new(
                    kr_ipc::new_uuid(),
                ))),
            },
        )
        .await
        .expect_err("a device names no location");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("bounded by grant"),
        "the refusal is the one a bounded caller is given: {}",
        refusal.message
    );

    raw.close();
    host.stop().await;
}

/// KR-REQ-23.42: what `action.read` says about an action that belongs to this host.
///
/// A receipt lives in the journal of the session an action was performed on, and a repository
/// mutation belongs to no session. What such an action leaves is kept by the service, which is not
/// a receipt in the shape this method answers with, so the request is refused and the refusal says
/// how the outcome is obtained instead. An action nothing recorded reads differently, because it
/// means something different.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn action_read_says_how_to_obtain_an_outcome_this_host_owns() {
    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();
    let session = net_support::connect(&host, &device, &record).await;

    let action_id = ActionId::new(kr_ipc::new_uuid());
    let _ = raw
        .mutate(
            Method::ProjectOperationCancel,
            action_id,
            ActionTarget::environment(host.environment_id),
            &ProjectOperationCancelParams {
                operation_action_id: ActionId::new(kr_ipc::new_uuid()),
                through_location_id: Nullable(None),
            },
        )
        .await
        .expect_err("no such operation, and the outcome is recorded under this identifier");

    let refused = session
        .read::<_, kr_protocol::receipt::ActionReadResult>(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await
        .expect_err("this host keeps no receipt for an action of its own");
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(
        refused
            .to_string()
            .contains("submit the same request again"),
        "the refusal says how the outcome is obtained: {refused}"
    );

    // An action nothing recorded reads differently, because it means something different.
    let unknown = session
        .read::<_, kr_protocol::receipt::ActionReadResult>(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id: ActionId::new(kr_ipc::new_uuid()),
                session_id: None,
            },
        )
        .await
        .expect_err("nothing recorded it");
    assert!(
        unknown.to_string().contains("no receipt for action"),
        "an action nobody recorded says so: {unknown}"
    );

    session.close();
    raw.close();
    host.stop().await;
}

/// The grant a device needs to read and materialise a recorded version.
const VERSION_RIGHTS: &[ActionRight] = &[
    ActionRight::SessionView,
    ActionRight::FilesRead,
    ActionRight::WorkspaceManage,
];

/// A host whose owner has captured one version of a repository's working tree, and one more for a
/// session, with the identifiers a device names them by.
struct Recorded {
    owner: DeviceKeys,
    control: LocalClient,
    workspace: kr_protocol::ids::WorkspaceId,
    /// The version captured for no session.
    plain: kr_protocol::changeset::VersionRef,
    /// The version captured for `session`.
    for_a_session: kr_protocol::changeset::VersionRef,
    session: SessionId,
    /// When the later of the two was captured.
    captured_at_ms: kr_protocol::scalars::TimestampMs,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: Host,
}

impl Recorded {
    async fn start() -> Self {
        let owner = DeviceKeys::generate().expect("owner keys");
        let host = Host::start_holding_effects(&owner).await;
        let mut control = host.client().await;
        repository(host.work(), "recorded");
        let adopted: ProjectAdoptResult = typed(
            &local_mutation(
                &mut control,
                host.environment_id,
                Method::ProjectAdopt,
                &ProjectAdoptParams {
                    destination: destination(&host, "recorded"),
                    label: "recorded".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the owner adopts the repository"),
        );
        let created: WorkspaceCreateResult = typed(
            &local_mutation(
                &mut control,
                host.environment_id,
                Method::WorkspaceCreate,
                &WorkspaceCreateParams {
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    destination: Nullable::null(),
                    // A shared working copy is the user's own tree, in which every class stays.
                    policy: InclusionPolicy {
                        dirty_files: InclusionChoice::Include,
                        untracked_files: InclusionChoice::Include,
                        submodules: InclusionChoice::Include,
                        binary_files: InclusionChoice::Include,
                        generated_artefacts: InclusionChoice::Include,
                    },
                    ..workspace_params(&host, adopted.project.project_repository_id, "the tree")
                },
            )
            .await
            .expect("the owner takes the working copy"),
        );
        let workspace = created
            .workspace
            .0
            .expect("a creation returns the workspace")
            .workspace_id;
        let session = SessionId::new(kr_ipc::new_uuid());
        let capture = |session: Option<SessionId>, label: &str| {
            kr_protocol::changeset::ChangesetCaptureParams {
                workspace_id: workspace,
                change_set_id: Nullable::null(),
                label: label.to_owned(),
                policy: InclusionPolicy {
                    dirty_files: InclusionChoice::Include,
                    untracked_files: InclusionChoice::Include,
                    submodules: InclusionChoice::Exclude,
                    binary_files: InclusionChoice::Exclude,
                    generated_artefacts: InclusionChoice::Exclude,
                },
                grant: kr_protocol::changeset::FileGrant {
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                    secret_rules_applied: true,
                },
                quiescence_declared: false,
                required_consistency: Nullable::null(),
                pin: true,
                session_id: Nullable(session),
                workflow_run_id: Nullable::null(),
                note: String::new(),
            }
        };
        let mut captured = Vec::new();
        for (session, label) in [(None, "plain"), (Some(session), "for a session")] {
            let result: kr_protocol::changeset::ChangesetCaptureResult = typed(
                &local_mutation(
                    &mut control,
                    host.environment_id,
                    Method::ChangesetCapture,
                    &capture(session, label),
                )
                .await
                .expect("the owner captures a version"),
            );
            captured.push(result.version);
        }
        let named = |version: &kr_protocol::changeset::ChangeSetVersionRecord| {
            kr_protocol::changeset::VersionRef {
                change_set_id: version.change_set_id,
                version: version.version,
            }
        };
        Self {
            plain: named(&captured[0]),
            for_a_session: named(&captured[1]),
            captured_at_ms: captured[1].captured_at_ms,
            host,
            owner,
            control,
            workspace,
            session,
        }
    }

    /// Pairs a device whose grant is the version rights, adjusted by `adjust`, and connects it.
    async fn paired(
        &self,
        adjust: impl FnOnce(&mut kr_protocol::pairing::ProposedGrant),
    ) -> (
        net_support::Device,
        kr_controller::service::net::devices::DeviceRecord,
        Session,
    ) {
        let mut proposal = net_support::proposal(VERSION_RIGHTS);
        // History reaches back to the start of time, so the device is shown the host's own version
        // numbers, unless a test says otherwise.
        proposal.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
        adjust(&mut proposal);
        let device = net_support::Device::create().await;
        let record = net_support::pair_with(&self.host, &device, &self.owner, proposal).await;
        let session = net_support::connect(&self.host, &device, &record).await;
        (device, record, session)
    }

    /// The same, for a test that wants only the connection and keeps the device.
    async fn device(
        &self,
        adjust: impl FnOnce(&mut kr_protocol::pairing::ProposedGrant),
    ) -> (net_support::Device, Session) {
        let (device, _record, session) = self.paired(adjust).await;
        (device, session)
    }

    async fn stop(self) {
        self.host.stop().await;
    }
}

fn read_of(version: kr_protocol::changeset::VersionRef) -> kr_protocol::changeset::DiffReadParams {
    kr_protocol::changeset::DiffReadParams {
        workspace_id: Nullable::null(),
        change_set_id: Nullable::some(version.change_set_id),
        version: Nullable::some(version.version),
    }
}

fn materialise_of(
    version: kr_protocol::changeset::VersionRef,
) -> kr_protocol::changeset::ChangesetMaterializeParams {
    kr_protocol::changeset::ChangesetMaterializeParams {
        change_set_id: version.change_set_id,
        version: version.version,
        purpose: kr_protocol::changeset::MaterialisationPurpose::Review,
        label: "a device's own copy".to_owned(),
    }
}

/// What a device asking to read and to materialise `version` is told, as a refusal or as the
/// answer, for each of the two.
async fn read_and_materialise(
    session: &Session,
    env: EnvironmentId,
    version: kr_protocol::changeset::VersionRef,
) -> (
    std::result::Result<kr_protocol::changeset::DiffReadResult, ClientError>,
    std::result::Result<kr_protocol::changeset::ChangesetMaterializeResult, ClientError>,
) {
    let read = session
        .read::<_, kr_protocol::changeset::DiffReadResult>(Method::DiffRead, &read_of(version))
        .await;
    let materialised = remote_mutation(
        session,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(version),
    )
    .await
    .map(|answer| typed::<kr_protocol::changeset::ChangesetMaterializeResult>(&answer));
    (read, materialised)
}

/// KR-REQ-23.44: a device reads a recorded version and has it written out, and is never told where
/// on this host the directory is.
///
/// Both run no Git and read no working tree: the diff is answered from the version's stored
/// manifest and the materialisation is written from the stored content into a directory of the
/// change-set service's own. The answer to the materialisation, a repeat of it, and what
/// `changeset.read` lists carry the form a device is shown. The control is the owner's own answer
/// over its own socket, which names the directory it wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_reads_a_recorded_version_and_has_it_written_out_without_the_host_path() {
    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let (device, record, session) = recorded.paired(|_| {}).await;
    let (read, materialised) = read_and_materialise(&session, env, recorded.plain).await;
    let read = read.expect("a recorded version's diff is served to a device inside its grant");
    assert_eq!(read.source_version.0, Some(recorded.plain));
    assert!(
        read.tracked.iter().any(|entry| entry.path == "README.md"),
        "the diff names what the version captured"
    );
    let materialised = materialised.expect("the version is written out for the device");
    let shown = materialised.materialisation.directory_path.clone();
    assert!(
        shown.starts_with("[path withheld, ") && !shown.contains('/'),
        "a device is shown the form and not the path: {shown}"
    );

    // The owner's own answer names the directory, and the files are there: the directory is real,
    // and what the device was not told is where it is.
    let owners: kr_protocol::changeset::ChangesetReadResult = locally(
        &mut recorded.control,
        Method::ChangesetRead,
        &kr_protocol::changeset::ChangesetReadParams {
            change_set_id: recorded.plain.change_set_id,
            version: Nullable::some(recorded.plain.version),
        },
    )
    .await;
    assert_eq!(owners.materialisations.len(), 1);
    let real = PathBuf::from(&owners.materialisations[0].directory_path);
    assert!(real.is_absolute() && real.join("README.md").is_file());
    assert_eq!(
        owners.materialisations[0].materialisation_id,
        materialised.materialisation.materialisation_id,
        "the device names the materialisation by its identity"
    );

    // `changeset.read` lists the materialisation to the device in the same form.
    let listed: kr_protocol::changeset::ChangesetReadResult = session
        .read(
            Method::ChangesetRead,
            &kr_protocol::changeset::ChangesetReadParams {
                change_set_id: recorded.plain.change_set_id,
                version: Nullable::some(recorded.plain.version),
            },
        )
        .await
        .expect("changeset.read is served to a device");
    assert_eq!(listed.materialisations.len(), 1);
    assert_eq!(listed.materialisations[0].directory_path, shown);
    assert!(
        !format!("{listed:?}").contains(&real.display().to_string()),
        "no part of the answer names the directory"
    );

    // A repeat under the same action is answered from the record, in the same form, and is
    // presented under the window the first was, as the host renews a connection's window every
    // 150 s.
    let raw = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    raw.claim();
    let window = raw.action_window_id();
    let action = ActionId::new(kr_ipc::new_uuid());
    let target = ActionTarget::environment(env);
    let params = materialise_of(recorded.plain);
    let first: kr_protocol::changeset::ChangesetMaterializeResult = typed(
        &raw.mutate_in(
            window.clone(),
            Method::ChangesetMaterialize,
            action,
            target.clone(),
            &params,
        )
        .await
        .expect("a second materialisation of the version"),
    );
    let again: kr_protocol::changeset::ChangesetMaterializeResult = typed(
        &raw.mutate_in(
            window,
            Method::ChangesetMaterialize,
            action,
            target,
            &params,
        )
        .await
        .expect("the repeat is answered from the record"),
    );
    assert_eq!(again, first, "the record answers the repeat");
    assert!(
        again
            .materialisation
            .directory_path
            .starts_with("[path withheld, "),
        "and in the form a device is shown: {}",
        again.materialisation.directory_path
    );
    assert_ne!(
        first.materialisation.materialisation_id, materialised.materialisation.materialisation_id,
        "the repeat did not make a third directory"
    );
    raw.close();
    session.close();
    recorded.stop().await;
}

/// What a grant looks like when it holds `right` and no other.
fn holding_only(right: ActionRight) -> impl FnOnce(&mut kr_protocol::pairing::ProposedGrant) {
    move |grant| {
        grant.actions = std::iter::once(right).collect();
    }
}

/// KR-REQ-23.44: `changeset.read` needs `files.read` and `changeset.materialize` needs
/// `workspace.manage`, each of them and no other right.
///
/// Two devices each hold one right alone, and neither holds `session.view`. The first holds
/// `files.read` and the second holds `workspace.manage`. Each is served the method of the right it
/// holds, so a method that asked for a third right, `session.view` among them, would show as a
/// refusal here. Each is refused the method of the other's right, by that right, so a method that
/// asked for no right would show as a service, and the owner then lists no materialisation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn changeset_read_needs_files_read_and_materialize_needs_workspace_manage() {
    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let (_reads_device, reads_only) = recorded.device(holding_only(ActionRight::FilesRead)).await;
    let (_materialises_device, materialises_only) = recorded
        .device(holding_only(ActionRight::WorkspaceManage))
        .await;
    let read_params = kr_protocol::changeset::ChangesetReadParams {
        change_set_id: recorded.plain.change_set_id,
        version: Nullable::some(recorded.plain.version),
    };

    // `changeset.read` needs `files.read`.
    let refused = materialises_only
        .read::<_, kr_protocol::changeset::ChangesetReadResult>(Method::ChangesetRead, &read_params)
        .await
        .expect_err("a device without files.read is refused changeset.read");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    assert!(
        refused
            .to_string()
            .contains(ActionRight::FilesRead.as_str()),
        "the refusal names the right the grant lacks: {refused}"
    );

    // `changeset.materialize` needs `workspace.manage`, and the refused request wrote nothing.
    let refused = remote_mutation(
        &reads_only,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(recorded.plain),
    )
    .await
    .expect_err("a device without workspace.manage is refused changeset.materialize");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    assert!(
        refused
            .to_string()
            .contains(ActionRight::WorkspaceManage.as_str()),
        "the refusal names the right the grant lacks: {refused}"
    );
    let owners: kr_protocol::changeset::ChangesetReadResult =
        locally(&mut recorded.control, Method::ChangesetRead, &read_params).await;
    assert!(
        owners.materialisations.is_empty(),
        "a refused materialisation wrote no directory"
    );

    // The controls: each device is served the method whose right it holds.
    let served: kr_protocol::changeset::ChangesetReadResult = reads_only
        .read(Method::ChangesetRead, &read_params)
        .await
        .expect("a device that holds files.read is served changeset.read");
    assert_eq!(served.version.change_set_id, recorded.plain.change_set_id);
    assert_eq!(served.version.version, recorded.plain.version);
    let written: kr_protocol::changeset::ChangesetMaterializeResult = typed(
        &remote_mutation(
            &materialises_only,
            env,
            Method::ChangesetMaterialize,
            &materialise_of(recorded.plain),
        )
        .await
        .expect("a device that holds workspace.manage has the version written out"),
    );
    let owners: kr_protocol::changeset::ChangesetReadResult =
        locally(&mut recorded.control, Method::ChangesetRead, &read_params).await;
    assert_eq!(
        owners.materialisations.len(),
        1,
        "the one materialisation the device that may make one asked for"
    );
    assert_eq!(
        owners.materialisations[0].materialisation_id,
        written.materialisation.materialisation_id
    );

    reads_only.close();
    materialises_only.close();
    recorded.stop().await;
}

/// KR-REQ-23.44: the version a device names has to be inside its grant, and a version it does not
/// reach is refused the way one that does not exist is.
///
/// Each case is one grant against the same two recorded versions, asked for the diff and for the
/// materialisation, beside a control: the same request under a grant that reaches the version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_is_refused_a_recorded_version_its_grant_does_not_reach() {
    use kr_protocol::grant::{EnvironmentSelector, SessionSelector};

    let _place = take_a_place().await;
    let recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let elsewhere = EnvironmentId::new(kr_ipc::new_uuid());
    let another = SessionId::new(kr_ipc::new_uuid());
    let beyond = kr_protocol::scalars::TimestampMs::new(recorded.captured_at_ms.get() + 3_600_000);
    let does_not_reach = "does not reach change set";

    // The environment: a grant that selects another one reaches neither, and one that selects this
    // one reaches both.
    let (_a, outside) = recorded
        .device(|grant| {
            grant.environment_selector = EnvironmentSelector::These {
                environment_ids: [elsewhere].into_iter().collect(),
            };
        })
        .await;
    let (read, materialised) = read_and_materialise(&outside, env, recorded.plain).await;
    // The door holds every request to the environments the grant selects before any version is
    // looked at, so a grant that selects none of this host's reaches neither.
    for refusal in [read.err(), materialised.err()] {
        let refusal = refusal.expect("a grant that does not select this environment");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(
            said(&refusal).contains("does not cover this environment"),
            "{refusal}"
        );
    }
    let (_b, inside) = recorded
        .device(|grant| {
            grant.environment_selector = EnvironmentSelector::These {
                environment_ids: [env].into_iter().collect(),
            };
        })
        .await;
    let (read, materialised) = read_and_materialise(&inside, env, recorded.plain).await;
    read.expect("the grant that selects the environment reaches the diff");
    materialised.expect("and the materialisation");

    // An identifier no change set has is refused in the same words, so a device learns nothing
    // about which exist.
    let unknown = kr_protocol::changeset::VersionRef {
        change_set_id: kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid()),
        version: recorded.plain.version,
    };
    let (read, materialised) = read_and_materialise(&inside, env, unknown).await;
    for refusal in [read.err(), materialised.err()] {
        let refusal = refusal.expect("a version that is not there");
        assert!(said(&refusal).contains(does_not_reach), "{refusal}");
    }

    // The history: a grant that reaches back only to a moment after the capture reaches neither,
    // and one with no lower bound reaches back to its own pairing, which came after the capture.
    let (_c, later) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::some(beyond))
        .await;
    let (read, materialised) = read_and_materialise(&later, env, recorded.for_a_session).await;
    for refusal in [read.err(), materialised.err()] {
        let refusal = refusal.expect("a version captured before the grant reaches back to");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(said(&refusal).contains(does_not_reach), "{refusal}");
    }
    let (_d, none) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::null())
        .await;
    let (read, materialised) = read_and_materialise(&none, env, recorded.plain).await;
    for refusal in [read.err(), materialised.err()] {
        let refusal = refusal.expect("a version captured before the grant's own pairing");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(said(&refusal).contains(does_not_reach), "{refusal}");
    }

    // The session: a grant that names sessions reaches a version captured for one of them and no
    // other, and a version that records none is out of scope for it. A grant over any session
    // reaches both, which is the control.
    let (_e, other) = recorded
        .device(|grant| {
            grant.session_selector = SessionSelector::These {
                session_ids: [another].into_iter().collect(),
            };
        })
        .await;
    let (_f, named) = recorded
        .device(|grant| {
            grant.session_selector = SessionSelector::These {
                session_ids: [recorded.session].into_iter().collect(),
            };
        })
        .await;
    let (_g, no_session) = recorded
        .device(|grant| grant.session_selector = SessionSelector::None)
        .await;
    for (device, version, reached, why) in [
        (
            &other,
            recorded.for_a_session,
            false,
            "another session's version",
        ),
        (
            &named,
            recorded.for_a_session,
            true,
            "the named session's version",
        ),
        (
            &named,
            recorded.plain,
            false,
            "a version that records no session",
        ),
        (
            &no_session,
            recorded.for_a_session,
            false,
            "a grant that names no session",
        ),
    ] {
        let (read, materialised) = read_and_materialise(device, env, version).await;
        // `changeset.read` of the same version is held to the same scope.
        let listed = device
            .read::<_, kr_protocol::changeset::ChangesetReadResult>(
                Method::ChangesetRead,
                &kr_protocol::changeset::ChangesetReadParams {
                    change_set_id: version.change_set_id,
                    version: Nullable::some(version.version),
                },
            )
            .await;
        if reached {
            read.unwrap_or_else(|error| panic!("{why}: the diff: {error}"));
            materialised.unwrap_or_else(|error| panic!("{why}: the materialisation: {error}"));
            listed.unwrap_or_else(|error| panic!("{why}: the change set: {error}"));
        } else {
            for refusal in [read.err(), materialised.err(), listed.err()] {
                let refusal = refusal.unwrap_or_else(|| panic!("{why} is out of scope"));
                assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{why}");
                assert!(said(&refusal).contains(does_not_reach), "{why}: {refusal}");
            }
        }
    }
    // Nothing the refused requests asked for was written out: only the control cases did.
    let owners: kr_protocol::changeset::ChangesetReadResult = {
        let mut control = recorded.host.client().await;
        locally(
            &mut control,
            Method::ChangesetRead,
            &kr_protocol::changeset::ChangesetReadParams {
                change_set_id: recorded.plain.change_set_id,
                version: Nullable::some(recorded.plain.version),
            },
        )
        .await
    };
    assert_eq!(
        owners.materialisations.len(),
        1,
        "the one version a device reached was written out once, and no refused request wrote any"
    );
    recorded.stop().await;
}

/// KR-REQ-23.44: a `changeset.read` that names no version reads the latest one, and it is the
/// latest version that is held to the grant, and exactly that version that is read.
///
/// One change set holds a version captured for a session and a later one captured for none. A
/// grant that names the session reaches the first by its number and not the second, so the read
/// that names no number, which would be the second, is refused. The control is the grant over any
/// session, which reads the latest and is told it is the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_read_that_names_no_version_is_held_to_the_latest_one() {
    use kr_protocol::grant::SessionSelector;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    // A second version of the change set that holds the one captured for the session, captured
    // for no session.
    let later: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &local_mutation(
            &mut recorded.control,
            recorded.host.environment_id,
            Method::ChangesetCapture,
            &kr_protocol::changeset::ChangesetCaptureParams {
                workspace_id: recorded.workspace,
                change_set_id: Nullable::some(recorded.for_a_session.change_set_id),
                label: "later".to_owned(),
                policy: InclusionPolicy {
                    dirty_files: InclusionChoice::Include,
                    untracked_files: InclusionChoice::Include,
                    submodules: InclusionChoice::Exclude,
                    binary_files: InclusionChoice::Exclude,
                    generated_artefacts: InclusionChoice::Exclude,
                },
                grant: kr_protocol::changeset::FileGrant {
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                    secret_rules_applied: true,
                },
                quiescence_declared: false,
                required_consistency: Nullable::null(),
                pin: true,
                session_id: Nullable::null(),
                workflow_run_id: Nullable::null(),
                note: String::new(),
            },
        )
        .await
        .expect("the owner captures a later version of the same change set"),
    );
    assert_eq!(later.version.version.get(), 2);
    let change_set_id = recorded.for_a_session.change_set_id;
    let latest = kr_protocol::changeset::ChangesetReadParams {
        change_set_id,
        version: Nullable::null(),
    };
    let named = |version: u64| kr_protocol::changeset::ChangesetReadParams {
        change_set_id,
        version: Nullable::some(kr_protocol::ids::ChangeSetVersion::new(version)),
    };
    let session = recorded.session;
    let (_a, narrow) = recorded
        .device(|grant| {
            grant.session_selector = SessionSelector::These {
                session_ids: [session].into_iter().collect(),
            };
        })
        .await;
    narrow
        .read::<_, kr_protocol::changeset::ChangesetReadResult>(Method::ChangesetRead, &named(1))
        .await
        .expect("the version captured for the session is reached by its number");
    let refusal = narrow
        .read::<_, kr_protocol::changeset::ChangesetReadResult>(Method::ChangesetRead, &latest)
        .await
        .expect_err("the latest version records no session, so it is out of scope");
    assert!(
        said(&refusal).contains("does not reach change set"),
        "{refusal}"
    );
    // The control: a grant over any session reads the latest, and is told which version it is.
    let (_b, any) = recorded.device(|_| {}).await;
    let read: kr_protocol::changeset::ChangesetReadResult = any
        .read(Method::ChangesetRead, &latest)
        .await
        .expect("a grant over any session reads the latest version");
    assert_eq!(read.version.version.get(), 2);
    recorded.stop().await;
}

/// KR-REQ-23.44: a `changeset.read` of a version a device may read lists the change set's other
/// versions only where the grant reaches them. A grant that names one session is not told the
/// number, the content digest or the base revision of a version captured for none. The control is
/// the grant over any session, which is told of both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_read_of_one_version_lists_no_other_version_the_grant_does_not_reach() {
    use kr_protocol::grant::SessionSelector;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let change_set_id = recorded.for_a_session.change_set_id;
    // A second version of the change set that holds the one captured for the session, captured
    // for no session.
    let later: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &local_mutation(
            &mut recorded.control,
            recorded.host.environment_id,
            Method::ChangesetCapture,
            &kr_protocol::changeset::ChangesetCaptureParams {
                change_set_id: Nullable::some(change_set_id),
                ..a_capture_of(recorded.workspace)
            },
        )
        .await
        .expect("the owner captures a later version of the same change set"),
    );
    assert_eq!(later.version.version.get(), 2);

    let first = kr_protocol::changeset::ChangesetReadParams {
        change_set_id,
        version: Nullable::some(kr_protocol::ids::ChangeSetVersion::new(1)),
    };
    let listed = |read: &kr_protocol::changeset::ChangesetReadResult| {
        let mut numbers: Vec<u64> = read
            .versions
            .iter()
            .map(|summary| summary.version.get())
            .collect();
        numbers.sort_unstable();
        numbers
    };
    let session = recorded.session;
    let (_a, narrow) = recorded
        .device(|grant| {
            grant.session_selector = SessionSelector::These {
                session_ids: [session].into_iter().collect(),
            };
        })
        .await;
    let read: kr_protocol::changeset::ChangesetReadResult = narrow
        .read(Method::ChangesetRead, &first)
        .await
        .expect("the version captured for the session is read");
    assert_eq!(read.version.version.get(), 1);
    assert_eq!(
        listed(&read),
        [1],
        "a version captured for no session is not listed: {:?}",
        read.versions
    );

    // The control: the grant over any session is told of both.
    let (_b, any) = recorded.device(|_| {}).await;
    let read: kr_protocol::changeset::ChangesetReadResult = any
        .read(Method::ChangesetRead, &first)
        .await
        .expect("a grant over any session reads the version");
    assert_eq!(listed(&read), [1, 2], "{:?}", read.versions);
    recorded.stop().await;
}

/// KR-REQ-23.44 and the host's rule for derived content: a `changeset.read` names the version a
/// version was derived from only where the grant reaches that source. A version captured before
/// the moment the grant's history reaches back to is not listed and is not named as the source of
/// one captured after it. The summaries and the selected version's provenance carry no reference
/// to it and no sentence about why. For the changed copy's version, whose source is in its own
/// change set, the answer is searched for the source's digest. For the proposal, whose source is in
/// another change set, it is searched for that change set's identifier. The answer still shows the
/// provenance method, the consistency detail and the evidence of a derived version, which this
/// case does not look at.
///
/// Two versions are derived after the grant's bound. One is the result of a test run on a changed
/// copy of the version, derived within its own change set, which is how a summary names its
/// source. The other is a proposal of an apply of that version, which is in another change set,
/// which is how the selected version's provenance names it. The control is a grant that reaches
/// back far enough: it is told both, and the sentence about why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_read_of_a_derived_version_names_no_source_the_grant_does_not_reach() {
    use kr_changeset::{binding, materialise};
    use kr_protocol::changeset::{
        AffectedVersion, ChangesetReadParams, ChangesetReadResult, DestinationClass,
        DiffApplyParams, DiffApplyResult, VersionRef,
    };
    use kr_protocol::scalars::{TimestampMs, U64};

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let source = recorded.plain;
    let read_of_version = |reference: VersionRef| ChangesetReadParams {
        change_set_id: reference.change_set_id,
        version: Nullable::some(reference.version),
    };

    // A test run changes its own copy of the version, and the host records what the copy held.
    let service = recorded.host.controller().changesets().service().clone();
    let made = materialise::materialise(
        &service,
        source,
        kr_protocol::changeset::MaterialisationPurpose::Test,
        "the test copy",
        None,
    )
    .expect("the version is materialised");
    std::fs::write(
        Path::new(&made.directory_path).join("README.md"),
        b"what the test run left\n",
    )
    .expect("the run edits its copy");
    let ended = kr_ipc::now_ms();
    let outputs = materialise::Outputs::none();
    let bound = binding::bind_run(&service, made.materialisation_id, &outputs);
    let recorded_result = materialise::record_result(
        &service,
        made.materialisation_id,
        &materialise::RunReport {
            command: "cargo test".to_owned(),
            profile: "the project's test profile".to_owned(),
            tool: kr_protocol::changeset::ToolIdentity {
                name: "cargo".to_owned(),
                version: "1.97.1".to_owned(),
            },
            receipt: kr_protocol::changeset::ExecutionReceipt {
                started_at_ms: TimestampMs::new(ended.get().saturating_sub(60_000)),
                ended_at_ms: ended,
                exit_status: Nullable::some(U64::new(0)),
                stopped: false,
                detail: "every test passed".to_owned(),
            },
            outputs: Vec::new(),
        },
        &outputs,
        &bound,
    )
    .expect("the result is recorded")
    .result;
    let changed = recorded_result
        .derived_output_version
        .0
        .expect("a changed copy records the version it held");
    assert_eq!(changed.change_set_id, source.change_set_id);

    // A proposal of an apply of the same version: it is derived from what the destination held
    // before, in its own change set, and names the version that was applied.
    let applied: DiffApplyResult = typed(
        &local_mutation(
            &mut recorded.control,
            env,
            Method::DiffApply,
            &DiffApplyParams {
                change_set_id: source.change_set_id,
                version: source.version,
                destination: DestinationClass::Proposal,
                workspace_id: Nullable::some(recorded.workspace),
                expected_reference: Nullable::null(),
                affected: vec![AffectedVersion {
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
                acknowledged_limitations: Vec::new(),
            },
        )
        .await
        .expect("the owner applies the version to a proposal"),
    );
    let proposal = applied
        .proposal_version
        .0
        .expect("an apply to a proposal records one");
    assert_ne!(proposal.change_set_id, source.change_set_id);

    // What the owner reads of each, and the moment each was captured.
    let of_the_changed: ChangesetReadResult = locally(
        &mut recorded.control,
        Method::ChangesetRead,
        &read_of_version(changed),
    )
    .await;
    let of_the_proposal: ChangesetReadResult = locally(
        &mut recorded.control,
        Method::ChangesetRead,
        &read_of_version(proposal),
    )
    .await;
    assert_eq!(
        of_the_changed.version.provenance.derived_from,
        Nullable::some(source)
    );
    assert_eq!(
        of_the_proposal.version.provenance.derived_from,
        Nullable::some(source)
    );
    let first = of_the_changed
        .versions
        .iter()
        .find(|summary| summary.version == source.version)
        .expect("the owner is listed the source");
    assert_eq!(
        of_the_changed
            .versions
            .last()
            .map(|summary| summary.derived_from),
        Some(Nullable::some(source)),
        "the owner is told what the changed copy's version was derived from"
    );
    // The source was captured before either was derived, which is what the bound below puts
    // between them.
    assert!(first.captured_at_ms.get() < of_the_changed.version.captured_at_ms.get());
    assert!(first.captured_at_ms.get() < of_the_proposal.version.captured_at_ms.get());
    let numbers = |read: &ChangesetReadResult| {
        read.versions
            .iter()
            .map(|summary| summary.version.get())
            .collect::<Vec<_>>()
    };

    // A device whose history starts at a moment is shown a version's number as the host's plus an
    // offset, so it names the version it reads by what it was told: the change set's latest.
    let latest_of = |reference: VersionRef| ChangesetReadParams {
        change_set_id: reference.change_set_id,
        version: Nullable::null(),
    };

    // A grant that reaches back only to the moment the changed copy's version was captured.
    let (_a, narrow) = recorded
        .device(|grant| {
            grant.history.lower_bound_ms = Nullable::some(of_the_changed.version.captured_at_ms);
        })
        .await;
    let read: ChangesetReadResult = narrow
        .read(Method::ChangesetRead, &latest_of(changed))
        .await
        .expect("the version captured after the bound is read");
    assert!(read.version.version.get() >= kr_protocol::numbering::OFFSET_FLOOR);
    assert_eq!(
        numbers(&read),
        [read.version.version.get()],
        "{:?}",
        read.versions
    );
    assert!(
        read.versions
            .iter()
            .all(|summary| summary.derived_from.0.is_none()),
        "a summary names no source the grant does not reach: {:?}",
        read.versions
    );
    assert!(read.version.provenance.derived_from.0.is_none());
    assert!(
        read.version.provenance.derivation.is_empty(),
        "{}",
        read.version.provenance.derivation
    );
    let answer = serde_json::to_string(&read).expect("the answer is encoded");
    let source_digest = serde_json::to_string(&first.content_digest).expect("a digest is encoded");
    assert!(
        !answer.contains(source_digest.trim_matches('"')),
        "the source's digest is nowhere in the answer: {answer}"
    );

    // A grant with a later bound, and the proposal, whose source is in another change set.
    let (_b, narrow) = recorded
        .device(|grant| {
            grant.history.lower_bound_ms = Nullable::some(of_the_proposal.version.captured_at_ms);
        })
        .await;
    let read: ChangesetReadResult = narrow
        .read(Method::ChangesetRead, &latest_of(proposal))
        .await
        .expect("the proposal captured after the bound is read");
    assert!(read.version.provenance.derived_from.0.is_none());
    assert!(
        read.version.provenance.derivation.is_empty(),
        "{}",
        read.version.provenance.derivation
    );
    let answer = serde_json::to_string(&read).expect("the answer is encoded");
    let source_change_set = source.change_set_id.to_string();
    assert!(
        !answer.contains(&source_change_set),
        "the source's change set is nowhere in the answer: {answer}"
    );

    // The control: a grant that reaches back to the start of the host is told what both were
    // derived from, and why.
    let (_c, wide) = recorded.device(|_| {}).await;
    let read: ChangesetReadResult = wide
        .read(Method::ChangesetRead, &read_of_version(changed))
        .await
        .expect("a grant that reaches the source reads the changed copy's version");
    assert_eq!(read.version.provenance.derived_from, Nullable::some(source));
    assert!(!read.version.provenance.derivation.is_empty());
    assert_eq!(
        read.versions.last().map(|summary| summary.derived_from),
        Some(Nullable::some(source)),
        "{:?}",
        read.versions
    );
    let read: ChangesetReadResult = wide
        .read(Method::ChangesetRead, &read_of_version(proposal))
        .await
        .expect("a grant that reaches the source reads the proposal");
    assert_eq!(read.version.provenance.derived_from, Nullable::some(source));
    assert!(!read.version.provenance.derivation.is_empty());
    assert!(
        serde_json::to_string(&read)
            .expect("the answer is encoded")
            .contains(&source_change_set),
        "the control names the source's change set"
    );
    recorded.stop().await;
}

/// KR-REQ-23.44: a `changeset.read` of a version captured before the moment the grant's history
/// reaches back to is refused with the code and the words a number the change set does not have is
/// refused with, so the refusal does not tell the two apart. A read that names no version, and the
/// gaps in the numbers a device is listed, still show that a version the grant does not reach
/// exists; this case does not look at them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_read_of_a_version_before_the_history_bound_is_refused_as_an_absent_one_is() {
    let _place = take_a_place().await;
    let recorded = Recorded::start().await;
    let beyond = kr_protocol::scalars::TimestampMs::new(recorded.captured_at_ms.get() + 3_600_000);
    let (_a, later) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::some(beyond))
        .await;
    let change_set_id = recorded.plain.change_set_id;
    let asked = |version: u64| kr_protocol::changeset::ChangesetReadParams {
        change_set_id,
        version: Nullable::some(kr_protocol::ids::ChangeSetVersion::new(version)),
    };
    let old = later
        .read::<_, kr_protocol::changeset::ChangesetReadResult>(Method::ChangesetRead, &asked(1))
        .await
        .expect_err("a version captured before the grant reaches back to");
    let absent = later
        .read::<_, kr_protocol::changeset::ChangesetReadResult>(Method::ChangesetRead, &asked(99))
        .await
        .expect_err("a number the change set does not have");
    assert_eq!(old.code(), ErrorCode::PermissionDenied);
    assert_eq!(absent.code(), old.code(), "{old} against {absent}");
    assert_eq!(said(&absent), said(&old));
    later.close();
    recorded.stop().await;
}

/// KR-REQ-23.44: on a host that has not proved it confines what the Git program reads, capture,
/// apply, revert and the diff of a working copy are refused to a device with the one sentence the
/// repository operations are refused with, whatever the device holds. The refusal comes before the
/// subject is looked up, so a device learns nothing about which working copies exist. The control
/// is the same host serving a recorded version, which runs no Git.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_is_refused_what_runs_git_on_a_working_tree_where_the_host_cannot_confine_it() {
    let _place = take_a_place().await;
    let recorded = Recorded::start().await;
    as_unqualified(&recorded.host);
    let env = recorded.host.environment_id;
    let (_device, session) = recorded
        .device(|grant| {
            grant.actions.insert(ActionRight::ChangesetCreate);
            grant.actions.insert(ActionRight::FilesApplyDiff);
            grant.actions.insert(ActionRight::FilesRead);
        })
        .await;
    let capture = a_capture_of(recorded.workspace);
    let apply = kr_protocol::changeset::DiffApplyParams {
        change_set_id: recorded.plain.change_set_id,
        version: recorded.plain.version,
        destination: kr_protocol::changeset::DestinationClass::Proposal,
        workspace_id: Nullable::null(),
        expected_reference: Nullable::null(),
        affected: Vec::new(),
        paths: Vec::new(),
        preflight_only: true,
        acknowledged_limitations: Vec::new(),
    };
    let mut refused = Vec::new();
    refused.push((
        Method::ChangesetCapture,
        remote_mutation(&session, env, Method::ChangesetCapture, &capture).await,
    ));
    for method in [Method::DiffApply, Method::DiffRevert] {
        refused.push((method, remote_mutation(&session, env, method, &apply).await));
    }
    for (method, outcome) in refused {
        let refusal = outcome.expect_err("a method that runs Git on a working tree");
        assert_eq!(
            refusal.code(),
            ErrorCode::PermissionDenied,
            "{}",
            method.as_str()
        );
        assert_eq!(
            said(&refusal),
            REFUSAL,
            "{} is refused as the repository operations are",
            method.as_str()
        );
    }
    let working_copy = session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(recorded.workspace),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect_err("a working copy's diff runs Git on its working tree");
    assert_eq!(working_copy.code(), ErrorCode::PermissionDenied);
    assert_eq!(said(&working_copy), REFUSAL);
    // The control: the same session reads the recorded version, which runs none.
    session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &read_of(recorded.plain),
        )
        .await
        .expect("a recorded version's diff runs no Git");
    session.close();
    recorded.stop().await;
}

/// A capture of `workspace` that keeps every class of its working tree.
fn a_capture_of(
    workspace: kr_protocol::ids::WorkspaceId,
) -> kr_protocol::changeset::ChangesetCaptureParams {
    kr_protocol::changeset::ChangesetCaptureParams {
        workspace_id: workspace,
        change_set_id: Nullable::null(),
        label: "a capture over the network".to_owned(),
        policy: InclusionPolicy {
            dirty_files: InclusionChoice::Include,
            untracked_files: InclusionChoice::Include,
            submodules: InclusionChoice::Exclude,
            binary_files: InclusionChoice::Exclude,
            generated_artefacts: InclusionChoice::Exclude,
        },
        grant: kr_protocol::changeset::FileGrant {
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
            secret_rules_applied: true,
        },
        quiescence_declared: false,
        required_consistency: Nullable::null(),
        pin: false,
        session_id: Nullable::null(),
        workflow_run_id: Nullable::null(),
        note: String::new(),
    }
}

/// KR-REQ-23.44 and section 9: a materialisation asked for by a device whose registration was
/// withdrawn is not performed, and the same request is performed once the device is admitted again.
///
/// The withdrawal here comes before the request, so what this holds is the door: the connection is
/// gone and nothing is dispatched. What holds the authority in force while the store commits the
/// effect is the change-set module's own hold, which this door hands the connection's admission to
/// and which `tests/changeset.rs` withdraws authority inside, through the owner's door.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_materialisation_asked_for_by_a_device_whose_authority_has_gone_is_not_performed() {
    let _place = take_a_place().await;
    let recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let mut proposal = net_support::proposal(VERSION_RIGHTS);
    proposal.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(&recorded.host, &device, &recorded.owner, proposal).await;
    let session = net_support::connect(&recorded.host, &device, &record).await;
    // The host registers a connection after the transport has authorised it, so a device that has
    // just connected is not yet known to hold a registration. An answer is what shows it does, and
    // it is what this waits for.
    session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &read_of(recorded.plain),
        )
        .await
        .expect("the device's connection is registered once the host answers it");
    // The environment's authority is withdrawn, and every registration admitted under it goes
    // with it, this device's connection included.
    recorded
        .host
        .controller()
        .revoke_authority()
        .await
        .expect("the revocation is recorded");
    let refusal = remote_mutation(
        &session,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(recorded.plain),
    )
    .await
    .expect_err("a registration that was withdrawn writes nothing");
    // The withdrawal closed the device's connection, so what the device is told is that it ended.
    let _ = refusal;
    // The owner's own connection went with the rest, so it reads on a new one.
    let mut owners_own = recorded.host.client().await;
    let owners: kr_protocol::changeset::ChangesetReadResult = locally(
        &mut owners_own,
        Method::ChangesetRead,
        &kr_protocol::changeset::ChangesetReadParams {
            change_set_id: recorded.plain.change_set_id,
            version: Nullable::some(recorded.plain.version),
        },
    )
    .await;
    assert!(
        owners.materialisations.is_empty(),
        "nothing was written out under the withdrawn authority"
    );
    // The control: the device is admitted again on a new connection, and the same request writes
    // the version out.
    let again = net_support::connect(&recorded.host, &device, &record).await;
    remote_mutation(
        &again,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(recorded.plain),
    )
    .await
    .expect("the device admitted again has the version written out");
    again.close();
    session.close();
    recorded.stop().await;
}

/// KR-REQ-23.44 and section 9: a connection the transport authorised before the environment's
/// authority was withdrawn is not served after it, although the host registers it only afterwards.
///
/// The host writes a connection into its authority store after the handshake has finished, so a
/// withdrawal can land between the two and find no registration to take away. The host holds the
/// connection there, withdraws authority, and lets it go: the registration that follows is made
/// under a revision that did not exist when the connection was authorised, and nothing the device
/// then asks is performed. A connection authorised after the withdrawal is served, as the control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_connection_authorised_before_authority_was_withdrawn_is_not_served_after_it() {
    let _place = take_a_place().await;
    let recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let mut proposal = net_support::proposal(VERSION_RIGHTS);
    proposal.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(&recorded.host, &device, &recorded.owner, proposal).await;
    let (arrived, release) = recorded.host.controller().pause_connection_registration();
    let session = net_support::connect(&recorded.host, &device, &record).await;
    arrived
        .await
        .expect("the host holds the connection before it registers it");
    recorded
        .host
        .controller()
        .revoke_authority()
        .await
        .expect("the revocation is recorded");
    release
        .send(())
        .expect("the host is still holding the connection");
    remote_mutation(
        &session,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(recorded.plain),
    )
    .await
    .expect_err("a connection authorised before the withdrawal writes nothing");
    // The owner's own connection went with the rest, so it reads on a new one.
    let mut owners_own = recorded.host.client().await;
    let owners: kr_protocol::changeset::ChangesetReadResult = locally(
        &mut owners_own,
        Method::ChangesetRead,
        &kr_protocol::changeset::ChangesetReadParams {
            change_set_id: recorded.plain.change_set_id,
            version: Nullable::some(recorded.plain.version),
        },
    )
    .await;
    assert!(
        owners.materialisations.is_empty(),
        "nothing was written out under the withdrawn authority"
    );
    // The control: a connection authorised after the withdrawal writes the version out.
    let again = net_support::connect(&recorded.host, &device, &record).await;
    remote_mutation(
        &again,
        env,
        Method::ChangesetMaterialize,
        &materialise_of(recorded.plain),
    )
    .await
    .expect("a connection authorised after the withdrawal has the version written out");
    again.close();
    session.close();
    recorded.stop().await;
}

/// The owner's four location methods are the owner's alone. A paired device that asks for any of
/// them is told the method is not available, in the words an unlisted method gets, before its
/// parameters are read, whatever rights its grant carries; the registry says the same for every
/// other ingress that is not the local one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_methods_reject_every_nonlocal_ingress() {
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::AuthorityDecision;
    use kr_protocol::project::{
        LocationPurpose, ProjectLocationAttachParams, ProjectLocationAuthoriseParams,
        ProjectLocationListParams, ProjectLocationListResult, ProjectLocationWithdrawParams,
    };

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let mut rights = PROJECT_RIGHTS.to_vec();
    rights.push(ActionRight::HostManage);
    let (_device, session) = net_support::paired_device(&host, &owner, &rights).await;
    let location = kr_protocol::ids::ProjectLocationId::new(kr_ipc::new_uuid());
    const NOT_AVAILABLE: &str = "the method is not available";

    let listed = session
        .read::<_, ProjectLocationListResult>(
            Method::ProjectLocationList,
            &ProjectLocationListParams {
                environment_id: host.environment_id,
                grant_id: Nullable::null(),
            },
        )
        .await
        .expect_err("a device lists no location");
    assert_eq!(listed.code(), ErrorCode::PermissionDenied);
    assert_eq!(said(&listed), NOT_AVAILABLE);
    let writes: Vec<(Method, ParamsValue)> = vec![
        (
            Method::ProjectLocationAuthorise,
            ParamsValue::from_typed(&ProjectLocationAuthoriseParams {
                location_id: Nullable::null(),
                environment_id: host.environment_id,
                grant_id: Nullable::null(),
                purpose: LocationPurpose::Source,
                label: "a device's own".to_owned(),
                path: host.work().display().to_string(),
                owner_confirmation: Nullable::null(),
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectLocationWithdraw,
            ParamsValue::from_typed(&ProjectLocationWithdrawParams {
                location_id: location,
            })
            .expect("encodes"),
        ),
        (
            Method::ProjectLocationAttach,
            ParamsValue::from_typed(&ProjectLocationAttachParams {
                project_repository_id: kr_protocol::ids::ProjectRepositoryId::new(
                    kr_ipc::new_uuid(),
                ),
                location_id: Nullable::some(location),
                owner_confirmation: Nullable::null(),
            })
            .expect("encodes"),
        ),
        // Parameters that are not the method's at all are refused the same way, because the
        // refusal comes before anything reads them.
        (
            Method::ProjectLocationAuthorise,
            ParamsValue::from_typed(&"not the parameters of anything").expect("encodes"),
        ),
    ];
    for (method, params) in writes {
        let error = remote_mutation(&session, host.environment_id, method, &params)
            .await
            .expect_err("a device reaches no owner method");
        assert_eq!(
            error.code(),
            ErrorCode::PermissionDenied,
            "{}",
            method.as_str()
        );
        assert_eq!(said(&error), NOT_AVAILABLE, "{}", method.as_str());
    }
    for method in [
        Method::ProjectLocationList,
        Method::ProjectLocationAuthorise,
        Method::ProjectLocationWithdraw,
        Method::ProjectLocationAttach,
    ] {
        for ingress in [ActorIngress::PairedDevice, ActorIngress::Workflow] {
            assert!(
                !matches!(
                    kr_protocol::method::decide(method.as_str(), method.entry().version, ingress),
                    AuthorityDecision::Listed(_)
                ),
                "{} is not listed for {ingress:?}",
                method.as_str()
            );
        }
    }
    // The owner's own door is the one that serves them.
    let owners: ProjectLocationListResult = locally(
        &mut control,
        Method::ProjectLocationList,
        &ProjectLocationListParams {
            environment_id: host.environment_id,
            grant_id: Nullable::null(),
        },
    )
    .await;
    assert!(owners.locations.is_empty());
    session.close();
    host.stop().await;
}

// ----- a device's location -------------------------------------------------------------------

/// The parameters of an authorisation of `path` for `purpose`, for the grant a device holds.
fn location_for(
    host: &Host,
    path: &Path,
    purpose: kr_protocol::project::LocationPurpose,
    grant: Option<kr_protocol::ids::GrantId>,
) -> kr_protocol::project::ProjectLocationAuthoriseParams {
    kr_protocol::project::ProjectLocationAuthoriseParams {
        location_id: Nullable::null(),
        environment_id: host.environment_id,
        grant_id: Nullable(grant),
        purpose,
        label: "a place the owner chose".to_owned(),
        path: path.display().to_string(),
        owner_confirmation: Nullable::null(),
    }
}

/// The owner's proof for one challenge, after its own ceremony.
fn signed_by(
    owner: &DeviceKeys,
    request: &kr_protocol::pairing::OwnerConfirmationRequest,
) -> kr_protocol::pairing::OwnerConfirmationProof {
    kr_pairing::confirm::sign_confirmation(
        &owner.authorisation,
        request,
        kr_protocol::pairing::ConfirmationChannel::OwnerDevicePresence,
    )
    .expect("the proof is signed")
}

/// Submits the first half of an authorisation on the owner's own socket, and returns the
/// challenge it was answered with.
async fn challenge_of(
    control: &mut LocalClient,
    host: &Host,
    action: ActionId,
    params: &kr_protocol::project::ProjectLocationAuthoriseParams,
) -> std::result::Result<kr_protocol::pairing::OwnerConfirmationRequest, ProtocolError> {
    let answered: kr_protocol::project::ProjectLocationAuthoriseResult = typed(
        &control
            .mutate(
                Method::ProjectLocationAuthorise,
                action,
                ActionTarget::environment(host.environment_id),
                params,
            )
            .await
            .expect("the call reaches the daemon")?,
    );
    match answered.outcome {
        kr_protocol::project::LocationAuthorisation::ConfirmationRequired { request } => {
            Ok(request)
        }
        kr_protocol::project::LocationAuthorisation::Authorised { .. } => {
            panic!("an authorisation with no proof authorises nothing")
        }
    }
}

/// Submits the second half, carrying `proof`.
async fn authorised_with(
    control: &mut LocalClient,
    host: &Host,
    action: ActionId,
    params: &kr_protocol::project::ProjectLocationAuthoriseParams,
    proof: kr_protocol::pairing::OwnerConfirmationProof,
) -> std::result::Result<kr_protocol::project::AuthorisedLocation, ProtocolError> {
    let proven = kr_protocol::project::ProjectLocationAuthoriseParams {
        owner_confirmation: Nullable(Some(proof)),
        ..params.clone()
    };
    let answered: kr_protocol::project::ProjectLocationAuthoriseResult = typed(
        &control
            .mutate(
                Method::ProjectLocationAuthorise,
                action,
                ActionTarget::environment(host.environment_id),
                &proven,
            )
            .await
            .expect("the call reaches the daemon")?,
    );
    match answered.outcome {
        kr_protocol::project::LocationAuthorisation::Authorised { location } => Ok(location),
        kr_protocol::project::LocationAuthorisation::ConfirmationRequired { .. } => {
            panic!("a submission carrying its proof is not answered with another challenge")
        }
    }
}

/// KR-REQ-23.42 and KR-REQ-23.43, and the specification's sensitive owner confirmation: the
/// owner's confirmation of a device's location is bound to that device's four public keys.
///
/// The challenge names all four keys the host holds for the device that holds the grant, a proof
/// for a challenge naming another device's keys authorises nothing, and the confirmation then
/// authorises the location for that grant. The control is the owner's own location, whose
/// challenge names no device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owners_confirmation_of_a_devices_location_names_that_devices_four_keys() {
    use kr_protocol::project::LocationPurpose;

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let first = net_support::Device::create().await;
    let held =
        net_support::pair_with(&host, &first, &owner, net_support::proposal(PROJECT_RIGHTS)).await;
    let second = net_support::Device::create().await;
    let _other = net_support::pair_with(
        &host,
        &second,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let grant = held.grant.grant_id;
    let root = host.work().join("devices");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let params = location_for(&host, &root, LocationPurpose::Source, Some(grant));

    let action = ActionId::new(kr_ipc::new_uuid());
    let request = challenge_of(&mut control, &host, action, &params)
        .await
        .expect("a device's location is given a challenge");
    assert_eq!(
        request.action,
        kr_protocol::pairing::SensitiveAction::EnlargeGrant
    );
    assert_eq!(
        request.destination_keys.0,
        Some(first.keys().public_keys()),
        "the challenge names the device that holds the grant by all four of its keys"
    );
    assert_eq!(request.destination_keys.0, held.public_keys());

    // A challenge that names another device's keys is not this one, and its proof is refused
    // without spending this one.
    let mut elsewhere = request.clone();
    elsewhere.destination_keys = Nullable(Some(second.keys().public_keys()));
    let refusal = authorised_with(
        &mut control,
        &host,
        action,
        &params,
        signed_by(&owner, &elsewhere),
    )
    .await
    .expect_err("a confirmation naming another device's keys authorises nothing");
    assert_eq!(refusal.code, ErrorCode::OwnerConfirmationRequired);

    let location = authorised_with(
        &mut control,
        &host,
        action,
        &params,
        signed_by(&owner, &request),
    )
    .await
    .expect("the confirmation for this device authorises its location");
    assert_eq!(location.grant_id.0, Some(grant));

    // The control: the owner's own location names no device, and is as it always was.
    let own = location_for(&host, host.work(), LocationPurpose::Source, None);
    let own_request = challenge_of(&mut control, &host, ActionId::new(kr_ipc::new_uuid()), &own)
        .await
        .expect("the owner's own location is given a challenge");
    assert!(own_request.destination_keys.0.is_none());

    host.stop().await;
}

/// The same binding at the owner's own seam: a challenge issued for one device's grant does not
/// verify as the confirmation of another device's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_issued_for_one_devices_location_does_not_verify_for_anothers() {
    use kr_project::policy::{Enlargement, OwnerAuthority as _};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let first = net_support::Device::create().await;
    let held =
        net_support::pair_with(&host, &first, &owner, net_support::proposal(PROJECT_RIGHTS)).await;
    let second = net_support::Device::create().await;
    let other = net_support::pair_with(
        &host,
        &second,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let authority =
        kr_controller::project::HostOwner::new(std::sync::Arc::clone(host.network().pairing()));
    let rights: kr_protocol::scalars::CanonicalSet<ActionRight> =
        [ActionRight::ProjectCreate, ActionRight::WorkspaceManage]
            .into_iter()
            .collect();
    let enlargement = |grant| Enlargement {
        action_digest: kr_protocol::scalars::Digest256::from_bytes([0x5a; 32]),
        rights: rights.clone(),
        destination: Some(grant),
    };
    let request = authority
        .challenge(&enlargement(held.grant.grant_id))
        .expect("a challenge for the first device's location");
    assert_eq!(request.destination_keys.0, held.public_keys());
    let proof = signed_by(&owner, &request);
    authority
        .verify(&enlargement(held.grant.grant_id), &proof)
        .expect("it verifies for the device it names");
    let refusal = authority
        .verify(&enlargement(other.grant.grant_id), &proof)
        .expect_err("it does not verify for another device's location");
    assert_eq!(refusal.code, ErrorCode::OwnerConfirmationRequired);
    // And the owner's own enlargement is not this device's: the same digest and rights with no
    // destination are a different confirmation.
    let own = Enlargement {
        destination: None,
        ..enlargement(held.grant.grant_id)
    };
    let refusal = authority
        .verify(&own, &proof)
        .expect_err("a challenge naming a device is not the owner's own location's");
    assert_eq!(refusal.code, ErrorCode::OwnerConfirmationRequired);
    // Spent once, for the device it names.
    authority
        .consume(&enlargement(other.grant.grant_id), &proof)
        .expect_err("it is not spent for another device's location");
    authority
        .consume(&enlargement(held.grant.grant_id), &proof)
        .expect("it is spent for the device it names");
    host.stop().await;
}

/// A device that rotates its notification-preview key after a challenge for its location was
/// issued is not the device the challenge names: the proof neither verifies nor is spent, and the
/// owner confirms again. The control is the same proof before the rotation, which verifies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_for_a_device_that_then_rotated_its_keys_is_not_spent() {
    use kr_project::policy::{Enlargement, OwnerAuthority as _};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let device = net_support::Device::create().await;
    let held = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let authority =
        kr_controller::project::HostOwner::new(std::sync::Arc::clone(host.network().pairing()));
    let enlargement = Enlargement {
        action_digest: kr_protocol::scalars::Digest256::from_bytes([0x6b; 32]),
        rights: [ActionRight::ProjectCreate, ActionRight::WorkspaceManage]
            .into_iter()
            .collect(),
        destination: Some(held.grant.grant_id),
    };
    let request = authority
        .challenge(&enlargement)
        .expect("a challenge for the device's location");
    let proof = signed_by(&owner, &request);
    authority
        .verify(&enlargement, &proof)
        .expect("before the rotation the proof verifies");
    let rotated = host
        .network()
        .devices()
        .update_preview_key(
            held.device_id,
            kr_protocol::scalars::NotificationPreviewKey::from_bytes([0x9c; 32]),
            kr_protocol::ids::DeviceKeyRevision::new(held.device_key_revision.get() + 1),
            || Ok(()),
        )
        .expect("the device rotates its preview key");
    assert!(matches!(
        rotated,
        kr_controller::service::net::devices::PreviewKeyOutcome::Recorded
    ));
    let refusal = authority
        .verify(&enlargement, &proof)
        .expect_err("after the rotation it names keys the device no longer holds");
    assert_eq!(refusal.code, ErrorCode::OwnerConfirmationRequired);
    let refusal = authority
        .consume(&enlargement, &proof)
        .expect_err("and it is not spent");
    assert_eq!(refusal.code, ErrorCode::OwnerConfirmationRequired);
    host.stop().await;
}

/// The acceptance record is where a confirmation is spent, so the device it names is held to the
/// keys it names in the same transaction: a device that rotated its preview key after the owner
/// confirmed, and before the record was written, is not authorised by that confirmation. The
/// controls are the same confirmation before the rotation, and the owner's own location after it,
/// which names no device. A device revoked in the same interval is not authorised either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_confirmation_is_recorded_as_spent_only_while_the_device_holds_the_keys_it_names()
 {
    use kr_project::policy::{Enlargement, OwnerAuthority as _};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let device = net_support::Device::create().await;
    let held = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let authority =
        kr_controller::project::HostOwner::new(std::sync::Arc::clone(host.network().pairing()));
    let rights = || {
        [ActionRight::ProjectCreate, ActionRight::WorkspaceManage]
            .into_iter()
            .collect()
    };
    let enlargement = |digest: u8, destination| Enlargement {
        action_digest: kr_protocol::scalars::Digest256::from_bytes([digest; 32]),
        rights: rights(),
        destination,
    };
    let proof_for = |digest: u8, destination| {
        let request = authority
            .challenge(&enlargement(digest, destination))
            .expect("a challenge for the location");
        signed_by(&owner, &request)
    };
    let now = kr_ipc::now_ms;
    let rows = host.network().pairing().rows();

    let other_device = net_support::Device::create().await;
    let other = net_support::pair_with(
        &host,
        &other_device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;

    // Every challenge is issued before the device rotates its key or the other is revoked.
    let before = proof_for(0x71, Some(held.grant.grant_id));
    let late = proof_for(0x72, Some(held.grant.grant_id));
    let own = proof_for(0x73, None);
    let withdrawn = proof_for(0x74, Some(other.grant.grant_id));

    rows.record_consumed(&before, "project.location", now())
        .expect("the control: while the device holds the keys the confirmation names, it is spent");
    assert!(
        rows.acceptance(before.request.confirmation_id)
            .expect("the acceptance record is read")
            .is_some_and(|accepted| accepted.consumed_at_ms.is_some()),
        "the control's confirmation is recorded as consumed"
    );

    let rotated = host
        .network()
        .devices()
        .update_preview_key(
            held.device_id,
            kr_protocol::scalars::NotificationPreviewKey::from_bytes([0x9d; 32]),
            kr_protocol::ids::DeviceKeyRevision::new(held.device_key_revision.get() + 1),
            || Ok(()),
        )
        .expect("the device rotates its preview key");
    assert!(matches!(
        rotated,
        kr_controller::service::net::devices::PreviewKeyOutcome::Recorded
    ));

    let refusal = rows
        .record_consumed(&late, "project.location", now())
        .expect_err("a confirmation naming keys the device no longer holds is not recorded");
    assert!(
        matches!(
            refusal,
            kr_controller::error::ControllerError::Refused {
                code: ErrorCode::OwnerConfirmationRequired,
                ..
            }
        ),
        "the refusal asks the owner to confirm again, not a store failure: {refusal:?}"
    );
    assert!(
        rows.acceptance(late.request.confirmation_id)
            .expect("the acceptance record is read")
            .is_none(),
        "the refused confirmation leaves no record, so nothing was spent"
    );

    rows.record_consumed(&own, "project.location", now())
        .expect("the control: the owner's own location names no device and is spent");

    // A device revoked after the owner confirmed is not authorised either, whatever keys it held.
    assert!(
        host.network()
            .devices()
            .revoke(other.device_id, now())
            .expect("the other device is revoked")
    );
    let refusal = rows
        .record_consumed(&withdrawn, "project.location", now())
        .expect_err("a confirmation naming a device that is no longer paired is not recorded");
    assert!(
        matches!(
            refusal,
            kr_controller::error::ControllerError::Refused {
                code: ErrorCode::OwnerConfirmationRequired,
                ..
            }
        ),
        "the refusal asks the owner to confirm again: {refusal:?}"
    );
    host.stop().await;
}

/// A device that has not declared all four keys cannot be named in a confirmation, and the owner
/// is told to have it declare them first. Once it has, the same request is given its challenge.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_has_not_declared_its_keys_is_refused_a_confirmation_until_it_does() {
    use kr_protocol::project::LocationPurpose;
    use kr_protocol::sharing::{
        DEVICE_KEYS_DOMAIN, DeviceKeysCompleteParams, DeviceKeysDeclaration,
    };

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    // The row as a host that kept two of the device's keys wrote it.
    let connection = rusqlite::Connection::open(host.registry_database()).expect("the registry");
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("a timeout");
    assert_eq!(
        connection
            .execute(
                "UPDATE network_devices
                    SET stored_envelope_key = NULL, notification_preview = NULL
                  WHERE device_id = ?1",
                rusqlite::params![record.device_id.get().as_bytes().as_slice()],
            )
            .expect("the row is written"),
        1
    );
    let session = net_support::connect(&host, &device, &record).await;
    let root = host.work().join("devices");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let params = location_for(
        &host,
        &root,
        LocationPurpose::Source,
        Some(record.grant.grant_id),
    );
    let refusal = challenge_of(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &params,
    )
    .await
    .expect_err("a device with two keys on record cannot be named");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal
            .message
            .contains("has not declared all four of its public keys")
            && refusal.message.contains("device.keys.complete"),
        "{}",
        refusal.message
    );

    // The control: the device declares its own keys, signed by the key its pairing recorded, and
    // the same request is given its challenge.
    let keys = device.keys().public_keys();
    let declaration = DeviceKeysCompleteParams {
        keys,
        signature: kr_crypto::sign::sign_object(
            &device.keys().authorisation,
            DEVICE_KEYS_DOMAIN,
            &DeviceKeysDeclaration {
                device_id: record.device_id,
                keys,
            },
        )
        .expect("a signature"),
    };
    session
        .mutate(
            Method::DeviceKeysComplete,
            ActionTarget::environment(host.environment_id),
            None,
            &ParamsValue::empty(),
            &declaration,
            LIFETIME,
        )
        .await
        .expect("the device declares its own keys");
    let request = challenge_of(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &params,
    )
    .await
    .expect("with its keys declared the device is named");
    assert_eq!(request.destination_keys.0, Some(keys));
    session.close();
    host.stop().await;
}

// ----- the five repository operations on a host that proves Git's reads confined -------------

/// Starts a host, or returns none and says so when it does not prove Git's reads confined: the
/// test that asked for one is not run there.
async fn qualified_host(owner: &DeviceKeys, test: &str) -> Option<Host> {
    let host = Host::start_holding_effects(owner).await;
    let proved = host.controller().qualification();
    if proved.qualifies() {
        return Some(host);
    }
    println!(
        "not exercised: {test} needs a host that proves Git's reads confined, and this one does \
         not ({:?}: {})",
        proved.refusal(),
        proved.detail()
    );
    host.stop().await;
    None
}

/// Authorises `path` for `purpose` as the owner does, for the device that holds `grant`.
async fn authorise_for(
    control: &mut LocalClient,
    host: &Host,
    owner: &DeviceKeys,
    path: &Path,
    purpose: kr_protocol::project::LocationPurpose,
    grant: kr_protocol::ids::GrantId,
) -> kr_protocol::project::AuthorisedLocation {
    let params = location_for(host, path, purpose, Some(grant));
    let action = ActionId::new(kr_ipc::new_uuid());
    let request = challenge_of(control, host, action, &params)
        .await
        .expect("the device's location is given a challenge");
    authorised_with(control, host, action, &params, signed_by(owner, &request))
        .await
        .expect("the owner's confirmation authorises the device's location")
}

/// Binds a repository to a source location as the owner does, and returns the challenge's
/// destination: the keys of the device the location is for.
async fn bind_for(
    control: &mut LocalClient,
    host: &Host,
    owner: &DeviceKeys,
    project: kr_protocol::ids::ProjectRepositoryId,
    location: kr_protocol::ids::ProjectLocationId,
) -> Option<kr_protocol::pairing::DevicePublicKeys> {
    use kr_protocol::project::{
        LocationAttachment, ProjectLocationAttachParams, ProjectLocationAttachResult,
    };

    let params = ProjectLocationAttachParams {
        project_repository_id: project,
        location_id: Nullable::some(location),
        owner_confirmation: Nullable::null(),
    };
    let action = ActionId::new(kr_ipc::new_uuid());
    let target = ActionTarget::environment(host.environment_id);
    let first: ProjectLocationAttachResult = typed(
        &control
            .mutate(
                Method::ProjectLocationAttach,
                action,
                target.clone(),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("a binding's first submission is answered"),
    );
    let LocationAttachment::ConfirmationRequired { request } = first.outcome else {
        panic!("a binding's first submission is answered with its challenge");
    };
    let named = request.destination_keys.0;
    let proven = ProjectLocationAttachParams {
        owner_confirmation: Nullable::some(signed_by(owner, &request)),
        ..params
    };
    let second: ProjectLocationAttachResult = typed(
        &control
            .mutate(Method::ProjectLocationAttach, action, target, &proven)
            .await
            .expect("the call reaches the daemon")
            .expect("the owner's confirmation binds the repository"),
    );
    assert!(
        matches!(second.outcome, LocationAttachment::Bound { .. }),
        "the repository is bound"
    );
    named
}

/// A host that proves Git's reads confined, a paired device, the two locations the owner
/// authorised for its grant over one directory, and the owner's own repository in that directory,
/// bound to the source location.
struct Granted {
    host: Host,
    control: LocalClient,
    /// The device's own endpoint, which has to live as long as its connection does.
    _device: net_support::Device,
    session: Session,
    owner: DeviceKeys,
    record: kr_controller::service::net::devices::DeviceRecord,
    /// The directory both locations are over.
    root: PathBuf,
    source: kr_protocol::project::AuthorisedLocation,
    destination: kr_protocol::project::AuthorisedLocation,
    project: kr_protocol::ids::ProjectRepositoryId,
}

impl Granted {
    /// Sets the scene, or returns none and says so on a host that does not qualify.
    async fn on_a_qualified_host(test: &str) -> Option<Self> {
        Self::on_a_qualified_host_holding(test, PROJECT_RIGHTS).await
    }

    /// Sets the scene for a device that holds `rights`.
    async fn on_a_qualified_host_holding(test: &str, rights: &[ActionRight]) -> Option<Self> {
        Self::on_a_qualified_host_with(test, rights, |_| {}).await
    }

    /// Sets the scene for a device that holds `rights` under the grant `adjust` leaves.
    async fn on_a_qualified_host_with(
        test: &str,
        rights: &[ActionRight],
        adjust: impl FnOnce(&mut kr_protocol::pairing::ProposedGrant),
    ) -> Option<Self> {
        use kr_protocol::project::LocationPurpose;

        let owner = DeviceKeys::generate().expect("owner keys");
        let host = qualified_host(&owner, test).await?;
        let mut control = host.client().await;
        let device = net_support::Device::create().await;
        let mut proposal = a_proposal_holding(rights);
        adjust(&mut proposal);
        let record = net_support::pair_with(&host, &device, &owner, proposal).await;
        let session = net_support::connect(&host, &device, &record).await;
        let grant = record.grant.grant_id;
        let root = host.work().join("granted");
        std::fs::create_dir(&root).expect("a directory to authorise");
        repository(&root, "src");
        // A directory wanted as a destination and as a source is authorised twice.
        let source = authorise_for(
            &mut control,
            &host,
            &owner,
            &root,
            LocationPurpose::Source,
            grant,
        )
        .await;
        let destination = authorise_for(
            &mut control,
            &host,
            &owner,
            &root,
            LocationPurpose::Destination,
            grant,
        )
        .await;
        let adopted: ProjectAdoptResult = typed(
            &local_mutation(
                &mut control,
                host.environment_id,
                Method::ProjectAdopt,
                &ProjectAdoptParams {
                    destination: DestinationRequest {
                        environment_id: host.environment_id,
                        parent: kr_protocol::project::DestinationParent::Host {
                            path: root.display().to_string(),
                        },
                        name: "src".to_owned(),
                    },
                    label: "src".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the owner adopts the repository in the directory"),
        );
        let project = adopted.project.project_repository_id;
        let named = bind_for(&mut control, &host, &owner, project, source.location_id).await;
        assert_eq!(
            named,
            record.public_keys(),
            "binding a repository to the device's location names that device's four keys"
        );
        Some(Self {
            host,
            control,
            _device: device,
            session,
            owner,
            record,
            root,
            source,
            destination,
            project,
        })
    }

    /// A clone into the destination location, from `source`.
    fn clone_into(&self, name: &str, source: CloneSource) -> ProjectCloneParams {
        ProjectCloneParams {
            destination: self.in_destination(name),
            label: name.to_owned(),
            source,
        }
    }

    /// A name beneath the destination location.
    fn in_destination(&self, name: &str) -> DestinationRequest {
        DestinationRequest {
            environment_id: self.host.environment_id,
            parent: kr_protocol::project::DestinationParent::Location {
                location_id: self.destination.location_id,
            },
            name: name.to_owned(),
        }
    }

    /// A clone from the repository the owner bound to the source location.
    fn clone_of_src(&self, name: &str) -> ProjectCloneParams {
        self.clone_into(
            name,
            CloneSource::Location {
                location_id: self.source.location_id,
                relative_path: "src".to_owned(),
            },
        )
    }

    /// A working copy of `project`, made beneath the destination location.
    fn working_copy(
        &self,
        project: kr_protocol::ids::ProjectRepositoryId,
        name: &str,
    ) -> WorkspaceCreateParams {
        WorkspaceCreateParams {
            isolation: Nullable::some(IsolationMechanism::IndependentClone),
            destination: Nullable::some(self.in_destination(name)),
            ..workspace_params(&self.host, project, name)
        }
    }

    /// What the device was told, when it asked for `method` and was refused.
    async fn refused<P: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &P,
    ) -> ClientError {
        remote_mutation(&self.session, self.host.environment_id, method, params)
            .await
            .expect_err("the device is refused")
    }

    async fn stop(self) {
        self.session.close();
        self.host.stop().await;
    }
}

/// KR-REQ-23.42 and KR-REQ-23.43: on a host that proves Git's reads confined, a device clones,
/// makes a working copy and removes it, inside the locations the owner authorised for its grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_clones_makes_a_working_copy_and_removes_it_inside_its_granted_location() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host(
        "a_device_clones_makes_a_working_copy_and_removes_it_inside_its_granted_location",
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;

    // A clone, from the source location into the destination location.
    let cloned: ProjectCloneResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::ProjectClone,
            &granted.clone_of_src("clone"),
        )
        .await
        .expect("the device clones inside its granted location"),
    );
    assert_eq!(cloned.operation.state, OperationState::Completed);
    assert_eq!(
        std::fs::read_to_string(granted.root.join("clone/README.md")).expect("the clone's file"),
        "a repository\n",
        "the clone holds what was committed"
    );

    // A working copy of the owner's repository, made through the source location it is bound to
    // and carrying the file the owner changed since the commit.
    let created: WorkspaceCreateResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::WorkspaceCreate,
            &granted.working_copy(granted.project, "review"),
        )
        .await
        .expect("the device makes a working copy inside its granted location"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace");
    assert_eq!(
        std::fs::read_to_string(granted.root.join("review/README.md")).expect("the working copy"),
        "changed after the commit\n",
        "the working copy carries the owner's dirty file"
    );

    // And the removal, which takes the working copy's files with it.
    let removed: WorkspaceRemoveResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::WorkspaceRemove,
            &WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable::null(),
            },
        )
        .await
        .expect("the device removes the working copy it made"),
    );
    assert!(removed.working_files_removed);
    assert!(
        !granted.root.join("review").exists(),
        "the working copy's directory is gone"
    );
    assert!(
        granted.root.join("src/README.md").is_file() && granted.root.join("clone/.git").is_dir(),
        "and nothing else was removed"
    );
    granted.stop().await;
}

/// A place on the host as a device is given it: withheld as a path is, the way the directory of a
/// materialisation is.
fn withhold_the_place(place: &mut String) {
    *place = kr_protocol::hostinfo::export::withheld(
        kr_protocol::hostinfo::export::ContentClass::Path,
        place,
    );
}

/// The repository a clone was made from, when it is a place on the host, as a device is given it.
fn withhold_the_source(remote: &mut Nullable<RemoteSpecification>) {
    if let Some(remote) = remote.0.as_mut()
        && remote.transport == RemoteTransport::LocalPath
    {
        withhold_the_place(&mut remote.url);
    }
}

/// A working copy the device made beneath its destination location, by name.
async fn a_working_copy(granted: &Granted, name: &str) -> kr_protocol::ids::WorkspaceId {
    let created: WorkspaceCreateResult = typed(
        &remote_mutation(
            &granted.session,
            granted.host.environment_id,
            Method::WorkspaceCreate,
            &granted.working_copy(granted.project, name),
        )
        .await
        .expect("the device makes a working copy inside its granted location"),
    );
    created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id
}

/// What an apply of `version` to `workspace` expects the file `README.md` to hold, as the caller
/// read it.
fn expecting_readme(
    root: &Path,
    workspace: kr_protocol::ids::WorkspaceId,
    version: kr_protocol::changeset::VersionRef,
    name: &str,
) -> kr_protocol::changeset::DiffApplyParams {
    let destination = kr_protocol::changeset::DestinationClass::SharedExisting;
    kr_protocol::changeset::DiffApplyParams {
        change_set_id: version.change_set_id,
        version: version.version,
        destination,
        workspace_id: Nullable::some(workspace),
        expected_reference: Nullable::null(),
        affected: vec![kr_protocol::changeset::AffectedVersion {
            path: "README.md".to_owned(),
            expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(
                &std::fs::read(root.join(name).join("README.md")).expect("the file as it is"),
            )),
            expected_index_object_id: Nullable::null(),
            expected_index_mode: Nullable::null(),
            check_index: false,
        }],
        paths: Vec::new(),
        preflight_only: false,
        acknowledged_limitations: kr_changeset::apply::limitations(destination),
    }
}

/// KR-REQ-23.44: on a host that proves Git's reads confined, a device that holds the rights
/// captures a working copy, reads its diff, and applies and reverts a version in another, each
/// inside the location the owner authorised for its grant. The answers name no path of this host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_captures_reads_applies_and_reverts_inside_the_location_its_grant_names() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_holding(
        "a_device_captures_reads_applies_and_reverts_inside_the_location_its_grant_names",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let second = a_working_copy(&granted, "second").await;

    // A capture of the working copy that carries the owner's dirty file.
    let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::ChangesetCapture,
            &a_capture_of(review),
        )
        .await
        .expect("the device captures a working copy inside its granted location"),
    );
    assert!(
        captured
            .version
            .changes
            .iter()
            .any(|changed| changed.path == "README.md"),
        "the version holds the dirty file: {:?}",
        captured.version.changes
    );
    let version = kr_protocol::changeset::VersionRef {
        change_set_id: captured.version.change_set_id,
        version: captured.version.version,
    };

    // The diff of the live working copy, read through the same location.
    let diff: kr_protocol::changeset::DiffReadResult = granted
        .session
        .read(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(review),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect("the device reads a working copy's diff inside its granted location");
    assert!(
        diff.tracked.iter().any(|entry| entry.path == "README.md"),
        "{:?}",
        diff.tracked
    );

    // Another working copy, put back to the committed file, takes the version, and gives it up.
    std::fs::write(granted.root.join("second/README.md"), "a repository\n").expect("the file");
    let applied: kr_protocol::changeset::DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffApply,
            &expecting_readme(&granted.root, second, version, "second"),
        )
        .await
        .expect("the device applies a version inside its granted location"),
    );
    assert_eq!(
        applied.outcome.0,
        Some(kr_protocol::changeset::ApplyOutcomeClass::Applied),
        "{applied:?}"
    );
    assert_eq!(
        std::fs::read_to_string(granted.root.join("second/README.md")).expect("the file"),
        "changed after the commit\n",
        "the version's content is in the working copy"
    );
    let reverted: kr_protocol::changeset::DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffRevert,
            &expecting_readme(&granted.root, second, version, "second"),
        )
        .await
        .expect("the device reverts a version inside its granted location"),
    );
    assert_eq!(
        reverted.outcome.0,
        Some(kr_protocol::changeset::ApplyOutcomeClass::Applied),
        "{reverted:?}"
    );
    assert_eq!(
        std::fs::read_to_string(granted.root.join("second/README.md")).expect("the file"),
        "a repository\n",
        "the base's content is back"
    );
    // Nothing the device is told names a directory of this host.
    let root = granted.root.display().to_string();
    for told in [format!("{applied:?}"), format!("{reverted:?}")] {
        assert!(!told.contains(&root), "{told}");
    }
    // The host's own sentence about each path is replaced by its class and length.
    for answer in [&applied, &reverted] {
        assert!(!answer.progress.is_empty(), "{answer:?}");
        for progress in &answer.progress {
            assert!(
                progress.detail.starts_with("[message withheld, "),
                "{progress:?}"
            );
        }
    }
    granted.stop().await;
}

/// KR-REQ-23.44: a device reaches a working copy through the location the owner authorised for its
/// own grant and through nothing else. One the owner made at a path of its own, with no location,
/// is refused for capture, diff and apply, whatever the device holds, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reaches_no_working_copy_through_a_location_that_is_not_its_own() {
    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host_holding(
        "a_device_reaches_no_working_copy_through_a_location_that_is_not_its_own",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    // The owner's own working copy, made at a path, through no location.
    let owners: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut granted.control,
            env,
            Method::WorkspaceCreate,
            &WorkspaceCreateParams {
                isolation: Nullable::some(IsolationMechanism::IndependentClone),
                ..workspace_params(&granted.host, granted.project, "owners")
            },
        )
        .await
        .expect("the owner makes a working copy at a path"),
    );
    let owners = owners
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let before = std::fs::read(granted.host.work().join("owners/README.md")).expect("the file");

    let captured = granted
        .refused(Method::ChangesetCapture, &a_capture_of(owners))
        .await;
    assert_eq!(captured.code(), ErrorCode::PermissionDenied);
    assert!(withheld(&captured), "{captured}");
    let diff = granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(owners),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect_err("the diff of a working copy no location reaches");
    assert_eq!(diff.code(), ErrorCode::PermissionDenied);
    assert!(withheld(&diff), "{diff}");
    // And a version cannot be applied onto it, whichever version it is.
    let review = a_working_copy(&granted, "review").await;
    let version: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::ChangesetCapture,
            &a_capture_of(review),
        )
        .await
        .expect("the device captures its own working copy"),
    );
    let version = kr_protocol::changeset::VersionRef {
        change_set_id: version.version.change_set_id,
        version: version.version.version,
    };
    let applied = granted
        .refused(
            Method::DiffApply,
            &expecting_readme(granted.host.work(), owners, version, "owners"),
        )
        .await;
    assert_eq!(applied.code(), ErrorCode::PermissionDenied);
    assert!(withheld(&applied), "{applied}");
    assert_eq!(
        std::fs::read(granted.host.work().join("owners/README.md")).expect("the file"),
        before,
        "nothing was written to it"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: the repository's own tree is reached through the source location the owner bound
/// it to, which lends a read. A device captures it and reads its diff there, and is refused a write
/// to it, whatever rights it holds, with the tree as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_the_repositorys_own_tree_through_its_source_location_and_writes_none_of_it()
{
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_holding(
        "a_device_reads_the_repositorys_own_tree_through_its_source_location_and_writes_none_of_it",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    // The device takes the repository's own tree as a working copy.
    let shared: WorkspaceCreateResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::WorkspaceCreate,
            &WorkspaceCreateParams {
                kind: WorkspaceKind::SharedExisting,
                isolation: Nullable::null(),
                destination: Nullable::null(),
                // A shared working copy is the user's own tree, in which every class stays.
                policy: InclusionPolicy {
                    dirty_files: InclusionChoice::Include,
                    untracked_files: InclusionChoice::Include,
                    submodules: InclusionChoice::Include,
                    binary_files: InclusionChoice::Include,
                    generated_artefacts: InclusionChoice::Include,
                },
                ..workspace_params(&granted.host, granted.project, "tree")
            },
        )
        .await
        .expect("the device takes the repository's own tree through its source location"),
    );
    let shared = shared
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let before = std::fs::read(granted.root.join("src/README.md")).expect("the file");

    let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::ChangesetCapture,
            &a_capture_of(shared),
        )
        .await
        .expect("a read of the tree through its source location"),
    );
    let version = kr_protocol::changeset::VersionRef {
        change_set_id: captured.version.change_set_id,
        version: captured.version.version,
    };
    granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(shared),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect("a diff of the tree through its source location");
    for method in [Method::DiffApply, Method::DiffRevert] {
        let refused = granted
            .refused(
                method,
                &expecting_readme(&granted.root, shared, version, "src"),
            )
            .await;
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{method:?}");
        assert!(withheld(&refused), "{method:?}: {refused}");
    }
    assert_eq!(
        std::fs::read(granted.root.join("src/README.md")).expect("the file"),
        before,
        "the repository's own tree was not written"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: the rights decide, exactly. A device that holds the rights to make a working copy
/// and not the right to capture, to read files or to apply a diff is refused each of the three
/// by the right it lacks, and the working copy it made is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_without_the_right_captures_reads_and_applies_nothing() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host(
        "a_device_without_the_right_captures_reads_and_applies_nothing",
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let before = std::fs::read(granted.root.join("review/README.md")).expect("the file");

    let captured = granted
        .refused(Method::ChangesetCapture, &a_capture_of(review))
        .await;
    assert_eq!(captured.code(), ErrorCode::PermissionDenied);
    let diff = granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(review),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect_err("a read without the right to read files");
    assert_eq!(diff.code(), ErrorCode::PermissionDenied);
    // A version the owner captured, applied by a device that may not apply a diff.
    let mut control = granted.host.client().await;
    let version: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &local_mutation(
            &mut control,
            env,
            Method::ChangesetCapture,
            &a_capture_of(review),
        )
        .await
        .expect("the owner captures the working copy"),
    );
    let version = kr_protocol::changeset::VersionRef {
        change_set_id: version.version.change_set_id,
        version: version.version.version,
    };
    for method in [Method::DiffApply, Method::DiffRevert] {
        let refused = granted
            .refused(
                method,
                &expecting_readme(&granted.root, review, version, "review"),
            )
            .await;
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{method:?}");
    }
    assert_eq!(
        std::fs::read(granted.root.join("review/README.md")).expect("the file"),
        before,
        "nothing was written to the working copy"
    );
    granted.stop().await;
}

// ----- what a device's working-tree request may take, and where it may write ------------------

/// The version a record names.
fn named_by(
    record: &kr_protocol::changeset::ChangeSetVersionRecord,
) -> kr_protocol::changeset::VersionRef {
    kr_protocol::changeset::VersionRef {
        change_set_id: record.change_set_id,
        version: record.version,
    }
}

/// The version the owner's capture of `workspace` over the owner's own socket records, for
/// `session` when one is named.
async fn owner_captures(
    granted: &mut Granted,
    workspace: kr_protocol::ids::WorkspaceId,
    session: Option<SessionId>,
) -> kr_protocol::changeset::VersionRef {
    let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &local_mutation(
            &mut granted.control,
            granted.host.environment_id,
            Method::ChangesetCapture,
            &kr_protocol::changeset::ChangesetCaptureParams {
                session_id: Nullable(session),
                ..a_capture_of(workspace)
            },
        )
        .await
        .expect("the owner captures the working copy"),
    );
    named_by(&captured.version)
}

/// The version the device captures of its own `workspace`.
async fn device_captures(
    granted: &Granted,
    workspace: kr_protocol::ids::WorkspaceId,
) -> kr_protocol::changeset::VersionRef {
    let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &remote_mutation(
            &granted.session,
            granted.host.environment_id,
            Method::ChangesetCapture,
            &a_capture_of(workspace),
        )
        .await
        .expect("the device captures its own working copy"),
    );
    named_by(&captured.version)
}

/// The number of the newest version of a change set, as the owner reads it.
async fn newest_version_of(
    granted: &mut Granted,
    change_set_id: kr_protocol::ids::ChangeSetId,
) -> u64 {
    let read: kr_protocol::changeset::ChangesetReadResult = locally(
        &mut granted.control,
        Method::ChangesetRead,
        &kr_protocol::changeset::ChangesetReadParams {
            change_set_id,
            version: Nullable::null(),
        },
    )
    .await;
    read.version.version.get()
}

/// A device that is paired to reach only the session `session`, and the scene it works in.
async fn granted_for_one_session(test: &str, session: SessionId) -> Option<Granted> {
    use kr_protocol::grant::SessionSelector;

    Granted::on_a_qualified_host_with(test, CHANGE_RIGHTS, |grant| {
        grant.session_selector = SessionSelector::These {
            session_ids: [session].into_iter().collect(),
        };
    })
    .await
}

/// KR-REQ-23.44: an apply and a revert install the content of one recorded version, so the version
/// has to be inside the device's grant by the rule every other read of a version is held to. A
/// version captured for no session is out of a grant that names one; the refusal comes before
/// anything is read or written, and says what it says of a version that does not exist. The
/// control is the version captured for the session the grant names, which the same device applies
/// and reverts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_applies_and_reverts_no_version_its_grant_does_not_reach() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DestinationClass, DiffApplyResult};

    let _place = take_a_place().await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let Some(mut granted) = granted_for_one_session(
        "a_device_applies_and_reverts_no_version_its_grant_does_not_reach",
        session,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let second = a_working_copy(&granted, "second").await;
    let inside = owner_captures(&mut granted, review, Some(session)).await;
    let outside = owner_captures(&mut granted, review, None).await;
    let root = granted.root.clone();
    let readme = root.join("second/README.md");
    std::fs::write(&readme, "a repository\n").expect("the file");

    for method in [Method::DiffApply, Method::DiffRevert] {
        let refused = granted
            .refused(method, &expecting_readme(&root, second, outside, "second"))
            .await;
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{method:?}");
        assert!(
            said(&refused).contains("does not reach change set"),
            "{method:?}: {refused}"
        );
        assert_eq!(
            std::fs::read_to_string(&readme).expect("the file"),
            "a repository\n",
            "{method:?}: the working copy is as it was"
        );
    }

    // A proposal that names no workspace was refused for the missing workspace after the version's
    // manifest had been read, which told a device whether the version exists. It is refused for
    // the grant first, in the words a version nobody recorded is refused in.
    let bare =
        |version: kr_protocol::changeset::VersionRef| kr_protocol::changeset::DiffApplyParams {
            destination: DestinationClass::Proposal,
            workspace_id: Nullable::null(),
            affected: Vec::new(),
            acknowledged_limitations: kr_changeset::apply::limitations(DestinationClass::Proposal),
            ..expecting_readme(&root, second, version, "second")
        };
    let nobody_recorded = kr_protocol::changeset::VersionRef {
        change_set_id: kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid()),
        version: outside.version,
    };
    let mut told = Vec::new();
    for version in [outside, nobody_recorded] {
        let refused = granted.refused(Method::DiffApply, &bare(version)).await;
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
        told.push(said(&refused).replace(&version.change_set_id.to_string(), "<change set>"));
    }
    assert_eq!(
        told[0], told[1],
        "an existing version and a missing one are refused alike"
    );
    assert!(told[0].contains("does not reach change set"), "{}", told[0]);
    // The control for the proposal: a version the grant reaches gets past the scope and meets the
    // missing workspace.
    let reached = granted.refused(Method::DiffApply, &bare(inside)).await;
    assert_eq!(reached.code(), ErrorCode::InvalidArgument, "{reached}");

    // The control for the two: the version captured for the session is applied and reverted.
    let applied: DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffApply,
            &expecting_readme(&root, second, inside, "second"),
        )
        .await
        .expect("a version the grant reaches is applied"),
    );
    assert_eq!(
        applied.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{applied:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&readme).expect("the file"),
        "changed after the commit\n"
    );
    let reverted: DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffRevert,
            &expecting_readme(&root, second, inside, "second"),
        )
        .await
        .expect("a version the grant reaches is reverted"),
    );
    assert_eq!(
        reverted.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{reverted:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&readme).expect("the file"),
        "a repository\n"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: a capture that names a change set adds a version to it, and answers with the
/// change set's label and its number of versions, so the change set has to be inside the device's
/// grant as a read of it is. One the grant does not reach is refused in the words a change set
/// nobody made is refused in, and gets no version. The control is the change set captured for the
/// session the grant names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_adds_no_version_to_a_change_set_its_grant_does_not_reach() {
    let _place = take_a_place().await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let Some(mut granted) = granted_for_one_session(
        "a_device_adds_no_version_to_a_change_set_its_grant_does_not_reach",
        session,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let inside = owner_captures(&mut granted, review, Some(session)).await;
    let outside = owner_captures(&mut granted, review, None).await;
    let appending = |change_set_id: kr_protocol::ids::ChangeSetId| {
        kr_protocol::changeset::ChangesetCaptureParams {
            change_set_id: Nullable::some(change_set_id),
            ..a_capture_of(review)
        }
    };
    let nobody_made = kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid());
    let mut told = Vec::new();
    for change_set_id in [outside.change_set_id, nobody_made] {
        let refused = granted
            .refused(Method::ChangesetCapture, &appending(change_set_id))
            .await;
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
        told.push(said(&refused).replace(&change_set_id.to_string(), "<change set>"));
    }
    assert_eq!(
        told[0], told[1],
        "an existing change set and a missing one are refused alike"
    );
    assert!(told[0].contains("does not reach change set"), "{}", told[0]);
    assert_eq!(
        newest_version_of(&mut granted, outside.change_set_id).await,
        1,
        "the refused capture added no version"
    );

    let appended: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::ChangesetCapture,
            &appending(inside.change_set_id),
        )
        .await
        .expect("a change set the grant reaches takes a version"),
    );
    assert_eq!(appended.version.version.get(), 2);
    assert_eq!(
        newest_version_of(&mut granted, inside.change_set_id).await,
        2
    );
    granted.stop().await;
}

/// KR-REQ-23.44 and section 9: a device that appended a version to a change set and lost the reply
/// asks again on a new connection after the owner added a newer version that the device's grant
/// does not reach. It is answered from the record, because what its grant has to reach is the
/// version it recorded, and not whichever version of the change set is the newest now. The control
/// is a new capture appended on the same change set, which the grant now refuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_an_appended_capture_is_held_to_the_version_it_recorded() {
    use kr_protocol::changeset::ChangesetCaptureResult;

    let _place = take_a_place().await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let Some(mut granted) = granted_for_one_session(
        "a_repeat_of_an_appended_capture_is_held_to_the_version_it_recorded",
        session,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let target = net_support::on_the_session(&granted.host, session);
    let review = a_working_copy(&granted, "review").await;
    let first = owner_captures(&mut granted, review, Some(session)).await;
    let appending = kr_protocol::changeset::ChangesetCaptureParams {
        change_set_id: Nullable::some(first.change_set_id),
        session_id: Nullable::some(session),
        ..a_capture_of(review)
    };

    let device =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    device.claim();
    let window = device.action_window_id();
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let appended: ChangesetCaptureResult = typed(
        &device
            .mutate_in(
                window.clone(),
                Method::ChangesetCapture,
                action_id,
                target.clone(),
                &appending,
            )
            .await
            .expect("a change set the grant reaches takes a version"),
    );
    assert_eq!(appended.version.version.get(), 2);

    // The owner adds a version that records no session, which the grant does not reach.
    let newest: ChangesetCaptureResult = typed(
        &local_mutation(
            &mut granted.control,
            env,
            Method::ChangesetCapture,
            &kr_protocol::changeset::ChangesetCaptureParams {
                change_set_id: Nullable::some(first.change_set_id),
                ..a_capture_of(review)
            },
        )
        .await
        .expect("the owner appends a version"),
    );
    assert_eq!(newest.version.version.get(), 3);
    let refused = device
        .mutate_in(
            window.clone(),
            Method::ChangesetCapture,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &appending,
        )
        .await
        .expect_err("a new capture appended on a change set whose newest version is out of scope");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    device.close();

    let again =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    again.claim();
    let repeated: ChangesetCaptureResult = typed(
        &again
            .mutate_in(
                window,
                Method::ChangesetCapture,
                action_id,
                target,
                &appending,
            )
            .await
            .expect("the repeat is answered from the record of the version it recorded"),
    );
    assert_eq!(repeated, appended);
    again.close();
    granted.stop().await;
}

/// What each of the four working-tree methods is told when it names `workspace`, a working copy at
/// `root/name` that this device's grant does not reach, with a version the device may apply: a
/// refusal, with the working copy as it was.
async fn is_refused_all_four_on(
    granted: &Granted,
    workspace: kr_protocol::ids::WorkspaceId,
    version: kr_protocol::changeset::VersionRef,
    root: &Path,
    name: &str,
    why: &str,
) {
    let before = std::fs::read(root.join(name).join("README.md")).expect("the file");
    let captured = granted
        .refused(Method::ChangesetCapture, &a_capture_of(workspace))
        .await;
    assert_eq!(
        captured.code(),
        ErrorCode::PermissionDenied,
        "{why}: {captured}"
    );
    let diff = granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(workspace),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect_err("a diff of a working copy the grant does not reach");
    assert_eq!(diff.code(), ErrorCode::PermissionDenied, "{why}: {diff}");
    for method in [Method::DiffApply, Method::DiffRevert] {
        let refused = granted
            .refused(method, &expecting_readme(root, workspace, version, name))
            .await;
        assert_eq!(
            refused.code(),
            ErrorCode::PermissionDenied,
            "{why}: {method:?}: {refused}"
        );
    }
    assert_eq!(
        std::fs::read(root.join(name).join("README.md")).expect("the file"),
        before,
        "{why}: nothing was written to it"
    );
}

/// A working copy the owner makes in a destination location of its own, of a repository of its own
/// that is bound to a source location of its own. Returns the working copy and the directory the
/// location covers, which holds it under `name`.
async fn owners_copy_in_its_own_location(
    granted: &mut Granted,
    name: &str,
) -> (kr_protocol::ids::WorkspaceId, PathBuf) {
    use kr_protocol::project::{DestinationParent, LocationPurpose};

    let env = granted.host.environment_id;
    let root = granted.host.work().join(format!("{name}-root"));
    std::fs::create_dir(&root).expect("a directory to authorise");
    let destination = authorise_owner_location(
        &mut granted.control,
        &granted.host,
        &granted.owner,
        &root,
        LocationPurpose::Destination,
    )
    .await;
    let source_root = granted.host.work().join(format!("{name}-source-root"));
    std::fs::create_dir(&source_root).expect("a directory to authorise");
    repository(&source_root, "src");
    let source = authorise_owner_location(
        &mut granted.control,
        &granted.host,
        &granted.owner,
        &source_root,
        LocationPurpose::Source,
    )
    .await;
    let adopted: ProjectAdoptResult = typed(
        &local_mutation(
            &mut granted.control,
            env,
            Method::ProjectAdopt,
            &ProjectAdoptParams {
                destination: DestinationRequest {
                    environment_id: env,
                    parent: DestinationParent::Host {
                        path: source_root.display().to_string(),
                    },
                    name: "src".to_owned(),
                },
                label: format!("{name}-source"),
                flow: AdoptionFlow::ExistingCheckout,
            },
        )
        .await
        .expect("the owner adopts its own repository"),
    );
    bind_for(
        &mut granted.control,
        &granted.host,
        &granted.owner,
        adopted.project.project_repository_id,
        source.location_id,
    )
    .await;
    let created: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut granted.control,
            env,
            Method::WorkspaceCreate,
            &WorkspaceCreateParams {
                isolation: Nullable::some(IsolationMechanism::IndependentClone),
                destination: Nullable::some(DestinationRequest {
                    environment_id: env,
                    parent: DestinationParent::Location {
                        location_id: destination.location_id,
                    },
                    name: name.to_owned(),
                }),
                ..workspace_params(&granted.host, adopted.project.project_repository_id, name)
            },
        )
        .await
        .expect("the owner makes a working copy in its own location"),
    );
    let workspace = created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    (workspace, root)
}

/// KR-REQ-23.44: a device reaches a working copy through a location the owner authorised for its
/// own grant. A working copy in the owner's own location, or in the device's own location after
/// the owner withdrew it, is refused for all four methods and nothing is written. The control is
/// the device's own working copy, which it captures and reads before the withdrawal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reaches_no_working_copy_in_the_owners_location_or_a_withdrawn_one() {
    use kr_protocol::project::ProjectLocationWithdrawParams;

    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host_holding(
        "a_device_reaches_no_working_copy_in_the_owners_location_or_a_withdrawn_one",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let version = device_captures(&granted, review).await;
    granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(review),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect("the control: the device reads its own working copy");

    // A working copy the owner makes in its own destination location.
    let (owners_copy, owners_root) = owners_copy_in_its_own_location(&mut granted, "owners").await;
    is_refused_all_four_on(
        &granted,
        owners_copy,
        version,
        &owners_root,
        "owners",
        "the working copy in the owner's location",
    )
    .await;

    // The owner withdraws the device's own destination location: the working copy it made through
    // it is no longer the device's to reach.
    local_mutation(
        &mut granted.control,
        env,
        Method::ProjectLocationWithdraw,
        &ProjectLocationWithdrawParams {
            location_id: granted.destination.location_id,
        },
    )
    .await
    .expect("the owner withdraws the location");
    let root = granted.root.clone();
    is_refused_all_four_on(
        &granted,
        review,
        version,
        &root,
        "review",
        "a withdrawn location",
    )
    .await;
    granted.stop().await;
}

/// When the owner withdraws a device's location during an apply.
#[derive(Clone, Copy)]
enum WithdrawnAt {
    /// Between two paths, once the first is written and confirmed.
    BetweenPaths,
    /// Once the first path is staged and its destination's permissions are carried, and before
    /// the checks that decide its rename.
    BeforePublishing,
    /// As `BeforePublishing`, together with another writer's change to the first path's
    /// destination.
    BeforePublishingAndWritten,
    /// After the last check of the first path, immediately before its rename.
    AfterTheLastCheck,
}

/// Applies a version of two paths to a working copy of a device twice, and returns what the second
/// apply was told and how many of its paths are in the working copy. The first path is
/// `README.md`; the second is an untracked file at `second`. The first apply is the control: the
/// location stands, and both paths are written. During the second the owner withdraws the location
/// at `at`.
async fn apply_two_paths_while_the_owner_withdraws_the_location(
    test: &str,
    at: WithdrawnAt,
    second: &str,
) -> Option<(
    std::result::Result<ParamsValue, ClientError>,
    usize,
    Granted,
)> {
    use kr_protocol::changeset::{AffectedVersion, ApplyOutcomeClass, DiffApplyResult};

    let granted = Granted::on_a_qualified_host_holding(test, CHANGE_RIGHTS).await?;
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let untracked = granted.root.join("review").join(second);
    std::fs::create_dir_all(untracked.parent().expect("a path beneath the working copy"))
        .expect("the directory of an untracked file");
    std::fs::write(&untracked, "an untracked file\n").expect("an untracked file");
    let version = device_captures(&granted, review).await;
    let mut destinations = Vec::new();
    for name in ["control", "withdrawn"] {
        let workspace = a_working_copy(&granted, name).await;
        std::fs::write(granted.root.join(name).join("README.md"), "a repository\n")
            .expect("the file");
        destinations.push(workspace);
    }
    let both_paths = |workspace, name: &str| {
        let mut params = expecting_readme(&granted.root, workspace, version, name);
        params.affected.push(AffectedVersion {
            path: second.to_owned(),
            expected_worktree_digest: Nullable::null(),
            expected_index_object_id: Nullable::null(),
            expected_index_mode: Nullable::null(),
            check_index: false,
        });
        params
    };
    let written_in = |name: &str| {
        let directory = granted.root.join(name);
        let readme = std::fs::read_to_string(directory.join("README.md")).expect("the file")
            == "changed after the commit\n";
        usize::from(readme) + usize::from(directory.join(second).exists())
    };

    // The control: the location stands throughout.
    let applied: DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffApply,
            &both_paths(destinations[0], "control"),
        )
        .await
        .expect("the apply under a standing location"),
    );
    assert_eq!(
        applied.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{applied:?}"
    );
    assert_eq!(written_in("control"), 2, "both paths are written");

    let withdraw = the_owner_withdrawing_the_devices_destination(&granted).await;
    let service = granted.host.controller().changesets().service();
    service.inject(Some(match at {
        WithdrawnAt::BetweenPaths => kr_changeset::apply::Fault {
            after_paths: 1,
            act: Some(std::sync::Arc::new(withdraw)),
            stop: false,
            before_rename: None,
            before_checks: None,
            trace: None,
            after_claim: None,
            refuse_staging_record: false,
            detail: String::new(),
        },
        WithdrawnAt::BeforePublishing => kr_changeset::apply::Fault {
            after_paths: usize::MAX,
            act: None,
            stop: false,
            before_rename: None,
            before_checks: Some(std::sync::Arc::new(move |_| {
                withdraw();
                true
            })),
            trace: None,
            after_claim: None,
            refuse_staging_record: false,
            detail: String::new(),
        },
        WithdrawnAt::BeforePublishingAndWritten => {
            let readme = granted.root.join("withdrawn").join("README.md");
            kr_changeset::apply::Fault {
                after_paths: usize::MAX,
                act: None,
                stop: false,
                before_rename: None,
                before_checks: Some(std::sync::Arc::new(move |_| {
                    withdraw();
                    std::fs::write(&readme, "somebody else wrote this\n")
                        .expect("the other writer writes the file");
                    true
                })),
                trace: None,
                after_claim: None,
                refuse_staging_record: false,
                detail: String::new(),
            }
        }
        WithdrawnAt::AfterTheLastCheck => kr_changeset::apply::Fault {
            after_paths: usize::MAX,
            act: None,
            stop: false,
            before_rename: Some(std::sync::Arc::new(move |_| {
                withdraw();
                true
            })),
            before_checks: None,
            trace: None,
            after_claim: None,
            refuse_staging_record: false,
            detail: String::new(),
        },
    }));
    let outcome = remote_mutation(
        &granted.session,
        env,
        Method::DiffApply,
        &both_paths(destinations[1], "withdrawn"),
    )
    .await;
    service.inject(None);
    let written = written_in("withdrawn");
    Some((outcome, written, granted))
}

/// What the owner does, from inside an apply that is running, to withdraw the destination location
/// the device's working copies were made through.
async fn the_owner_withdrawing_the_devices_destination(
    granted: &Granted,
) -> impl Fn() + Send + Sync + 'static {
    use kr_protocol::project::ProjectLocationWithdrawParams;

    let env = granted.host.environment_id;
    let owner = std::sync::Arc::new(tokio::sync::Mutex::new(granted.host.client().await));
    let location = granted.destination.location_id;
    move || {
        let owner = std::sync::Arc::clone(&owner);
        tokio::runtime::Handle::current().block_on(async move {
            let mut owner = owner.lock().await;
            local_mutation(
                &mut owner,
                env,
                Method::ProjectLocationWithdraw,
                &ProjectLocationWithdrawParams {
                    location_id: location,
                },
            )
            .await
            .expect("the owner withdraws the location");
        });
    }
}

/// Whether no staging directory of an apply is left beside the files of a working copy.
fn no_staging_left_in(directory: &Path) -> bool {
    names_in(directory)
        .iter()
        .all(|name| !name.starts_with(".kr-apply-"))
}

/// What a path of an apply came to, by state.
fn states_of(
    answer: &kr_protocol::changeset::DiffApplyResult,
) -> Vec<kr_protocol::changeset::PathProgressState> {
    answer.progress.iter().map(|path| path.state).collect()
}

/// KR-REQ-23.44: an apply writes into a working copy only while the location it is reached through
/// still admits the device. Two paths are applied; the owner withdraws the location when the first
/// is written, and the second is not. The apply cannot read the destination afterwards either, so
/// it ends as an uncertain outcome that lists which path it wrote and which it did not attempt.
/// The control is the same apply with the location standing, which writes both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_between_two_paths_of_an_apply_receives_the_second_no_write() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, written, granted)) = apply_two_paths_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_between_two_paths_of_an_apply_receives_the_second_no_write",
        WithdrawnAt::BetweenPaths,
        "extra.txt",
    )
    .await
    else {
        return;
    };
    assert_eq!(written, 1, "the path after the withdrawal is not written");
    assert!(
        no_staging_left_in(&granted.root.join("withdrawn")),
        "the apply left nothing of its own beside the destination"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Written, PathProgressState::Skipped],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: the first change an apply makes for a path in a directory that is not there yet
/// is that directory, so the location is asked before it, and a path after a withdrawal makes no
/// directory. The second of two paths is `sub/extra.txt`; the owner withdraws the location when the
/// first is written; the second is not written and its directory is not made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_between_two_paths_of_an_apply_makes_no_directory_for_the_second() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, written, granted)) = apply_two_paths_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_between_two_paths_of_an_apply_makes_no_directory_for_the_second",
        WithdrawnAt::BetweenPaths,
        "sub/extra.txt",
    )
    .await
    else {
        return;
    };
    assert_eq!(written, 1, "the path after the withdrawal is not written");
    assert!(
        !granted.root.join("withdrawn/sub").exists(),
        "the directory above the path after the withdrawal is not made"
    );
    assert!(
        no_staging_left_in(&granted.root.join("withdrawn")),
        "the apply left nothing of its own beside the destination"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Written, PathProgressState::Skipped],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: the owner withdraws the location while the first path of an apply is staged and
/// not yet published. The path is not published, and nothing of the apply is in the working copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_while_a_path_is_staged_has_nothing_published_into_it() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, written, granted)) = apply_two_paths_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_while_a_path_is_staged_has_nothing_published_into_it",
        WithdrawnAt::BeforePublishing,
        "extra.txt",
    )
    .await
    else {
        return;
    };
    assert_eq!(written, 0, "nothing of the apply is in the working copy");
    assert!(
        no_staging_left_in(&granted.root.join("withdrawn")),
        "the apply took away the staging directory it made, and left nothing else"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Unresolved, PathProgressState::Skipped],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44, KR-REQ-14.28: the owner withdraws the location while the first path of an apply is
/// staged, and another writer changes that path's destination at the same moment. The recheck finds
/// the change and that is the answer, whatever the withdrawn location refused: the path is a
/// conflict, not an unresolved path, the apply stops there, and the second path is not attempted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_together_with_a_change_while_a_path_is_staged_is_a_conflict() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, written, granted)) = apply_two_paths_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_together_with_a_change_while_a_path_is_staged_is_a_conflict",
        WithdrawnAt::BeforePublishingAndWritten,
        "extra.txt",
    )
    .await
    else {
        return;
    };
    assert_eq!(written, 0, "the apply wrote neither path");
    assert_eq!(
        std::fs::read_to_string(granted.root.join("withdrawn").join("README.md"))
            .expect("the file is still there"),
        "somebody else wrote this\n",
        "the other writer's bytes are still there"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Conflicted, PathProgressState::Skipped],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44: the owner withdraws the location after the last check of the first path of an
/// apply and before its rename. That rename is not stopped: the first path is published and
/// confirmed. The apply's next look at the location is the first check of the second path, which
/// finds it withdrawn, so the apply stops there and the second path is untouched. This is the
/// window this host does not close, and it is shown by what it leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_after_the_last_check_of_a_path_publishes_it_and_stops_the_next() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, written, granted)) = apply_two_paths_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_after_the_last_check_of_a_path_publishes_it_and_stops_the_next",
        WithdrawnAt::AfterTheLastCheck,
        "extra.txt",
    )
    .await
    else {
        return;
    };
    assert_eq!(
        written, 1,
        "the first path is published and the second is not written"
    );
    assert!(
        no_staging_left_in(&granted.root.join("withdrawn")),
        "the apply left nothing of its own beside the destination"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Written, PathProgressState::Skipped],
        "{answer:?}"
    );
    granted.stop().await;
}

/// Applies a version that removes `README.md` to a working copy of a device twice, and returns what
/// the second apply was told. The first apply is the control: the location stands, and the file is
/// removed. During the second the owner withdraws the location before the checks of the removal,
/// and another writer writes the file at that moment when `and_a_writer` says so.
async fn remove_a_path_while_the_owner_withdraws_the_location(
    test: &str,
    and_a_writer: bool,
) -> Option<(std::result::Result<ParamsValue, ClientError>, Granted)> {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult};

    let granted = Granted::on_a_qualified_host_holding(test, CHANGE_RIGHTS).await?;
    let env = granted.host.environment_id;
    // The version deletes the tracked file, so applying it removes the file from a destination.
    let review = a_working_copy(&granted, "review").await;
    std::fs::remove_file(granted.root.join("review/README.md")).expect("the file");
    let version = device_captures(&granted, review).await;
    let control = a_working_copy(&granted, "control").await;
    let withdrawn = a_working_copy(&granted, "withdrawn").await;

    let removed: DiffApplyResult = typed(
        &remote_mutation(
            &granted.session,
            env,
            Method::DiffApply,
            &expecting_readme(&granted.root, control, version, "control"),
        )
        .await
        .expect("the apply under a standing location"),
    );
    assert_eq!(
        removed.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{removed:?}"
    );
    assert!(
        !granted.root.join("control").join("README.md").exists(),
        "the control removed the file"
    );

    let withdraw = the_owner_withdrawing_the_devices_destination(&granted).await;
    let readme = granted.root.join("withdrawn").join("README.md");
    let service = granted.host.controller().changesets().service();
    service.inject(Some(kr_changeset::apply::Fault {
        after_paths: usize::MAX,
        act: None,
        stop: false,
        before_rename: None,
        before_checks: Some(std::sync::Arc::new(move |_| {
            withdraw();
            if and_a_writer {
                std::fs::write(&readme, "somebody else wrote this\n")
                    .expect("the other writer writes the file");
            }
            true
        })),
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        detail: String::new(),
    }));
    let outcome = remote_mutation(
        &granted.session,
        env,
        Method::DiffApply,
        &expecting_readme(&granted.root, withdrawn, version, "withdrawn"),
    )
    .await;
    service.inject(None);
    Some((outcome, granted))
}

/// KR-REQ-23.44: the owner withdraws the location while an apply is about to remove a path, which
/// takes a file away with no staging at all. The path is not removed. The control is the same apply
/// with the location standing, which removes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_before_a_removal_leaves_the_path_where_it_is() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, granted)) = remove_a_path_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_before_a_removal_leaves_the_path_where_it_is",
        false,
    )
    .await
    else {
        return;
    };
    assert!(
        granted.root.join("withdrawn").join("README.md").exists(),
        "the file is still there: {outcome:?}"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Unresolved],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44, KR-REQ-14.28: the owner withdraws the location and another writer changes the
/// file at the same moment, before the checks of a removal. The recheck finds the change and that
/// is the answer, whatever the withdrawn location refused: the path is a conflict, not an
/// unresolved path, and the file is not taken away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_location_withdrawn_together_with_a_change_before_a_removal_is_a_conflict() {
    use kr_protocol::changeset::{ApplyOutcomeClass, DiffApplyResult, PathProgressState};

    let _place = take_a_place().await;
    let Some((outcome, granted)) = remove_a_path_while_the_owner_withdraws_the_location(
        "a_location_withdrawn_together_with_a_change_before_a_removal_is_a_conflict",
        true,
    )
    .await
    else {
        return;
    };
    assert_eq!(
        std::fs::read_to_string(granted.root.join("withdrawn").join("README.md"))
            .expect("the file is still there"),
        "somebody else wrote this\n",
        "the other writer's bytes are still there: {outcome:?}"
    );
    let answer: DiffApplyResult = typed(&outcome.expect("the apply is settled and answered"));
    assert_eq!(
        answer.outcome.0,
        Some(ApplyOutcomeClass::UncertainOutcome),
        "{answer:?}"
    );
    assert_eq!(
        states_of(&answer),
        [PathProgressState::Conflicted],
        "{answer:?}"
    );
    granted.stop().await;
}

/// KR-REQ-23.44 and section 9: a device that lost the reply to a capture, an apply or a revert
/// asks again on a new connection, carrying the action window its first attempt was admitted
/// under, and is answered from the record the first attempt left: the same answer, with nothing
/// done twice. The control is a new action under that same window, which the new connection
/// refuses for the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_a_capture_an_apply_and_a_revert_on_a_new_connection_gets_the_retained_result()
{
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_holding(
        "a_repeat_of_a_capture_an_apply_and_a_revert_on_a_new_connection_gets_the_retained_result",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    a_repeat_gets_the_retained_result(granted, false).await;
}

/// KR-REQ-10.49 and section 9: the same repeat, for a device whose history starts at a moment. The
/// device names the version it applies and reverts by the number it was shown, the host turns that
/// back into its own before the change-set service claims, performs and records the action, so the
/// repeat finds the first attempt's record through the rewritten number and is answered in the
/// number the device was shown. The route of the action holds the request as the device sent it.
/// The host's own number for the version is not one the device was shown, and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_an_apply_and_a_revert_by_a_shown_version_number_gets_the_retained_result() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_with(
        "a_repeat_of_an_apply_and_a_revert_by_a_shown_version_number_gets_the_retained_result",
        CHANGE_RIGHTS,
        |grant| {
            grant.history.lower_bound_ms =
                Nullable::some(kr_protocol::scalars::TimestampMs::new(1));
        },
    )
    .await
    else {
        return;
    };
    a_repeat_gets_the_retained_result(granted, true).await;
}

/// KR-REQ-10.49: the route of an apply and of a revert by a shown number holds the request as the
/// device sent it, with the number it was shown, as the checks before dispatch compare a repeat
/// with it. The host's own number is in the request the effect and its record hold, not in the
/// route. A repeat that a record answers never reaches the route, so only the route itself shows
/// which request it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_route_of_an_apply_and_a_revert_by_a_shown_number_holds_the_request_the_device_sent() {
    use kr_protocol::changeset::{ChangesetCaptureResult, DiffApplyResult};
    use kr_protocol::envelope::ControlFrame;

    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_with(
        "the_route_of_an_apply_and_a_revert_by_a_shown_number_holds_the_request_the_device_sent",
        CHANGE_RIGHTS,
        |grant| {
            grant.history.lower_bound_ms =
                Nullable::some(kr_protocol::scalars::TimestampMs::new(1));
        },
    )
    .await
    else {
        return;
    };
    let target = ActionTarget::environment(granted.host.environment_id);
    let review = a_working_copy(&granted, "review").await;
    let second = a_working_copy(&granted, "second").await;
    std::fs::write(granted.root.join("second/README.md"), "a repository\n").expect("the file");

    let device =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    device.claim();
    let window = device.action_window_id();
    let captured: ChangesetCaptureResult = typed(
        &device
            .mutate_in(
                window.clone(),
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &a_capture_of(review),
            )
            .await
            .expect("the device captures"),
    );
    let version = named_by(&captured.version);
    assert!(
        version.version.get() >= kr_protocol::numbering::OFFSET_FLOOR,
        "the device is shown the version as the host's number plus an offset: {version:?}"
    );
    for method in [Method::DiffApply, Method::DiffRevert] {
        let params = expecting_readme(&granted.root, second, version, "second");
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let _: DiffApplyResult = typed(
            &device
                .mutate_in(window.clone(), method, action_id, target.clone(), &params)
                .await
                .expect("the device applies or reverts by the number it was shown"),
        );
        let (_, frame) = device.mutation_frame_for(method, action_id, target.clone(), &params);
        let ControlFrame::Mutation(sent) = frame else {
            panic!("the frame is a mutation");
        };
        let routed = granted
            .host
            .controller()
            .devices()
            .action_route(&granted.record.principal(), action_id)
            .expect("the routes are readable")
            .expect("the first attempt claimed the route of its action");
        assert_eq!(
            routed.payload_digest,
            Some(
                kr_protocol::digest::mutation_digest(&sent, &granted.record.principal())
                    .expect("the request has a digest")
            ),
            "{method:?}: the route holds the request as the device sent it"
        );
    }
    device.close();
    granted.stop().await;
}

/// A capture, an apply and a revert, each repeated on a new connection under the action identity
/// and window of the first attempt. `numbered` says the device is shown versions as the host's
/// number plus an offset, which the repeats must find the records through.
async fn a_repeat_gets_the_retained_result(granted: Granted, numbered: bool) {
    use kr_protocol::changeset::{ApplyOutcomeClass, ChangesetCaptureResult, DiffApplyResult};

    let target = ActionTarget::environment(granted.host.environment_id);
    let review = a_working_copy(&granted, "review").await;
    let second = a_working_copy(&granted, "second").await;
    let readme = granted.root.join("second/README.md");
    std::fs::write(&readme, "a repository\n").expect("the file");

    let first =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    first.claim();
    let window = first.action_window_id();
    let capture = a_capture_of(review);
    let capture_id = ActionId::new(kr_ipc::new_uuid());
    let captured: ChangesetCaptureResult = typed(
        &first
            .mutate_in(
                window.clone(),
                Method::ChangesetCapture,
                capture_id,
                target.clone(),
                &capture,
            )
            .await
            .expect("the device captures"),
    );
    let version = named_by(&captured.version);
    if numbered {
        assert!(
            version.version.get() >= kr_protocol::numbering::OFFSET_FLOOR,
            "the device is shown the version as the host's number plus an offset: {version:?}"
        );
        // The host's own number is not one the device was shown, in either action.
        let host = kr_protocol::changeset::VersionRef {
            change_set_id: version.change_set_id,
            version: kr_protocol::ids::ChangeSetVersion::new(1),
        };
        for method in [Method::DiffApply, Method::DiffRevert] {
            let refused = first
                .mutate_in(
                    window.clone(),
                    method,
                    ActionId::new(kr_ipc::new_uuid()),
                    target.clone(),
                    &expecting_readme(&granted.root, second, host, "second"),
                )
                .await
                .expect_err("the host's own number names no version the device was shown");
            assert_eq!(refused.code, ErrorCode::PermissionDenied, "{method:?}");
            assert!(
                refused.message.contains("does not reach change set"),
                "{method:?}: {}",
                refused.message
            );
            assert!(
                !refused
                    .message
                    .replace(&host.change_set_id.to_string(), "<change set>")
                    .contains(&host.version.get().to_string()),
                "{method:?}: the refusal repeats no number: {}",
                refused.message
            );
        }
        assert_eq!(
            std::fs::read_to_string(&readme).expect("the file"),
            "a repository\n",
            "nothing was applied for the host's own number"
        );
    }
    let apply = expecting_readme(&granted.root, second, version, "second");
    let apply_id = ActionId::new(kr_ipc::new_uuid());
    let applied: DiffApplyResult = typed(
        &first
            .mutate_in(
                window.clone(),
                Method::DiffApply,
                apply_id,
                target.clone(),
                &apply,
            )
            .await
            .expect("the device applies"),
    );
    assert_eq!(
        applied.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{applied:?}"
    );
    let revert = expecting_readme(&granted.root, second, version, "second");
    let revert_id = ActionId::new(kr_ipc::new_uuid());
    let reverted: DiffApplyResult = typed(
        &first
            .mutate_in(
                window.clone(),
                Method::DiffRevert,
                revert_id,
                target.clone(),
                &revert,
            )
            .await
            .expect("the device reverts"),
    );
    assert_eq!(
        reverted.outcome.0,
        Some(ApplyOutcomeClass::Applied),
        "{reverted:?}"
    );
    // Someone else's edit, so that performing the apply or the revert again would meet a conflict
    // and be refused, where answering it from the record leaves the file alone.
    std::fs::write(&readme, "someone else's edit\n").expect("the file");
    first.close();

    let again =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    again.claim();
    let stale = again
        .mutate_in(
            window.clone(),
            Method::ChangesetCapture,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &capture,
        )
        .await
        .expect_err("a new action under the window of another connection");
    assert_eq!(stale.code, ErrorCode::PermissionDenied, "{stale:?}");

    let repeated: ChangesetCaptureResult = typed(
        &again
            .mutate_in(
                window.clone(),
                Method::ChangesetCapture,
                capture_id,
                target.clone(),
                &capture,
            )
            .await
            .expect("the repeat of the capture is answered from its record"),
    );
    assert_eq!(repeated, captured, "the capture was not taken twice");
    let repeated: DiffApplyResult = typed(
        &again
            .mutate_in(
                window.clone(),
                Method::DiffApply,
                apply_id,
                target.clone(),
                &apply,
            )
            .await
            .expect("the repeat of the apply is answered from its record"),
    );
    assert_eq!(repeated, applied);
    let repeated: DiffApplyResult = typed(
        &again
            .mutate_in(window, Method::DiffRevert, revert_id, target, &revert)
            .await
            .expect("the repeat of the revert is answered from its record"),
    );
    assert_eq!(repeated, reverted);
    assert_eq!(
        std::fs::read_to_string(&readme).expect("the file"),
        "someone else's edit\n",
        "neither was done again"
    );
    again.close();
    granted.stop().await;
}

/// The names in a directory.
fn names_in(directory: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_dir(directory)
        .expect("the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// Applies `version` to the working copy `name` beneath `root`, as the device or as the owner, and
/// stops the apply where a daemon that dies between staging a path and publishing it does. Returns
/// the names the apply left beside the destination.
async fn interrupted_apply(
    granted: &mut Granted,
    by_the_owner: bool,
    workspace: kr_protocol::ids::WorkspaceId,
    root: &Path,
    name: &str,
    version: kr_protocol::changeset::VersionRef,
) -> Vec<String> {
    let env = granted.host.environment_id;
    let directory = root.join(name);
    let before = names_in(&directory);
    let service = granted.host.controller().changesets().service();
    service.inject(Some(kr_changeset::apply::Fault {
        after_paths: usize::MAX,
        act: None,
        stop: false,
        before_rename: Some(std::sync::Arc::new(|_| false)),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        detail: "the daemon stopped here".to_owned(),
    }));
    let params = expecting_readme(root, workspace, version, name);
    if by_the_owner {
        local_mutation(&mut granted.control, env, Method::DiffApply, &params)
            .await
            .expect_err("an apply the daemon did not settle");
    } else {
        remote_mutation(&granted.session, env, Method::DiffApply, &params)
            .await
            .expect_err("an apply the daemon did not settle");
    }
    service.inject(None);
    let left: Vec<String> = names_in(&directory).difference(&before).cloned().collect();
    assert!(!left.is_empty(), "the apply left a temporary beside {name}");
    left
}

/// Whether every name is in the directory.
fn all_in(directory: &Path, names: &[String]) -> bool {
    names.iter().all(|name| directory.join(name).exists())
}

/// KR-REQ-23.44: the recovery that settles an interrupted apply before the daemon serves takes
/// away the temporary it left beside a destination for the owner's own work, which it reaches by
/// path as the owner does, whether the working copy was made at a path or in one of the owner's
/// locations. It does not open a working copy made through a location the owner authorised for a
/// device's grant: no location is held when a daemon starts, and the device's temporary stays
/// where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_starts_after_interrupted_applies_clears_the_owners_and_leaves_the_devices() {
    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host_holding(
        "a_daemon_that_starts_after_interrupted_applies_clears_the_owners_and_leaves_the_devices",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let review = a_working_copy(&granted, "review").await;
    let standing = a_working_copy(&granted, "standing").await;
    let (located, located_root) =
        owners_copy_in_its_own_location(&mut granted, "owners-located").await;
    let by_path: WorkspaceCreateResult = typed(
        &local_mutation(
            &mut granted.control,
            env,
            Method::WorkspaceCreate,
            &WorkspaceCreateParams {
                isolation: Nullable::some(IsolationMechanism::IndependentClone),
                ..workspace_params(&granted.host, granted.project, "owners")
            },
        )
        .await
        .expect("the owner makes a working copy at a path"),
    );
    let by_path = by_path
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id;
    let version = device_captures(&granted, review).await;
    let root = granted.root.clone();
    let work = granted.host.work().to_path_buf();
    for directory in [
        root.join("standing"),
        located_root.join("owners-located"),
        work.join("owners"),
    ] {
        std::fs::write(directory.join("README.md"), "a repository\n").expect("the file");
    }

    // Three applies a daemon stopped inside, each leaving its temporary beside the destination.
    let devices =
        interrupted_apply(&mut granted, false, standing, &root, "standing", version).await;
    let owners_located = interrupted_apply(
        &mut granted,
        true,
        located,
        &located_root,
        "owners-located",
        version,
    )
    .await;
    let owners_by_path =
        interrupted_apply(&mut granted, true, by_path, &work, "owners", version).await;

    let Granted {
        host,
        control,
        _device,
        session,
        ..
    } = granted;
    drop(control);
    session.close();
    drop(session);
    drop(_device);
    let host = host.restart().await;
    assert!(
        all_in(&root.join("standing"), &devices),
        "the device's temporary is left where it is by the daemon that starts"
    );
    assert!(
        !all_in(&located_root.join("owners-located"), &owners_located),
        "the owner's temporary in its own location is taken away"
    );
    assert!(
        !all_in(&work.join("owners"), &owners_by_path),
        "the owner's temporary at a path is taken away"
    );
    host.stop().await;
}

/// Asks for a capture on the raw connection, addressed as `target` says, as a new action.
async fn capture_by(
    raw: &net_support::RawDevice,
    target: ActionTarget,
    params: kr_protocol::changeset::ChangesetCaptureParams,
) -> std::result::Result<ParamsValue, ProtocolError> {
    raw.mutate(
        Method::ChangesetCapture,
        ActionId::new(kr_ipc::new_uuid()),
        target,
        &params,
    )
    .await
}

/// KR-REQ-23.44: a capture records the session and the workflow run it was taken for, and a version
/// is reached by a grant through the session it records. A device labels a capture only for the
/// session its request is addressed to, which its grant has to reach, and for no workflow run: a
/// run names itself. The control is a capture for the session the grant names, which records it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_labels_a_capture_only_for_a_session_its_grant_reaches_and_for_no_run() {
    let _place = take_a_place().await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let another = SessionId::new(kr_ipc::new_uuid());
    let Some(granted) = granted_for_one_session(
        "a_device_labels_a_capture_only_for_a_session_its_grant_reaches_and_for_no_run",
        session,
    )
    .await
    else {
        return;
    };
    let review = a_working_copy(&granted, "review").await;
    let labelled =
        |session_id: Option<SessionId>, run: bool| kr_protocol::changeset::ChangesetCaptureParams {
            session_id: Nullable(session_id),
            workflow_run_id: if run {
                Nullable::some(kr_protocol::ids::WorkflowRunId::new(kr_ipc::new_uuid()))
            } else {
                Nullable::null()
            },
            ..a_capture_of(review)
        };
    let raw =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    raw.claim();
    // A session the grant does not name, addressed and labelled alike.
    let refused = capture_by(
        &raw,
        net_support::on_the_session(&granted.host, another),
        labelled(Some(another), false),
    )
    .await
    .expect_err("a session the grant does not reach");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    // A label for a session the request is not addressed to.
    let refused = capture_by(
        &raw,
        net_support::on_the_session(&granted.host, session),
        labelled(Some(another), false),
    )
    .await
    .expect_err("a label for another session than the one addressed");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    // A workflow run, which a capture a device asks for never names.
    let refused = capture_by(
        &raw,
        net_support::on_the_session(&granted.host, session),
        labelled(Some(session), true),
    )
    .await
    .expect_err("a workflow run");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // The control: the session the grant names, addressed and labelled alike.
    let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &capture_by(
            &raw,
            net_support::on_the_session(&granted.host, session),
            labelled(Some(session), false),
        )
        .await
        .expect("a capture for the session the grant names"),
    );
    assert_eq!(
        captured.version.provenance.session_id.0,
        Some(session),
        "{:?}",
        captured.version.provenance
    );
    assert!(captured.version.provenance.workflow_run_id.0.is_none());
    raw.close();
    granted.stop().await;
}

/// KR-REQ-23.44: what a device is told of a refusal that came out of the host's services names no
/// directory of this host, whatever the refusal's code: the code travels and the sentence is
/// replaced by its class and length. A working copy whose own configuration sets `core.worktree`
/// is refused in a sentence that names the directory; a device is told none of it on the first
/// attempt, on a read, and on a repeat over a new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_of_a_working_tree_request_names_no_directory_of_this_host() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host_holding(
        "a_refusal_of_a_working_tree_request_names_no_directory_of_this_host",
        CHANGE_RIGHTS,
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let target = ActionTarget::environment(env);
    let review = a_working_copy(&granted, "review").await;
    // The device's own clone says its working tree is somewhere else.
    let directory = granted.root.join("review");
    git_raw(
        &directory,
        [
            "config",
            "core.worktree",
            directory.to_str().expect("a path"),
        ],
    );

    let directory_text = granted.root.display().to_string();
    let capture = a_capture_of(review);
    let capture_id = ActionId::new(kr_ipc::new_uuid());
    let first =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    first.claim();
    let window = first.action_window_id();
    let told = first
        .mutate_in(
            window.clone(),
            Method::ChangesetCapture,
            capture_id,
            target.clone(),
            &capture,
        )
        .await
        .expect_err("the device's capture is refused for the setting");
    assert_eq!(told.code, ErrorCode::PermissionDenied, "{told:?}");
    assert!(told.message.starts_with("[message withheld, "), "{told:?}");
    assert!(!told.message.contains(&directory_text), "{told:?}");
    let diff = granted
        .session
        .read::<_, kr_protocol::changeset::DiffReadResult>(
            Method::DiffRead,
            &kr_protocol::changeset::DiffReadParams {
                workspace_id: Nullable::some(review),
                change_set_id: Nullable::null(),
                version: Nullable::null(),
            },
        )
        .await
        .expect_err("the device's read is refused for the setting");
    assert_eq!(diff.code(), ErrorCode::PermissionDenied, "{diff}");
    assert!(withheld(&diff), "{diff}");

    first.close();
    let again =
        net_support::RawDevice::connect(&granted.host, &granted._device, &granted.record).await;
    again.claim();
    let repeated = again
        .mutate_in(
            window,
            Method::ChangesetCapture,
            capture_id,
            target,
            &capture,
        )
        .await
        .expect_err("the repeat is refused as the first attempt was");
    assert_eq!(repeated.code, told.code);
    assert_eq!(repeated.message, told.message);
    again.close();

    // The control: with the setting gone the same capture is served, so the refusals were the
    // setting's.
    git_raw(&directory, ["config", "--unset", "core.worktree"]);
    device_captures(&granted, review).await;
    granted.stop().await;
}

/// KR-REQ-23.42: what a device names has to be reached through a location the owner authorised for
/// its own grant. A path of its own, the owner's location, a name that leaves the location and a
/// remote are each refused, and nothing is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reaches_nothing_outside_the_locations_the_owner_authorised_for_it() {
    use kr_protocol::project::{DestinationParent, LocationPurpose};

    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host(
        "a_device_reaches_nothing_outside_the_locations_the_owner_authorised_for_it",
    )
    .await
    else {
        return;
    };
    let outside = granted.host.work().join("outside");
    std::fs::create_dir(&outside).expect("a directory outside the locations");
    repository(&outside, "elsewhere");

    // A path of its own, which only the owner's own socket names.
    let by_path = ProjectCloneParams {
        destination: DestinationRequest {
            environment_id: granted.host.environment_id,
            parent: DestinationParent::Host {
                path: outside.display().to_string(),
            },
            name: "taken".to_owned(),
        },
        label: "taken".to_owned(),
        source: CloneSource::Location {
            location_id: granted.source.location_id,
            relative_path: "src".to_owned(),
        },
    };
    let refused = granted.refused(Method::ProjectClone, &by_path).await;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(
        said(&refused).contains("names a location for a destination"),
        "{refused}"
    );
    assert!(!outside.join("taken").exists());

    // The owner's own location is the owner's, though it covers the same directory: the device is
    // told the location admits the owner and not its grant.
    let owners = authorise_owner_location(
        &mut granted.control,
        &granted.host,
        &granted.owner,
        &outside,
        LocationPurpose::Destination,
    )
    .await;
    let into_owners = ProjectCloneParams {
        destination: DestinationRequest {
            environment_id: granted.host.environment_id,
            parent: DestinationParent::Location {
                location_id: owners.location_id,
            },
            name: "taken".to_owned(),
        },
        ..granted.clone_of_src("taken")
    };
    let refused = granted.refused(Method::ProjectClone, &into_owners).await;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(said(&refused).contains("admits the owner"), "{refused}");
    assert!(!outside.join("taken").exists());

    // A source that is the owner's own location, and a name that leaves the location.
    let from_owners = granted.clone_into(
        "taken",
        CloneSource::Location {
            location_id: owners.location_id,
            relative_path: "elsewhere".to_owned(),
        },
    );
    let refused = granted.refused(Method::ProjectClone, &from_owners).await;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    for leaving in ["../outside/elsewhere", "/etc"] {
        let leaves = granted.clone_into(
            "taken",
            CloneSource::Location {
                location_id: granted.source.location_id,
                relative_path: leaving.to_owned(),
            },
        );
        let refused = granted.refused(Method::ProjectClone, &leaves).await;
        assert!(
            matches!(
                refused.code(),
                ErrorCode::InvalidArgument | ErrorCode::PermissionDenied
            ),
            "{leaving}: {refused}"
        );
    }
    assert!(!granted.root.join("taken").exists());

    // A remote stays refused for a device, whatever the host proves: no location says which
    // providers this host may reach for it.
    let remote = granted.clone_into(
        "remote",
        CloneSource::Remote {
            remote: RemoteSpecification {
                remote_name: "origin".to_owned(),
                transport: RemoteTransport::LocalPath,
                url: outside.join("elsewhere").display().to_string(),
                provider: String::new(),
                credential_broker: String::new(),
            },
        },
    );
    let refused = granted.refused(Method::ProjectClone, &remote).await;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(
        said(&refused).contains("does not clone a remote"),
        "{refused}"
    );
    assert!(!granted.root.join("remote").exists());

    // The control: the same clone, into the device's own destination from its own source.
    let cloned: ProjectCloneResult = typed(
        &remote_mutation(
            &granted.session,
            granted.host.environment_id,
            Method::ProjectClone,
            &granted.clone_of_src("taken"),
        )
        .await
        .expect("the same clone through the device's own locations"),
    );
    assert_eq!(cloned.operation.state, OperationState::Completed);
    granted.stop().await;
}

/// What the owner and the device are each shown by `project.list`.
async fn both_project_lists(granted: &mut Granted) -> (ProjectListResult, ProjectListResult) {
    let params = ProjectListParams {
        environment_id: granted.host.environment_id,
    };
    let owners: ProjectListResult =
        locally(&mut granted.control, Method::ProjectList, &params).await;
    let devices: ProjectListResult = granted
        .session
        .read(Method::ProjectList, &params)
        .await
        .expect("project.list is served to the device");
    (owners, devices)
}

/// KR-REQ-23.42: a device may not name a remote at all, so a credential broker or a password it
/// names is refused with it.
///
/// A caller bounded by a grant is refused every remote by the grant rule, before the credential
/// policy reads the address and before anything is fetched. A local-path remote that names a
/// credential broker and an https remote whose address carries a password are each refused as
/// permission denied, in the words of that refusal and not of the credential policy's. Nothing is
/// created: neither the owner's list nor the device's changes. The refusal does not repeat the
/// broker's name or the password. The control is the clone of the device's own source location,
/// which completes.
///
/// What it does not show is that no secret reaches an answer. The two planted strings are not
/// secrets the host can hold, because it refuses a password in an address for every caller and
/// makes only one broker. The case reads the refusal's text and the two project lists, not every
/// answer a device is given, and it runs no fetch that fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_cannot_name_a_remote_or_a_credential_broker_and_no_secret_reaches_an_answer() {
    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host(
        "a_device_cannot_name_a_remote_or_a_credential_broker_and_no_secret_reaches_an_answer",
    )
    .await
    else {
        return;
    };
    let secret = "pw-4f9a1c7e-not-a-real-password";
    let broker = kr_project::credential::OS_SECRET_STORE;
    let (owners_before, devices_before) = both_project_lists(&mut granted).await;

    let remotes = [
        (
            "with-a-broker",
            RemoteSpecification {
                remote_name: "origin".to_owned(),
                transport: RemoteTransport::LocalPath,
                url: granted.root.join("src").display().to_string(),
                provider: String::new(),
                credential_broker: broker.to_owned(),
            },
        ),
        (
            "with-a-password",
            RemoteSpecification {
                remote_name: "origin".to_owned(),
                transport: RemoteTransport::Https,
                url: format!("https://someone:{secret}@example.invalid/team/repo.git"),
                provider: String::new(),
                credential_broker: String::new(),
            },
        ),
    ];
    for (name, remote) in remotes {
        let clone = granted.clone_into(name, CloneSource::Remote { remote });
        let refused = granted.refused(Method::ProjectClone, &clone).await;
        assert_eq!(
            refused.code(),
            ErrorCode::PermissionDenied,
            "{name}: {refused}"
        );
        assert!(
            said(&refused).contains("does not clone a remote"),
            "{name}: {refused}"
        );
        for hidden in [secret, broker] {
            assert!(
                !refused.to_string().contains(hidden),
                "{name}: the refusal carries {hidden}"
            );
        }
        assert!(
            !granted.root.join(name).exists(),
            "{name}: a refused clone created nothing"
        );
    }
    let (owners, devices) = both_project_lists(&mut granted).await;
    assert_eq!(owners.projects.len(), owners_before.projects.len());
    assert_eq!(devices.projects.len(), devices_before.projects.len());
    for list in [&owners, &devices] {
        for hidden in [secret, broker] {
            assert!(
                !format!("{list:?}").contains(hidden),
                "a list carries {hidden}"
            );
        }
    }

    // The control: the clone of the device's own source location completes, and both lists then hold
    // it, still without either.
    let cloned: ProjectCloneResult = typed(
        &remote_mutation(
            &granted.session,
            granted.host.environment_id,
            Method::ProjectClone,
            &granted.clone_of_src("taken"),
        )
        .await
        .expect("the clone through the device's own locations"),
    );
    assert_eq!(cloned.operation.state, OperationState::Completed);
    let (owners, devices) = both_project_lists(&mut granted).await;
    assert_eq!(owners.projects.len(), owners_before.projects.len() + 1);
    assert_eq!(devices.projects.len(), devices_before.projects.len() + 1);
    for list in [&owners, &devices] {
        for hidden in [secret, broker] {
            assert!(
                !format!("{list:?}").contains(hidden),
                "a list carries {hidden}"
            );
        }
    }
    granted.stop().await;
}

/// Authorises `path` as the owner's own location, which names no grant.
async fn authorise_owner_location(
    control: &mut LocalClient,
    host: &Host,
    owner: &DeviceKeys,
    path: &Path,
    purpose: kr_protocol::project::LocationPurpose,
) -> kr_protocol::project::AuthorisedLocation {
    let params = location_for(host, path, purpose, None);
    let action = ActionId::new(kr_ipc::new_uuid());
    let request = challenge_of(control, host, action, &params)
        .await
        .expect("the owner's own location is given a challenge");
    authorised_with(control, host, action, &params, signed_by(owner, &request))
        .await
        .expect("the owner's own location is authorised")
}

/// KR-REQ-23.42 and KR-REQ-14.06: what a device can influence through repository content is read
/// by nothing outside the location.
///
/// The owner's repository in the location can borrow another repository's objects through an
/// alternates file and can include a configuration file through a link inside the location, and a
/// device clones from it. The alternates name is refused before Git starts, and the link is
/// refused where Git opens its target: the kernel denies a read of the file the link leads to,
/// outside every directory the invocation was lent. Neither refusal repeats what the outside file
/// holds. The control is the same repository with the link leading to a file inside the location,
/// which is read and cloned from.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_nothing_outside_its_location_through_repository_content() {
    let _place = take_a_place().await;
    let Some(granted) = Granted::on_a_qualified_host(
        "a_device_reads_nothing_outside_its_location_through_repository_content",
    )
    .await
    else {
        return;
    };
    let outside = granted.host.work().join("outside");
    std::fs::create_dir(&outside).expect("a directory outside the location");
    let secret = outside.join("secret.config");
    std::fs::write(&secret, "[secret]\n\tvalue = held-outside-the-location\n")
        .expect("a file outside the location");

    // A repository that borrows the objects of one outside the location.
    let other = repository(&outside, "other");
    let borrowing = repository(&granted.root, "borrowing");
    std::fs::write(
        borrowing.join(".git/objects/info/alternates"),
        format!("{}\n", other.join(".git/objects").display()),
    )
    .expect("an alternates file");
    let refused = granted
        .refused(
            Method::ProjectClone,
            &granted.clone_into(
                "from-borrowing",
                CloneSource::Location {
                    location_id: granted.source.location_id,
                    relative_path: "borrowing".to_owned(),
                },
            ),
        )
        .await;
    // The refusal keeps its code and gives its reason in terms of the device's own location: it
    // names neither the repository it was found in nor the one the alternates file points at.
    assert!(
        refused.to_string().starts_with("PERMISSION_DENIED"),
        "the refusal keeps its code: {refused}"
    );
    assert_eq!(
        said(&refused),
        "the repository names objects outside the location the grant names",
        "the refusal gives its reason without its place"
    );
    assert!(!granted.root.join("from-borrowing").exists());

    // A repository whose configuration includes a file through a link inside the location.
    let linked = repository(&granted.root, "linked");
    let link = linked.join("included.config");
    std::os::unix::fs::symlink(&secret, &link).expect("a link inside the location");
    git_raw(
        &linked,
        [
            std::ffi::OsStr::new("config"),
            std::ffi::OsStr::new("--local"),
            std::ffi::OsStr::new("include.path"),
            link.as_os_str(),
        ],
    );
    let from_linked = granted.clone_into(
        "from-linked",
        CloneSource::Location {
            location_id: granted.source.location_id,
            relative_path: "linked".to_owned(),
        },
    );
    let refused = granted.refused(Method::ProjectClone, &from_linked).await;
    assert!(
        !said(&refused).contains("held-outside-the-location"),
        "nothing of the file the link leads to is repeated: {refused}"
    );
    assert!(!granted.root.join("from-linked").exists());

    // The control: the same repository and the same include, with the link leading to a file
    // inside the repository. The file is read, and the clone is made.
    // Inside the repository the device is lent, which is all the clone may read.
    let inside = linked.join("inside.config");
    std::fs::write(&inside, "[secret]\n\tvalue = held-inside-the-location\n")
        .expect("a file inside the location");
    std::fs::remove_file(&link).expect("the link is replaced");
    std::os::unix::fs::symlink(&inside, &link).expect("a link to a file inside the location");
    let cloned: ProjectCloneResult = typed(
        &remote_mutation(
            &granted.session,
            granted.host.environment_id,
            Method::ProjectClone,
            &from_linked,
        )
        .await
        .expect("with the link leading inside the location the clone is made"),
    );
    assert_eq!(cloned.operation.state, OperationState::Completed);
    granted.stop().await;
}

/// KR-REQ-23.42 and section 9: a grant withdrawn before the write stops each of the five
/// operations, and one still standing lets the same operation through.
///
/// The daemon asks the admission a mutation was accepted under once before the service acts and
/// again inside the transaction that begins the effect. Each operation is run with an admission
/// that answers yes the first time and says the grant was withdrawn the second, and then with one
/// that always says yes, on a name of its own: the first leaves nothing behind, the second makes
/// what was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_withdrawn_before_the_write_stops_each_of_the_five_operations() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _place = take_a_place().await;
    let Some(mut granted) = Granted::on_a_qualified_host(
        "a_grant_withdrawn_before_the_write_stops_each_of_the_five_operations",
    )
    .await
    else {
        return;
    };
    let env = granted.host.environment_id;
    let actor = granted.record.principal();
    let grant = granted.record.grant.grant_id;
    repository(&granted.root, "adopt-withdrawn");
    repository(&granted.root, "adopt-standing");
    // A working copy for the removals to name, made by the device before anything is withdrawn.
    let mut working_copies = Vec::new();
    for name in ["remove-withdrawn", "remove-standing"] {
        let created: WorkspaceCreateResult = typed(
            &remote_mutation(
                &granted.session,
                env,
                Method::WorkspaceCreate,
                &granted.working_copy(granted.project, name),
            )
            .await
            .expect("the device makes a working copy"),
        );
        working_copies.push(created.workspace.0.expect("a working copy").workspace_id);
    }

    // Each case is one operation under a name of its own, which is its label and the directory it
    // makes, run with the grant withdrawn before the write or standing throughout.
    let init = |name: &str| {
        ParamsValue::from_typed(&ProjectInitParams {
            destination: granted.in_destination(name),
            label: name.to_owned(),
            initial_branch: Nullable::null(),
        })
        .expect("encodes")
    };
    let adopt = |name: &str| {
        ParamsValue::from_typed(&ProjectAdoptParams {
            destination: granted.in_destination(name),
            label: name.to_owned(),
            flow: AdoptionFlow::ExistingCheckout,
        })
        .expect("encodes")
    };
    let remove = |workspace_id| {
        ParamsValue::from_typed(&WorkspaceRemoveParams {
            workspace_id,
            retention: RetentionPolicy::RemoveRetained,
            through_location_id: Nullable::null(),
        })
        .expect("encodes")
    };
    let cases: Vec<(Method, ParamsValue, &str, bool)> = vec![
        (
            Method::ProjectInit,
            init("init-withdrawn"),
            "init-withdrawn",
            false,
        ),
        (
            Method::ProjectInit,
            init("init-standing"),
            "init-standing",
            true,
        ),
        (
            Method::ProjectClone,
            ParamsValue::from_typed(&granted.clone_of_src("clone-withdrawn")).expect("encodes"),
            "clone-withdrawn",
            false,
        ),
        (
            Method::ProjectClone,
            ParamsValue::from_typed(&granted.clone_of_src("clone-standing")).expect("encodes"),
            "clone-standing",
            true,
        ),
        (
            Method::ProjectAdopt,
            adopt("adopt-withdrawn"),
            "adopt-withdrawn",
            false,
        ),
        (
            Method::ProjectAdopt,
            adopt("adopt-standing"),
            "adopt-standing",
            true,
        ),
        (
            Method::WorkspaceCreate,
            ParamsValue::from_typed(&granted.working_copy(granted.project, "create-withdrawn"))
                .expect("encodes"),
            "create-withdrawn",
            false,
        ),
        (
            Method::WorkspaceCreate,
            ParamsValue::from_typed(&granted.working_copy(granted.project, "create-standing"))
                .expect("encodes"),
            "create-standing",
            true,
        ),
        (
            Method::WorkspaceRemove,
            remove(working_copies[0]),
            "remove-withdrawn",
            false,
        ),
        (
            Method::WorkspaceRemove,
            remove(working_copies[1]),
            "remove-standing",
            true,
        ),
    ];
    for (method, params, name, standing) in cases {
        let mutation = granted
            .control
            .compose(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(env),
                &params,
            )
            .await
            .expect("the mutation is composed");
        let asked = std::sync::Arc::new(AtomicUsize::new(0));
        let admission = {
            let asked = std::sync::Arc::clone(&asked);
            move || {
                if standing || asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "the authority this action was admitted under was withdrawn",
                    ))
                }
            }
        };
        let outcome = granted
            .host
            .controller()
            .project()
            .write(&actor, &mutation, method, admission, || Ok(()), Some(grant))
            .await;
        // The attempt that performs, or is refused before it can, answers for itself.
        assert!(!outcome.is_copied(), "{name}: a fresh answer is not a copy");
        let outcome = outcome.into_answer_for_test();
        if standing {
            outcome.unwrap_or_else(|error| {
                panic!(
                    "{} for {name} with the grant standing: {error:?}",
                    method.as_str()
                )
            });
        } else {
            let refusal = outcome.expect_err("the grant was withdrawn before the write");
            assert_eq!(refusal.code, ErrorCode::PermissionDenied, "{name}");
            assert!(refusal.message.contains("withdrawn"), "{name}: {refusal:?}");
        }
        let exists = granted.root.join(name).exists();
        if method == Method::WorkspaceRemove {
            assert_eq!(
                exists, !standing,
                "{name}: a removal under a standing grant takes the working copy, and one under a \
                 withdrawn grant leaves it"
            );
        } else {
            assert_eq!(
                labelled(&mut granted.control, env, name).await,
                standing,
                "{} for {name}: what the owner can see afterwards",
                method.as_str()
            );
            // An adoption names a checkout that was there before it.
            if method != Method::ProjectAdopt {
                assert_eq!(exists, standing, "{name}: the directory");
            }
        }
    }
    granted.stop().await;
}

/// Whether the owner sees a repository or a working copy by this label.
async fn labelled(control: &mut LocalClient, env: EnvironmentId, label: &str) -> bool {
    let projects: ProjectListResult = locally(
        control,
        Method::ProjectList,
        &ProjectListParams {
            environment_id: env,
        },
    )
    .await;
    let workspaces: WorkspaceListResult = locally(
        control,
        Method::WorkspaceList,
        &WorkspaceListParams {
            environment_id: env,
            project_repository_id: Nullable::null(),
        },
    )
    .await;
    projects
        .projects
        .iter()
        .any(|project| project.label == label)
        || workspaces
            .workspaces
            .iter()
            .any(|workspace| workspace.label == label)
}

/// Tells the run of the test below inside a mount namespace where the location is.
const INSIDE_A_NAMESPACE: &str = "KR_CONTROLLER_DEVICE_LOCATION_INSIDE_A_MOUNT_NAMESPACE";

/// What the run inside the namespace says when it asserted the refusal, and when this host's
/// daemon did not prove the boundary there and so asserted nothing.
const INNER_ASSERTED: &str = "the mount refusal was asserted inside the namespace";
const INNER_NOT_EXERCISED: &str = "the mount refusal was not exercised inside the namespace";

/// Runs one clone as a device, from the repository `src` beneath `root`, into `into` beneath it.
///
/// Both locations are the owner's, authorised for the device's grant over `root`. Returns none,
/// and says so, on a host that does not prove Git's reads confined.
async fn a_device_clones_from_a_repository_in(
    root: &Path,
    into: &str,
    test: &str,
) -> Option<std::result::Result<ParamsValue, ClientError>> {
    use kr_protocol::project::{DestinationParent, LocationPurpose};

    let owner = DeviceKeys::generate().expect("owner keys");
    let host = qualified_host(&owner, test).await?;
    let mut control = host.client().await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(PROJECT_RIGHTS),
    )
    .await;
    let session = net_support::connect(&host, &device, &record).await;
    let grant = record.grant.grant_id;
    let source = authorise_for(
        &mut control,
        &host,
        &owner,
        root,
        LocationPurpose::Source,
        grant,
    )
    .await;
    let destination = authorise_for(
        &mut control,
        &host,
        &owner,
        root,
        LocationPurpose::Destination,
        grant,
    )
    .await;
    let outcome = remote_mutation(
        &session,
        host.environment_id,
        Method::ProjectClone,
        &ProjectCloneParams {
            destination: DestinationRequest {
                environment_id: host.environment_id,
                parent: DestinationParent::Location {
                    location_id: destination.location_id,
                },
                name: into.to_owned(),
            },
            label: into.to_owned(),
            source: CloneSource::Location {
                location_id: source.location_id,
                relative_path: "src".to_owned(),
            },
        },
    )
    .await;
    session.close();
    host.stop().await;
    Some(outcome)
}

/// KR-REQ-23.42: a filesystem mounted beneath a directory a device's operation is granted refuses
/// the operation, with the reason, before Git starts.
///
/// No account here can mount anything where the daemon runs, so the test runs itself again inside
/// a namespace that bubblewrap makes, with a filesystem mounted beneath the repository the device
/// clones from, and asserts the refusal there. The control is the same clone from the same
/// repository outside the namespace, where nothing is mounted beneath it, which is made. A host
/// that does not prove Git's reads confined, or whose bubblewrap cannot make a namespace, does not
/// exercise it and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_filesystem_mounted_beneath_a_granted_directory_refuses_a_devices_clone_with_its_reason()
{
    let _place = take_a_place().await;
    let test =
        "a_filesystem_mounted_beneath_a_granted_directory_refuses_a_devices_clone_with_its_reason";
    if let Some(root) = std::env::var_os(INSIDE_A_NAMESPACE) {
        let root = PathBuf::from(root);
        let table = std::fs::read_to_string("/proc/self/mountinfo").expect("the mount table");
        let mounted = root.join("src/mounted");
        assert!(
            table
                .lines()
                .filter_map(|line| line.split(' ').nth(4))
                .any(|point| Path::new(point) == mounted),
            "a filesystem is mounted beneath the repository in here"
        );
        let Some(outcome) = a_device_clones_from_a_repository_in(&root, "inside", test).await
        else {
            // The run outside says so by name: a run that asserted nothing is not a pass.
            println!("{INNER_NOT_EXERCISED}");
            return;
        };
        let refusal = outcome.expect_err("a clone from a repository with a mount beneath it");
        // A device is told the reason in terms of its own location, under the code the refusal has,
        // and is not told where on this host the filesystem is mounted.
        assert!(
            refusal.to_string().starts_with("UPSTREAM_UNAVAILABLE"),
            "the refusal keeps its code: {refusal}"
        );
        let said = said(&refusal);
        assert_eq!(
            said, "a filesystem is mounted inside the location the grant names",
            "the refusal gives its reason without its place"
        );
        assert!(!root.join("inside").exists(), "nothing was cloned");
        println!("{INNER_ASSERTED}");
        return;
    }
    let Some(bwrap) = ["/usr/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .map(Path::new)
        .find(|candidate| candidate.is_file())
    else {
        println!("not exercised: {test} needs bubblewrap, and this host has none");
        return;
    };
    let makes_one = std::process::Command::new(bwrap)
        .args(["--unshare-user", "--dev-bind", "/", "/", "--", "/bin/true"])
        .status()
        .is_ok_and(|status| status.success());
    if !makes_one {
        println!("not exercised: {test} needs a namespace, and bubblewrap cannot make one here");
        return;
    }
    let work = tempfile::TempDir::new().expect("a directory on the internal disk");
    let root = work.path().join("granted");
    std::fs::create_dir(&root).expect("a directory to authorise");
    repository(&root, "src");
    std::fs::create_dir(root.join("src/mounted")).expect("a directory to mount over");
    // The control: nothing is mounted beneath the repository here, and the clone is made.
    let Some(control) = a_device_clones_from_a_repository_in(&root, "outside", test).await else {
        return;
    };
    let cloned: ProjectCloneResult = typed(&control.expect("the clone is made where no mount is"));
    assert_eq!(cloned.operation.state, OperationState::Completed);
    assert!(root.join("outside/README.md").is_file());
    let output = std::process::Command::new(bwrap)
        .args(["--unshare-user", "--dev-bind", "/", "/", "--tmpfs"])
        .arg(root.join("src/mounted"))
        .arg("--setenv")
        .arg(INSIDE_A_NAMESPACE)
        .arg(&root)
        .arg("--")
        .arg(std::env::current_exe().expect("this test's own program"))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .output()
        .expect("the namespace starts");
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success() && report.contains("1 passed"),
        "the run inside the namespace passed: {report}"
    );
    if report.contains(INNER_NOT_EXERCISED) {
        println!(
            "not exercised: {test} asserted nothing, because this host's daemon did not prove Git's reads confined inside the namespace"
        );
        return;
    }
    assert!(
        report.contains(INNER_ASSERTED),
        "the run inside the namespace asserted the refusal: {report}"
    );
}

/// A disk image this account attached at a directory, taken off when it goes. A detach that does
/// not take the image off fails the case that attached it, or, where that case is already failing,
/// is said on standard error.
#[cfg(target_os = "macos")]
struct AttachedImage(PathBuf);

#[cfg(target_os = "macos")]
impl Drop for AttachedImage {
    fn drop(&mut self) {
        if let Err(said) = kr_ipc::testing::volumes::detach_attached(&self.0) {
            let report = format!(
                "the disk image attached at {} did not detach ({said})",
                self.0.display()
            );
            // A second panic while the first unwinds would abort the whole test binary, so a case
            // that has already failed says it here instead.
            if std::thread::panicking() {
                eprintln!("{report}");
            } else {
                panic!("{report}");
            }
        }
    }
}

/// Makes a small disk image in `work` and attaches it at `mounted`, or returns `false` where this
/// host will not.
#[cfg(target_os = "macos")]
fn attach_image(work: &Path, mounted: &Path) -> bool {
    let image = work.join("image.dmg");
    // The image is made from a directory that holds the file the indexer looks for as the volume
    // is attached, in the read and write format a source directory needs.
    let contents = kr_ipc::testing::volumes::never_indexed_contents(work, "image-contents");
    let hdiutil = |arguments: &[&std::ffi::OsStr]| {
        std::process::Command::new("/usr/bin/hdiutil")
            .args(arguments)
            .output()
            .expect("hdiutil starts")
    };
    let made = hdiutil(&[
        "create".as_ref(),
        "-size".as_ref(),
        "2m".as_ref(),
        "-fs".as_ref(),
        "APFS".as_ref(),
        "-volname".as_ref(),
        "krproject".as_ref(),
        "-format".as_ref(),
        "UDRW".as_ref(),
        "-srcfolder".as_ref(),
        contents.as_os_str(),
        image.as_os_str(),
    ]);
    made.status.success()
        && hdiutil(&[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-noverify".as_ref(),
            "-noautoopen".as_ref(),
            "-mountpoint".as_ref(),
            mounted.as_os_str(),
            image.as_os_str(),
        ])
        .status
        .success()
}

/// The image this file attaches is one the system's indexer is told to leave alone: the file that
/// says so is at the root of the volume as it is attached, because the indexer looks for it then,
/// and a volume that something indexes is one that is held when the case detaches it.
#[cfg(target_os = "macos")]
#[test]
fn a_disk_image_a_case_attaches_is_one_the_indexer_leaves_alone() {
    let work = tempfile::TempDir::new().expect("a directory on the internal disk");
    let mounted = work.path().join("mounted");
    std::fs::create_dir(&mounted).expect("a directory to attach at");
    if !attach_image(work.path(), &mounted) {
        println!("not exercised: this host will not attach a disk image");
        return;
    }
    let detach = AttachedImage(mounted.clone());
    assert!(
        mounted.join(".metadata_never_index").is_file(),
        "the volume holds the file that keeps it from being indexed"
    );
    drop(detach);
}

/// A disk image that does not come off fails the case that attached it, and a case that is already
/// failing says so on standard error and ends with its own failure.
#[cfg(target_os = "macos")]
#[test]
fn a_disk_image_that_does_not_detach_fails_the_case_that_attached_it() {
    let said = |panic: Box<dyn std::any::Any + Send>| {
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default()
    };
    // Nothing is attached at this directory, so there is no disk to take off.
    let nothing = tempfile::TempDir::new().expect("a directory with nothing attached");
    let ended = std::panic::catch_unwind(|| drop(AttachedImage(nothing.path().to_path_buf())));
    let ended = said(ended.expect_err("the guard fails the case that holds it"));
    assert!(ended.contains("did not detach"), "{ended}");
    let failing = std::panic::catch_unwind(|| {
        let _guard = AttachedImage(nothing.path().to_path_buf());
        panic!("the case's own failure");
    });
    assert_eq!(
        said(failing.expect_err("the case fails")),
        "the case's own failure"
    );
}

/// KR-REQ-23.42: a disk image this account attaches beneath a directory a device's operation is
/// granted refuses the operation, with the reason and not the place, before Git starts, and the
/// same clone is made once the image is detached.
///
/// A Mac lets an ordinary account attach an image where it likes, so the case attaches one. The
/// control is the same clone from the same repository before the image is attached, which is made.
/// A Mac that will not make or attach an image does not exercise it and says so.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disk_image_attached_beneath_a_granted_directory_refuses_a_devices_clone_with_its_reason()
{
    let _place = take_a_place().await;
    let test =
        "a_disk_image_attached_beneath_a_granted_directory_refuses_a_devices_clone_with_its_reason";
    let work = tempfile::TempDir::new().expect("a directory on the internal disk");
    let root = work.path().join("granted");
    std::fs::create_dir(&root).expect("a directory to authorise");
    repository(&root, "src");
    let mounted = root.join("src/mounted");
    std::fs::create_dir(&mounted).expect("a directory to attach at");
    // The control: nothing is attached beneath the repository, and the clone is made.
    let Some(control) = a_device_clones_from_a_repository_in(&root, "before", test).await else {
        return;
    };
    let cloned: ProjectCloneResult = typed(&control.expect("the clone is made where no mount is"));
    assert_eq!(cloned.operation.state, OperationState::Completed);
    assert!(root.join("before/README.md").is_file());

    let attached = attach_image(work.path(), &mounted);
    if !attached {
        println!("not exercised: {test} needs a disk image, and this host will not attach one");
        return;
    }
    // Whatever happens next, the image goes: the guard detaches it.
    let detach = AttachedImage(mounted);
    let Some(refused) = a_device_clones_from_a_repository_in(&root, "inside", test).await else {
        return;
    };
    let refusal = refused.expect_err("a clone from a repository with a mount beneath it");
    // A device is told the reason in terms of its own location, under the code the refusal has,
    // and is not told where on this host the filesystem is mounted.
    assert!(
        refusal.to_string().starts_with("UPSTREAM_UNAVAILABLE"),
        "the refusal keeps its code: {refusal}"
    );
    assert_eq!(
        said(&refusal),
        "a filesystem is mounted inside the location the grant names",
        "the refusal gives its reason without its place"
    );
    assert!(!root.join("inside").exists(), "nothing was cloned");

    drop(detach);
    let Some(after) = a_device_clones_from_a_repository_in(&root, "after", test).await else {
        return;
    };
    let cloned: ProjectCloneResult = typed(&after.expect("the clone is made once it is detached"));
    assert_eq!(cloned.operation.state, OperationState::Completed);
}

/// KR-REQ-23.42: `host.doctor` says whether this host serves a paired device repository
/// operations, on the terms the door applies, and reports what it shows of the mount residual
/// where the platform confines Git's reads at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_doctor_says_whether_a_paired_device_is_served_repository_operations() {
    use kr_project::service::Refusal;
    use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let mut control = host.client().await;
    let (_device, session) = net_support::paired_device(&host, &owner, PROJECT_RIGHTS).await;
    let doctor: HostDoctorResult = locally(&mut control, Method::HostDoctor, &()).await;
    let proved = host.controller().qualification();
    let status = |result: &HostDoctorResult, id: &str| {
        result
            .checks
            .iter()
            .find(|check| check.id() == id)
            .map(|check| (check.status, check.detail().to_owned()))
    };
    let (served, detail) = status(&doctor, "device-repositories")
        .expect("the doctor reports whether a paired device is served repository operations");
    assert_eq!(
        served,
        match proved.refusal() {
            None => DoctorStatus::Ok,
            Some(Refusal::Platform) => DoctorStatus::NotApplicable,
            Some(_) => DoctorStatus::Warning,
        },
        "the report says what the door reads: {detail}"
    );
    let mounts = status(&doctor, "device-repository-mounts");
    if proved.refusal() == Some(Refusal::Platform) {
        assert!(
            mounts.is_none(),
            "a platform that confines nothing reports nothing about mounts"
        );
    } else {
        let (_, mounts) = mounts.expect("a platform that confines Git's reads reports its mounts");
        assert!(
            mounts.contains("does not close it"),
            "the report says the narrowing is not a closure: {mounts}"
        );
    }
    // A device is told the same, in the export form, and no path or library name is in it.
    let seen: HostDoctorResult = session
        .read(Method::HostDoctor, &())
        .await
        .expect("host.doctor is served to a device");
    assert_eq!(
        status(&seen, "device-repositories").map(|(status, _)| status),
        Some(served)
    );
    session.close();
    host.stop().await;
}

/// KR-REQ-23.42 and KR-REQ-23.43: a macOS host proves the read-confined sandbox profile when it
/// starts, and `host.doctor` says so and says what the mount check leaves. The cases that need a
/// qualified host skip one that is not, so this one fails on a Mac that does not qualify.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_macos_host_proves_the_read_confined_profile_and_the_doctor_says_so() {
    use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_holding_effects(&owner).await;
    let proved = host.controller().qualification();
    assert!(
        proved.qualifies(),
        "this Mac proves the boundary when its daemon starts: {:?}: {}",
        proved.refusal(),
        proved.detail()
    );
    let mut control = host.client().await;
    let doctor: HostDoctorResult = locally(&mut control, Method::HostDoctor, &()).await;
    let check = |id: &str| {
        doctor
            .checks
            .iter()
            .find(|check| check.id() == id)
            .map(|check| (check.status, check.detail().to_owned()))
            .unwrap_or_else(|| panic!("the doctor reports {id}"))
    };
    let (served, detail) = check("device-repositories");
    assert_eq!(served, DoctorStatus::Ok, "{detail}");
    assert!(
        detail.contains("confines what it reads"),
        "the report says why: {detail}"
    );
    let (status, mounts) = check("device-repository-mounts");
    // Nothing on a Mac narrows what a mount can reach, which is the state another platform's check
    // reports as a warning; there is no setting to name, so it carries no remedy.
    assert_eq!(status, DoctorStatus::Warning, "{mounts}");
    assert!(
        doctor
            .checks
            .iter()
            .find(|check| check.id() == "device-repository-mounts")
            .is_some_and(|check| check.remedy().is_none()),
        "and there is nothing to tell the person to change"
    );
    assert!(
        mounts.contains("disk image")
            && mounts.contains("neither refused nor reported")
            && mounts.contains("does not close it"),
        "the report names what a Mac leaves open: {mounts}"
    );
    assert!(
        !mounts.contains("user namespaces") && !mounts.contains("fusermount"),
        "and none of what only Linux has: {mounts}"
    );
    host.stop().await;
}

/// KR-REQ-23.42: the door reads the last proof the daemon made, and `host.doctor` makes another and
/// holds it. A host held as one that did not qualify refuses the five operations with one
/// sentence; the doctor proves it again and the same request is past the door, where the project
/// service decides it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_door_follows_the_last_proof_and_the_doctor_proves_again() {
    use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};

    let _place = take_a_place().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let Some(host) = qualified_host(
        &owner,
        "the_door_follows_the_last_proof_and_the_doctor_proves_again",
    )
    .await
    else {
        return;
    };
    let mut control = host.client().await;
    let (_device, session) = net_support::paired_device(&host, &owner, PROJECT_RIGHTS).await;
    let init = ProjectInitParams {
        destination: destination(&host, "door"),
        label: "door".to_owned(),
        initial_branch: Nullable::null(),
    };
    as_unqualified(&host);
    let refused = remote_mutation(&session, host.environment_id, Method::ProjectInit, &init)
        .await
        .expect_err("a host held as one that did not qualify refuses the operation");
    assert_eq!(said(&refused), REFUSAL);

    let doctor: HostDoctorResult = locally(&mut control, Method::HostDoctor, &()).await;
    let proved = doctor
        .checks
        .iter()
        .find(|check| check.id() == "device-repositories")
        .expect("the doctor reports it");
    assert_eq!(proved.status, DoctorStatus::Ok);
    assert!(host.controller().qualification().qualifies());
    let past = remote_mutation(&session, host.environment_id, Method::ProjectInit, &init)
        .await
        .expect_err("past the door, the project service refuses a path the device names");
    assert_eq!(past.code(), ErrorCode::PermissionDenied);
    assert_ne!(said(&past), REFUSAL, "and says so in its own words: {past}");
    assert!(!host.work().join("door").exists());
    session.close();
    host.stop().await;
}

/// KR-REQ-10.49: a device whose history starts at a moment is shown a version of a change set as
/// the host's number plus an offset that only the host can draw, from the first version its history
/// reaches. It reads, diffs and materialises the version by that number; the host's own number, a
/// number below the first one shown and a number past the newest are each refused in the words of a
/// version the grant does not reach, and the refusal repeats none of them. A repeat of the
/// materialisation under the first attempt's identity finds its record and is answered in the
/// number the device was shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_whose_history_starts_at_a_moment_is_shown_a_version_as_the_hosts_number_plus_an_offset()
 {
    use kr_protocol::changeset::{
        ChangesetCaptureParams, ChangesetCaptureResult, ChangesetMaterializeResult,
        ChangesetReadParams, ChangesetReadResult, DiffReadResult, VersionRef,
    };
    use kr_protocol::ids::ChangeSetVersion;
    use kr_protocol::numbering::OFFSET_FLOOR;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let change_set_id = recorded.plain.change_set_id;
    for _ in 0..2 {
        let _: ChangesetCaptureResult = typed(
            &local_mutation(
                &mut recorded.control,
                env,
                Method::ChangesetCapture,
                &ChangesetCaptureParams {
                    change_set_id: Nullable::some(change_set_id),
                    ..a_capture_of(recorded.workspace)
                },
            )
            .await
            .expect("the owner captures a later version of the change set"),
        );
    }
    let latest = ChangesetReadParams {
        change_set_id,
        version: Nullable::null(),
    };
    let reference = |number: u64| VersionRef {
        change_set_id,
        version: ChangeSetVersion::new(number),
    };

    // The control: a device from the start of time is shown the host's own numbers, and with the
    // dates of the three versions the bound that puts the first one before it can be chosen.
    let (_wide_device, wide) = recorded.device(|_| {}).await;
    let host: ChangesetReadResult = wide
        .read(Method::ChangesetRead, &latest)
        .await
        .expect("a device from the start of time reads the change set");
    let mut dates: Vec<(u64, u64)> = host
        .versions
        .iter()
        .map(|summary| (summary.version.get(), summary.captured_at_ms.get()))
        .collect();
    dates.sort_unstable();
    assert_eq!(dates.iter().map(|d| d.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(
        dates[0].1 < dates[1].1 && dates[1].1 < dates[2].1,
        "the three versions were captured at three moments: {dates:?}"
    );

    // A device whose history starts when the second version was captured reaches the second and
    // the third.
    let (device, record, session) = recorded
        .paired(|grant| {
            grant.history.lower_bound_ms =
                Nullable::some(kr_protocol::scalars::TimestampMs::new(dates[1].1));
        })
        .await;
    let read: ChangesetReadResult = session
        .read(Method::ChangesetRead, &latest)
        .await
        .expect("the device reads the change set's newest version");
    let mut shown: Vec<u64> = read.versions.iter().map(|s| s.version.get()).collect();
    shown.sort_unstable();
    assert_eq!(shown.len(), 2, "{:?}", read.versions);
    let (first, newest) = (shown[0], shown[1]);
    assert!(first >= OFFSET_FLOOR, "{shown:?}");
    assert_eq!(newest, first + 1, "the host's numbers differ by one");
    assert_eq!(read.version.version.get(), newest);
    // The first number shown is the host's number of that version, 2, and the offset the host
    // draws for this change set and this bound: nothing of the version before it is in it.
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, dates[1].1)
        .expect("the host draws the offset of this change set and bound");
    assert_eq!(first, 2 + offset);
    let again: ChangesetReadResult = session
        .read(Method::ChangesetRead, &latest)
        .await
        .expect("the same read");
    assert_eq!(again.version.version, read.version.version, "stable");

    // The number it was shown reads; every other is refused, and the refusal says none of them.
    let named = |number: u64| ChangesetReadParams {
        change_set_id,
        version: Nullable::some(ChangeSetVersion::new(number)),
    };
    let read: ChangesetReadResult = session
        .read(Method::ChangesetRead, &named(first))
        .await
        .expect("the first number the device was shown reads its version");
    assert_eq!(read.version.version.get(), first);
    for refused in [1, 2, 3, first - 1, newest + 1] {
        let error = session
            .read::<_, ChangesetReadResult>(Method::ChangesetRead, &named(refused))
            .await
            .expect_err("a number the device was not shown");
        let told = said(&error);
        assert!(
            told.contains("does not reach change set"),
            "{refused}: {told}"
        );
        assert!(
            !told
                .replace(&change_set_id.to_string(), "<change set>")
                .contains(&refused.to_string()),
            "{refused}: the refusal repeats the number: {told}"
        );
    }

    // The same for a diff of the version.
    let diff: DiffReadResult = session
        .read(Method::DiffRead, &read_of(reference(first)))
        .await
        .expect("a diff of the version by the number the device was shown");
    assert_eq!(diff.source_version.0, Some(reference(first)));
    for refused in [2, 3, first - 1] {
        let error = session
            .read::<_, DiffReadResult>(Method::DiffRead, &read_of(reference(refused)))
            .await
            .expect_err("a number the device was not shown");
        assert!(
            said(&error).contains("does not reach change set"),
            "{refused}: {}",
            said(&error)
        );
    }

    // And for a materialisation, which is also repeated under its first attempt's identity.
    for refused in [2, 3, first - 1] {
        let error = remote_mutation(
            &session,
            env,
            Method::ChangesetMaterialize,
            &materialise_of(reference(refused)),
        )
        .await
        .expect_err("a number the device was not shown");
        assert!(
            said(&error).contains("does not reach change set"),
            "{refused}: {}",
            said(&error)
        );
    }
    let params = materialise_of(reference(first));
    let target = kr_protocol::envelope::ActionTarget::environment(env);
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let one = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    one.claim();
    let window = one.action_window_id();
    let made: ChangesetMaterializeResult = typed(
        &one.mutate_in(
            window.clone(),
            Method::ChangesetMaterialize,
            action,
            target.clone(),
            &params,
        )
        .await
        .expect("the device has the version written out by the number it was shown"),
    );
    assert_eq!(made.materialisation.version, reference(first));
    one.close();
    let two = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    two.claim();
    let repeat = two
        .mutate_in(
            window,
            Method::ChangesetMaterialize,
            action,
            target,
            &params,
        )
        .await;
    assert!(
        repeat.is_ok(),
        "the repeat finds the first attempt's record through the host's number: {:?}",
        repeat.as_ref().err()
    );
    let repeated: ChangesetMaterializeResult =
        typed(&repeat.expect("the repeat was answered, as asserted"));
    assert_eq!(repeated, made, "the materialisation was not made twice");
    two.close();

    // Another bound is another offset: the first device's numbers name nothing to this one.
    let (_later_device, later) = recorded
        .device(|grant| {
            grant.history.lower_bound_ms =
                Nullable::some(kr_protocol::scalars::TimestampMs::new(dates[2].1));
        })
        .await;
    let read: ChangesetReadResult = later
        .read(Method::ChangesetRead, &latest)
        .await
        .expect("a device that reaches the newest version alone reads it");
    assert_eq!(read.versions.len(), 1, "{:?}", read.versions);
    assert!(read.version.version.get() >= OFFSET_FLOOR);
    assert!(
        later
            .read::<_, ChangesetReadResult>(Method::ChangesetRead, &named(first))
            .await
            .is_err(),
        "a number the other device was shown names no version to this one"
    );
    drop(wide);
    recorded.stop().await;
}

/// KR-REQ-10.49: the route of an action holds the request as the device sent it, so that a repeat,
/// whose request the checks before dispatch compare with the route as the device sent it, is the
/// same request however its version number turns back. A materialisation by a shown number leaves a
/// route whose digest is that of the device's own request, not that of the request with the host's
/// number in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn the_route_of_a_materialisation_by_a_shown_number_holds_the_request_the_device_sent() {
    use kr_protocol::changeset::{ChangesetMaterializeResult, VersionRef};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::ids::ChangeSetVersion;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    let bound = kr_protocol::scalars::TimestampMs::new(dates[1]);
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");
    let (device, record, _session) = recorded
        .paired(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;

    let shown = VersionRef {
        change_set_id,
        version: ChangeSetVersion::new(2 + offset),
    };
    let params = materialise_of(shown);
    let target = kr_protocol::envelope::ActionTarget::environment(env);
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let one = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    one.claim();
    let window = one.action_window_id();
    let _: ChangesetMaterializeResult = typed(
        &one.mutate_in(
            window,
            Method::ChangesetMaterialize,
            action,
            target.clone(),
            &params,
        )
        .await
        .expect("the device has the version written out by the number it was shown"),
    );
    let (_, frame) = one.mutation_frame_for(Method::ChangesetMaterialize, action, target, &params);
    let ControlFrame::Mutation(sent) = frame else {
        panic!("the frame is a mutation");
    };
    let routed = recorded
        .host
        .controller()
        .devices()
        .action_route(&record.principal(), action)
        .expect("the routes are readable")
        .expect("the first attempt claimed the route of its action");
    assert_eq!(
        routed.payload_digest,
        Some(
            kr_protocol::digest::mutation_digest(&sent, &record.principal())
                .expect("the request has a digest")
        ),
        "the route holds the request as the device sent it"
    );
    one.close();
    recorded.stop().await;
}

/// KR-REQ-10.49: a repeat of a materialisation by a shown number, sent after the version it names
/// has left the device's reach, is told the outcome is not known, as the repeat of any action that
/// was carried out is. The host cannot turn the number back, so no record answers the repeat, and
/// the route, which holds the request as the device sent it, shows the action was claimed. Were the
/// route to hold the request with the host's own number, the repeat would be told its action
/// identifier was used for another request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_repeat_of_a_materialisation_whose_number_no_longer_turns_back_is_told_the_outcome_is_unknown()
 {
    use kr_protocol::changeset::{ChangesetMaterializeResult, VersionRef};
    use kr_protocol::ids::ChangeSetVersion;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    // A change set of its own, which no pin holds, so that a version of it can be deleted.
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    // The history of the device reaches back to the second version, which is the first it is shown.
    let bound = kr_protocol::scalars::TimestampMs::new(dates[1]);
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");
    let (device, record, _session) = recorded
        .paired(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;

    let shown = VersionRef {
        change_set_id,
        version: ChangeSetVersion::new(2 + offset),
    };
    let params = materialise_of(shown);
    let target = kr_protocol::envelope::ActionTarget::environment(env);
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let one = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    one.claim();
    let window = one.action_window_id();
    let made: ChangesetMaterializeResult = typed(
        &one.mutate_in(
            window.clone(),
            Method::ChangesetMaterialize,
            action,
            target.clone(),
            &params,
        )
        .await
        .expect("the device has the version written out by the number it was shown"),
    );
    one.close();

    // A released materialisation holds nothing, so the second version can be deleted, and the first
    // version the history reaches is then the third: the number the device was shown names no
    // version it can be told of any more.
    kr_changeset::materialise::release(&service, made.materialisation.materialisation_id)
        .expect("the materialisation is released");
    service
        .delete_version(change_set_id, ChangeSetVersion::new(2), None)
        .expect("nothing holds the second version");
    assert_eq!(
        service
            .reach_floor(change_set_id, bound)
            .expect("the floor is read")
            .map(|floor| floor.get()),
        Some(3),
        "the history now reaches the third version first"
    );

    let again = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    again.claim();
    let refused = again
        .mutate_in(
            window,
            Method::ChangesetMaterialize,
            action,
            target,
            &params,
        )
        .await
        .expect_err("a number that no longer turns back is not served again");
    assert_eq!(
        refused.code,
        ErrorCode::OutcomeUnknown,
        "the repeat of an action that was carried out is told its outcome is not known: {refused:?}"
    );
    again.close();
    recorded.stop().await;
}

/// The owner captures a version into `change_set_id`, or into a new change set that nothing pins
/// when none is named.
async fn captured_into(
    recorded: &mut Recorded,
    change_set_id: Nullable<kr_protocol::ids::ChangeSetId>,
) -> kr_protocol::changeset::ChangesetCaptureResult {
    let env = recorded.host.environment_id;
    typed(
        &local_mutation(
            &mut recorded.control,
            env,
            Method::ChangesetCapture,
            &kr_protocol::changeset::ChangesetCaptureParams {
                change_set_id,
                ..a_capture_of(recorded.workspace)
            },
        )
        .await
        .expect("the owner captures a version"),
    )
}

/// KR-REQ-10.49: a version recorded after the floor of its change set was read, with a number at
/// or above that floor and a date before the moment a device's history reaches back to, is refused
/// by its date. The floor alone would admit its number, so the date test stands beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_version_dated_before_the_bound_is_refused_by_its_date_though_the_floor_admits_its_number()
 {
    use kr_controller::changeset::{
        OutOfScope, ScopedEnvironments, VersionScope, version_in_scope,
    };
    use kr_protocol::ids::ChangeSetVersion;
    use kr_protocol::scalars::TimestampMs;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    // A change set of its own, which no pin holds, so that its versions can be deleted.
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<(u64, u64)> = (1..=3)
        .map(|number| {
            let record = service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded");
            (number, record.captured_at_ms.get())
        })
        .collect();
    assert!(
        dates[0].1 < dates[1].1 && dates[1].1 < dates[2].1,
        "the three versions were captured at three moments: {dates:?}"
    );

    // The history of a device reaches back to when the second version was captured, and the floor
    // that is read first is that version.
    let bound = TimestampMs::new(dates[1].1);
    let floor = service
        .reach_floor(change_set_id, bound)
        .expect("the floor is read")
        .expect("the second and third versions are reached");
    assert_eq!(floor.get(), 2);

    // Both versions the history reaches are deleted, and the next one is dated a moment before the
    // bound, as a clock that stepped back would date it.
    for number in [2, 3] {
        service
            .delete_version(change_set_id, ChangeSetVersion::new(number), None)
            .expect("nothing holds the version");
    }
    service.inject_clock(Some(std::sync::Arc::new(move || {
        TimestampMs::new(bound.get() - 1)
    })));
    captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    service.inject_clock(None);
    let late = service
        .record(change_set_id, None)
        .expect("the newest version is recorded");
    assert!(late.version.get() > floor.get(), "numbers are never reused");
    assert!(late.captured_at_ms.get() < bound.get());

    let scope = VersionScope {
        environments: ScopedEnvironments::One(env),
        workspace: None,
        sessions: None,
        captured_since: Some(bound),
    };
    assert!(
        matches!(
            version_in_scope(&service, change_set_id, None, &scope),
            Err(OutOfScope::History)
        ),
        "the version is dated before the moment the history reaches back to"
    );
    assert!(
        matches!(
            version_in_scope(&service, change_set_id, Some(late.version), &scope),
            Err(OutOfScope::History)
        ),
        "naming it changes nothing"
    );
    // A floor read after the record sits past it, so at rest the floor refuses it as well.
    assert_eq!(
        service.reach_floor(change_set_id, bound).expect("read"),
        None
    );
    recorded.stop().await;
}

/// KR-REQ-10.49: through the door, a review subject of a change set whose current version lies
/// below the first version a device's history reaches is not listed to the device and is answered
/// to an acknowledgement as one the host never held, though the moment the host recorded it lies
/// inside the history. Two sessions each hold a subject of one change set, session A at version 2
/// and session B at version 3, for a device whose history starts when version 3 was captured: B's
/// subject is listed and A's is not, and a device whose history starts at the beginning of time is
/// shown both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_review_subject_below_the_first_version_a_devices_history_reaches_is_not_listed_or_acknowledged()
 {
    use kr_attention::event::{EventCursor, EventKind, SourceEvent};
    use kr_protocol::attention::{
        AttentionSource, ReviewAcknowledgeParams, ReviewReadParams, ReviewReadResult, ReviewSubject,
    };
    use kr_protocol::ids::{ChangeSetVersion, SessionEpoch};
    use kr_protocol::scalars::{TimestampMs, U64};

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    let bound = TimestampMs::new(dates[2]);
    assert_eq!(
        service
            .reach_floor(change_set_id, bound)
            .expect("the floor is read")
            .map(|floor| floor.get()),
        Some(3),
        "a history that starts when the third version was captured reaches that one alone"
    );

    // The host heard of each session's version after the history starts, so its date does not
    // keep either subject from the device.
    let (a, b) = (
        SessionId::new(kr_ipc::new_uuid()),
        SessionId::new(kr_ipc::new_uuid()),
    );
    let heard_at = TimestampMs::new(kr_ipc::now_ms().get());
    let events: Vec<SourceEvent> = [(a, 2_u64, 1_u64), (b, 3, 2)]
        .into_iter()
        .map(|(session_id, version, sequence)| {
            SourceEvent::new(
                EventCursor::in_session(session_id, AttentionSource::Semantic, sequence),
                heard_at,
                EventKind::ChangeSetCaptured {
                    session_id,
                    change_set_id,
                    version,
                    summary: String::new(),
                },
            )
        })
        .collect();
    recorded
        .host
        .controller()
        .attention()
        .observe(&events)
        .expect("the store records both versions");
    let subject_of = |session_id: SessionId| ReviewSubject::ChangeSet {
        session_id,
        change_set_id,
    };
    let listing = ReviewReadParams {
        session_id: Nullable::null(),
        subject: Nullable::null(),
        max_reviews: U64::new(50),
        after: Nullable::null(),
    };
    let of_this_change_set = |read: ReviewReadResult| -> Vec<ReviewSubject> {
        read.reviews
            .into_iter()
            .map(|state| state.subject)
            .filter(|subject| {
                matches!(subject, ReviewSubject::ChangeSet { change_set_id: id, .. } if *id == change_set_id)
            })
            .collect()
    };

    let (_whole, whole_session) = recorded.device(|_| {}).await;
    let from_the_start = of_this_change_set(
        whole_session
            .read(Method::ReviewRead, &listing)
            .await
            .expect("a device from the start of time reads the reviews"),
    );
    assert_eq!(from_the_start.len(), 2, "{from_the_start:?}");

    let (_device, session) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;
    let listed = of_this_change_set(
        session
            .read(Method::ReviewRead, &listing)
            .await
            .expect("a device reads the reviews"),
    );
    assert_eq!(listed, vec![subject_of(b)]);

    let acknowledge = |session_id: SessionId, version: u64| {
        let params = ReviewAcknowledgeParams {
            session_id,
            subject: subject_of(session_id),
            version: U64::new(version),
        };
        let session = &session;
        async move {
            session
                .mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::new(1)),
                        ..ActionTarget::environment(env)
                    },
                    None,
                    &ParamsValue::empty(),
                    &params,
                    LIFETIME,
                )
                .await
        }
    };
    let refused = acknowledge(a, 2)
        .await
        .expect_err("a subject below the first version the device reaches is not one it may read");
    let never_held = acknowledge(SessionId::new(kr_ipc::new_uuid()), 2)
        .await
        .expect_err("a subject the host never held");
    assert_eq!(
        refused.code(),
        never_held.code(),
        "{refused} / {never_held}"
    );
    assert!(
        !said(&refused).contains("version"),
        "the refusal says nothing of the version the host holds: {refused}"
    );
    recorded.stop().await;
}

/// The review subjects of one change set that a device is listed.
async fn listed_of_change_set(
    session: &Session,
    change_set_id: kr_protocol::ids::ChangeSetId,
) -> Vec<kr_protocol::attention::ReviewState> {
    use kr_protocol::attention::{ReviewReadParams, ReviewReadResult, ReviewSubject};
    use kr_protocol::scalars::U64;

    let read: ReviewReadResult = session
        .read(
            Method::ReviewRead,
            &ReviewReadParams {
                session_id: Nullable::null(),
                subject: Nullable::null(),
                max_reviews: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("a device reads the reviews");
    read.reviews
        .into_iter()
        .filter(|state| {
            matches!(&state.subject, ReviewSubject::ChangeSet { change_set_id: id, .. } if *id == change_set_id)
        })
        .collect()
}

/// The host hears of one version of a change set that a session captured.
fn heard_captured(
    recorded: &Recorded,
    session_id: SessionId,
    change_set_id: kr_protocol::ids::ChangeSetId,
    versions: &[u64],
) {
    use kr_attention::event::{EventCursor, EventKind, SourceEvent};
    use kr_protocol::attention::AttentionSource;

    let heard_at = kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get());
    let events: Vec<SourceEvent> = versions
        .iter()
        .zip(1_u64..)
        .map(|(version, sequence)| {
            SourceEvent::new(
                EventCursor::in_session(session_id, AttentionSource::Semantic, sequence),
                heard_at,
                EventKind::ChangeSetCaptured {
                    session_id,
                    change_set_id,
                    version: *version,
                    summary: String::new(),
                },
            )
        })
        .collect();
    recorded
        .host
        .controller()
        .attention()
        .observe(&events)
        .expect("the store records the versions");
}

/// KR-REQ-10.49: a device whose history starts at a moment is shown the version a review subject
/// of a change set is at as the host's number plus an offset, and it acknowledges by sending back a
/// number it was shown. The host's own number, the offset and every number below the first version
/// the history reaches are refused in the device's numbers, and so is a number past the current
/// one, which the host refuses before it takes the store. The number of the first version takes,
/// the work stays outstanding, and the number of the current version closes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_review_of_a_change_set_is_acknowledged_by_the_number_the_device_was_shown() {
    use kr_protocol::attention::{ReviewAcknowledgeParams, ReviewSubject};
    use kr_protocol::ids::{ChangeSetVersion, SessionEpoch};
    use kr_protocol::scalars::{TimestampMs, U64};

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    let bound = TimestampMs::new(dates[1]);
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");
    let session_id = SessionId::new(kr_ipc::new_uuid());
    heard_captured(&recorded, session_id, change_set_id, &[2, 3]);
    let subject = ReviewSubject::ChangeSet {
        session_id,
        change_set_id,
    };

    let (_device, session) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;
    let shown = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].current_version.get(), 3 + offset);

    let acknowledge = |version: u64| {
        let params = ReviewAcknowledgeParams {
            session_id,
            subject: subject.clone(),
            version: U64::new(version),
        };
        let session = &session;
        async move {
            session
                .mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::new(1)),
                        ..ActionTarget::environment(env)
                    },
                    None,
                    &ParamsValue::empty(),
                    &params,
                    LIFETIME,
                )
                .await
        }
    };
    let current = (3 + offset).to_string();
    for sent in [3, 2, 1, 0, offset, offset + 1, 3 + offset + 1, u64::MAX / 4] {
        let refused = acknowledge(sent)
            .await
            .expect_err("a number the host did not show this device is refused");
        assert!(
            said(&refused).contains(&current),
            "{sent}: the refusal states the number shown for the current version: {refused}"
        );
    }
    let unread = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(unread[0].acknowledged_version, Nullable::null());
    assert!(unread[0].outstanding);

    acknowledge(2 + offset)
        .await
        .expect("the first version the device was shown");
    let first = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(
        first[0].acknowledged_version,
        Nullable::some(U64::new(2 + offset))
    );
    assert!(first[0].outstanding, "the current version is not read yet");
    acknowledge(3 + offset)
        .await
        .expect("the current version the device was shown");
    let read = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(
        read[0].acknowledged_version,
        Nullable::some(U64::new(3 + offset))
    );
    assert!(!read[0].outstanding);
    recorded.stop().await;
}

/// KR-REQ-10.49: a number inside a gap of the versions a device was shown is taken as an
/// acknowledgement only when its version exists inside the device's grant. A change set has three
/// versions, the second captured for a session the grant does not admit; the device is shown the
/// first and the third, and the number of the second lies between them. It is refused as a number
/// that was never shown, and the numbers of the first and the third take.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_number_between_two_versions_a_device_was_shown_is_taken_only_for_a_version_its_grant_reaches()
 {
    use kr_protocol::attention::{ReviewAcknowledgeParams, ReviewSubject};
    use kr_protocol::ids::{ChangeSetVersion, SessionEpoch};
    use kr_protocol::scalars::{TimestampMs, U64};

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let reached = SessionId::new(kr_ipc::new_uuid());
    let excluded = SessionId::new(kr_ipc::new_uuid());
    let mut change_set_id = Nullable::null();
    for session in [reached, excluded, reached] {
        let captured: kr_protocol::changeset::ChangesetCaptureResult = typed(
            &local_mutation(
                &mut recorded.control,
                env,
                Method::ChangesetCapture,
                &kr_protocol::changeset::ChangesetCaptureParams {
                    change_set_id,
                    session_id: Nullable::some(session),
                    ..a_capture_of(recorded.workspace)
                },
            )
            .await
            .expect("the owner captures a version for a session"),
        );
        change_set_id = Nullable::some(captured.version.change_set_id);
    }
    let change_set_id = change_set_id.0.expect("a change set was made");
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    let bound = TimestampMs::new(dates[0]);
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");
    heard_captured(&recorded, reached, change_set_id, &[1, 3]);
    let subject = ReviewSubject::ChangeSet {
        session_id: reached,
        change_set_id,
    };

    let (_device, session) = recorded
        .device(|grant| {
            grant.history.lower_bound_ms = Nullable::some(bound);
            grant.session_selector = kr_protocol::grant::SessionSelector::These {
                session_ids: [reached].into_iter().collect(),
            };
        })
        .await;
    let shown = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].current_version.get(), 3 + offset);

    let acknowledge = |version: u64| {
        let params = ReviewAcknowledgeParams {
            session_id: reached,
            subject: subject.clone(),
            version: U64::new(version),
        };
        let session = &session;
        async move {
            session
                .mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        session_id: Nullable::some(reached),
                        session_epoch: Nullable::some(SessionEpoch::new(1)),
                        ..ActionTarget::environment(env)
                    },
                    None,
                    &ParamsValue::empty(),
                    &params,
                    LIFETIME,
                )
                .await
        }
    };
    // The number of the second version lies between the two shown.
    let refused = acknowledge(2 + offset)
        .await
        .expect_err("the second version is one the grant does not reach");
    assert!(
        said(&refused).contains(&(3 + offset).to_string()),
        "the refusal states the number shown for the current version: {refused}"
    );
    let unread = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(unread[0].acknowledged_version, Nullable::null());
    assert!(unread[0].outstanding);

    acknowledge(1 + offset)
        .await
        .expect("the first version, which the grant reaches");
    let first = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(
        first[0].acknowledged_version,
        Nullable::some(U64::new(1 + offset))
    );
    acknowledge(3 + offset)
        .await
        .expect("the current version, which the grant reaches");
    let read = listed_of_change_set(&session, change_set_id).await;
    assert!(!read[0].outstanding);
    recorded.stop().await;
}

/// KR-REQ-10.49: a device paired under a grant that sets no lower bound reaches what the host
/// recorded from its pairing on. The version a review of a change set is at is numbered for it
/// from that moment, the device acknowledges by that number, and a read of the version shows the
/// same number: the review and the door that reads versions draw one offset for the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_review_of_a_change_set_is_numbered_from_the_pairing_when_the_grant_has_no_lower_bound() {
    use kr_protocol::attention::{ReviewAcknowledgeParams, ReviewSubject};
    use kr_protocol::ids::SessionEpoch;
    use kr_protocol::numbering::OFFSET_FLOOR;
    use kr_protocol::scalars::U64;

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    let (_device, session) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::null())
        .await;
    // The version is captured after the pairing, so the history reaches it.
    let fourth = captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    let number = fourth.version.version;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    heard_captured(&recorded, session_id, change_set_id, &[number.get()]);
    let subject = ReviewSubject::ChangeSet {
        session_id,
        change_set_id,
    };

    let shown = listed_of_change_set(&session, change_set_id).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    let current = shown[0].current_version.get();
    assert!(
        (OFFSET_FLOOR..2 * OFFSET_FLOOR + number.get()).contains(&current),
        "numbered from the pairing: {current}"
    );
    let offset = current - number.get();

    let params = ReviewAcknowledgeParams {
        session_id,
        subject: subject.clone(),
        version: U64::new(current),
    };
    session
        .mutate(
            Method::ReviewAcknowledge,
            ActionTarget {
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(SessionEpoch::new(1)),
                ..ActionTarget::environment(env)
            },
            None,
            &ParamsValue::empty(),
            &params,
            LIFETIME,
        )
        .await
        .expect("the number the device was shown");
    assert!(
        !listed_of_change_set(&session, change_set_id).await[0].outstanding,
        "the work is closed"
    );

    // The door that reads the version numbers it by the same bound, so the two show one number.
    let read: kr_protocol::changeset::ChangesetReadResult = session
        .read(
            Method::ChangesetRead,
            &kr_protocol::changeset::ChangesetReadParams {
                change_set_id,
                version: Nullable::null(),
            },
        )
        .await
        .expect("the device reads the version its history reaches");
    assert_eq!(read.version.version.get(), current);
    assert!(offset >= OFFSET_FLOOR, "{offset}");
    recorded.stop().await;
}

/// KR-REQ-10.49: the answer to a review's acknowledgement is written in the numbers the device is
/// shown, whether the host performs the action or answers a repeat of it from its record on a new
/// connection: the current version and the version read are the host's numbers plus the offset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_review_acknowledgement_and_a_repeat_of_it_are_answered_in_the_numbers_the_device_is_shown()
 {
    use kr_attention::event::{EventCursor, EventKind, SourceEvent};
    use kr_protocol::attention::{
        AttentionSource, ReviewAcknowledgeParams, ReviewAcknowledgeResult, ReviewSubject,
    };
    use kr_protocol::ids::{ChangeSetVersion, SessionEpoch};
    use kr_protocol::scalars::{TimestampMs, U64};

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    for _ in 0..2 {
        captured_into(&mut recorded, Nullable::some(change_set_id)).await;
    }
    let dates: Vec<u64> = (1..=3)
        .map(|number| {
            service
                .record(change_set_id, Some(ChangeSetVersion::new(number)))
                .expect("the version is recorded")
                .captured_at_ms
                .get()
        })
        .collect();
    let bound = TimestampMs::new(dates[1]);
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");
    // The subject is heard at version 2 and then at version 3.
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let heard_at = TimestampMs::new(kr_ipc::now_ms().get());
    let events: Vec<SourceEvent> = [(2_u64, 1_u64), (3, 2)]
        .into_iter()
        .map(|(version, sequence)| {
            SourceEvent::new(
                EventCursor::in_session(session_id, AttentionSource::Semantic, sequence),
                heard_at,
                EventKind::ChangeSetCaptured {
                    session_id,
                    change_set_id,
                    version,
                    summary: String::new(),
                },
            )
        })
        .collect();
    recorded
        .host
        .controller()
        .attention()
        .observe(&events)
        .expect("the store records the versions");
    let (device, record, _session) = recorded
        .paired(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;
    let target = ActionTarget {
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::new(1)),
        ..ActionTarget::environment(env)
    };
    let params = ReviewAcknowledgeParams {
        session_id,
        subject: ReviewSubject::ChangeSet {
            session_id,
            change_set_id,
        },
        version: U64::new(2 + offset),
    };

    let first = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    first.claim();
    let window = first.action_window_id();
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let performed: ReviewAcknowledgeResult = typed(
        &first
            .mutate_in(
                window.clone(),
                Method::ReviewAcknowledge,
                action_id,
                target.clone(),
                &params,
            )
            .await
            .expect("the device acknowledges the first version it was shown"),
    );
    assert_eq!(performed.review.current_version, U64::new(3 + offset));
    assert_eq!(
        performed.review.acknowledged_version,
        Nullable::some(U64::new(2 + offset))
    );
    assert!(performed.review.outstanding);
    first.close();

    let again = net_support::RawDevice::connect(&recorded.host, &device, &record).await;
    again.claim();
    let repeated: ReviewAcknowledgeResult = typed(
        &again
            .mutate_in(
                window,
                Method::ReviewAcknowledge,
                action_id,
                target,
                &params,
            )
            .await
            .expect("a repeat of the action is answered from the host's record"),
    );
    assert_eq!(
        repeated, performed,
        "the repeat is answered as the first was"
    );
    recorded.stop().await;
}

/// Whether `text` holds `number` as a whole number: its digits, with no digit before or after.
fn holds_number(text: &str, number: u64) -> bool {
    let digits = number.to_string();
    text.match_indices(&digits).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + digits.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_digit()) && !after.is_some_and(|c| c.is_ascii_digit())
    })
}

/// An answer in full, or the words of the refusal, as text to search.
fn told<T: std::fmt::Debug>(answer: std::result::Result<T, ClientError>) -> String {
    match answer {
        Ok(answer) => format!("answered {answer:?}"),
        Err(error) => format!("refused {}", said(&error)),
    }
}

/// What a device is told at each surface that can carry the number of a version, one text for
/// each: the host's number of the version is `host_number` and the number this device was shown for
/// it is `shown_number`. The acknowledgement comes last, since it changes the review.
async fn told_at_each_surface(
    recorded: &Recorded,
    session: &Session,
    change_set_id: kr_protocol::ids::ChangeSetId,
    session_id: SessionId,
    host_number: u64,
    shown_number: u64,
) -> Vec<(&'static str, String)> {
    use kr_protocol::attention::{
        ReviewAcknowledgeParams, ReviewReadParams, ReviewReadResult, ReviewSubject,
        VisitChangedParams, VisitChangedResult,
    };
    use kr_protocol::changeset::{
        ChangesetReadParams, ChangesetReadResult, DiffReadResult, VersionRef,
    };
    use kr_protocol::ids::{ChangeSetVersion, SessionEpoch};
    use kr_protocol::scalars::U64;

    let env = recorded.host.environment_id;
    let named = |number: u64| ChangesetReadParams {
        change_set_id,
        version: Nullable::some(ChangeSetVersion::new(number)),
    };
    let reference = |number: u64| VersionRef {
        change_set_id,
        version: ChangeSetVersion::new(number),
    };
    let mut told_at = Vec::new();
    told_at.push((
        "changeset.read, newest",
        told(
            session
                .read::<_, ChangesetReadResult>(
                    Method::ChangesetRead,
                    &ChangesetReadParams {
                        change_set_id,
                        version: Nullable::null(),
                    },
                )
                .await,
        ),
    ));
    told_at.push((
        "changeset.read, the number shown",
        told(
            session
                .read::<_, ChangesetReadResult>(Method::ChangesetRead, &named(shown_number))
                .await,
        ),
    ));
    told_at.push((
        "diff.read, the number shown",
        told(
            session
                .read::<_, DiffReadResult>(Method::DiffRead, &read_of(reference(shown_number)))
                .await,
        ),
    ));
    told_at.push((
        "changeset.read, the host's number",
        told(
            session
                .read::<_, ChangesetReadResult>(Method::ChangesetRead, &named(host_number))
                .await,
        ),
    ));
    told_at.push((
        "review.read",
        told(
            session
                .read::<_, ReviewReadResult>(
                    Method::ReviewRead,
                    &ReviewReadParams {
                        session_id: Nullable::null(),
                        subject: Nullable::null(),
                        max_reviews: U64::new(50),
                        after: Nullable::null(),
                    },
                )
                .await,
        ),
    ));
    told_at.push((
        "visit.changed",
        told(
            session
                .read::<_, VisitChangedResult>(
                    Method::VisitChanged,
                    &VisitChangedParams {
                        session_id,
                        max_changes: U64::new(100),
                        summarise: false,
                    },
                )
                .await,
        ),
    ));
    let workspace = session
        .read::<_, WorkspaceReadResult>(
            Method::WorkspaceRead,
            &WorkspaceReadParams {
                workspace_id: recorded.workspace,
            },
        )
        .await;
    let project = workspace
        .as_ref()
        .expect("workspace.read is served to the device")
        .workspace
        .project_repository_id;
    told_at.push(("workspace.read", told(workspace)));
    told_at.push((
        "workspace.list",
        told(
            session
                .read::<_, WorkspaceListResult>(
                    Method::WorkspaceList,
                    &WorkspaceListParams {
                        environment_id: env,
                        project_repository_id: Nullable::some(project),
                    },
                )
                .await,
        ),
    ));
    told_at.push((
        "project.read",
        told(
            session
                .read::<_, ProjectReadResult>(
                    Method::ProjectRead,
                    &ProjectReadParams {
                        project_repository_id: project,
                    },
                )
                .await,
        ),
    ));
    told_at.push((
        "review.acknowledge, the host's number",
        told(
            session
                .mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::new(1)),
                        ..ActionTarget::environment(env)
                    },
                    None,
                    &ParamsValue::empty(),
                    &ReviewAcknowledgeParams {
                        session_id,
                        subject: ReviewSubject::ChangeSet {
                            session_id,
                            change_set_id,
                        },
                        version: U64::new(host_number),
                    },
                    LIFETIME,
                )
                .await
                .map(|_| "accepted"),
        )
        // A refusal repeats the number the caller sent, which is the caller's own; what it adds
        // is the number shown.
        .replace(&format!("not {host_number}"), "not the number sent"),
    ));
    told_at
}

/// KR-REQ-10.49: the host numbered a change set's versions 424241 and 424242, pinned both, and
/// heard of the second as a version a session captured. A device whose history starts at a moment
/// after the first version before them is told neither number as a whole number, nor the host's
/// words that hold one, at any surface that can carry it: the door that reads versions, the
/// review and its refusal, the change feed, and the pinned item of the workspace and project
/// reads. It is told its own numbers where it is shown one. A device whose history starts at the
/// beginning of time is told the host's numbers and words, and one paired with no lower bound is
/// told none of the host's numbers either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "this platform runs no Git, so the daemon refuses every repository operation this case needs"
)]
async fn a_device_whose_history_has_a_bound_is_told_no_host_number_of_a_version_at_any_surface() {
    use kr_attention::event::{EventCursor, EventKind, SourceEvent};
    use kr_protocol::attention::AttentionSource;
    use kr_protocol::changeset::{ChangesetCaptureParams, ChangesetCaptureResult};
    use kr_protocol::ids::ChangeSetVersion;
    use kr_protocol::numbering::OFFSET_FLOOR;
    use kr_protocol::scalars::TimestampMs;

    const FIRST: u64 = 424_241;
    const SECOND: u64 = 424_242;
    const FEED_SENTENCE: &str = "a version of a change set was recorded";
    const PIN_SENTENCE: &str = "a version of a change set is pinned against this workspace";

    let _place = take_a_place().await;
    let mut recorded = Recorded::start().await;
    let env = recorded.host.environment_id;
    let service = recorded.host.controller().changesets().service().clone();
    let change_set_id = captured_into(&mut recorded, Nullable::null())
        .await
        .version
        .change_set_id;
    {
        // The host's next version of this change set takes the number 424241, as a store that
        // had recorded that many would number it.
        let store = rusqlite::Connection::open(
            kr_changeset::ChangeSetService::root_of(&recorded.host.environment_paths())
                .join(kr_changeset::store::STORE_FILE_NAME),
        )
        .expect("the change-set store opens");
        store
            .busy_timeout(std::time::Duration::from_secs(10))
            .expect("the store waits for the writer that holds it");
        let rows = store
            .execute(
                "UPDATE change_sets SET next_version = ?2 WHERE change_set_id = ?1",
                rusqlite::params![change_set_id.get().as_bytes().to_vec(), 424_241_i64],
            )
            .expect("the next number is set");
        assert_eq!(rows, 1);
    }
    // Both devices below are paired before the two versions, so that their history reaches them.
    let (_unbounded_device, unbounded) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::null())
        .await;
    let (_wide_device, wide) = recorded.device(|_| {}).await;
    for expected in [FIRST, SECOND] {
        let captured: ChangesetCaptureResult = typed(
            &local_mutation(
                &mut recorded.control,
                env,
                Method::ChangesetCapture,
                &ChangesetCaptureParams {
                    change_set_id: Nullable::some(change_set_id),
                    pin: true,
                    ..a_capture_of(recorded.workspace)
                },
            )
            .await
            .expect("the owner captures and pins a version"),
        );
        assert_eq!(captured.version.version.get(), expected);
    }
    let date_of = |number: u64| {
        service
            .record(change_set_id, Some(ChangeSetVersion::new(number)))
            .expect("the version is recorded")
            .captured_at_ms
            .get()
    };
    let dates = [date_of(1), date_of(FIRST), date_of(SECOND)];
    assert!(dates[0] < dates[1] && dates[1] < dates[2], "{dates:?}");
    let bound = TimestampMs::new(dates[1]);
    let (_bounded_device, bounded) = recorded
        .device(|grant| grant.history.lower_bound_ms = Nullable::some(bound))
        .await;
    let offset = recorded
        .host
        .controller()
        .attention()
        .change_set_offset(change_set_id, bound.get())
        .expect("the host draws the offset of this change set and bound");

    let session_id = SessionId::new(kr_ipc::new_uuid());
    let host_words = format!("version {SECOND} of change set {change_set_id} was recorded");
    recorded
        .host
        .controller()
        .attention()
        .observe(&[SourceEvent::new(
            EventCursor::new(AttentionSource::Semantic, 1_000),
            TimestampMs::new(kr_ipc::now_ms().get()),
            EventKind::ChangeSetCaptured {
                session_id,
                change_set_id,
                version: SECOND,
                summary: host_words.clone(),
            },
        )])
        .expect("the host records the version it heard of");
    let unbounded_review = listed_of_change_set(&unbounded, change_set_id).await;
    assert_eq!(unbounded_review.len(), 1, "{unbounded_review:?}");
    let unbounded_offset = unbounded_review[0].current_version.get() - SECOND;
    assert!(unbounded_offset >= OFFSET_FLOOR, "{unbounded_offset}");

    let bounded_told = told_at_each_surface(
        &recorded,
        &bounded,
        change_set_id,
        session_id,
        SECOND,
        SECOND + offset,
    )
    .await;
    let unbounded_told = told_at_each_surface(
        &recorded,
        &unbounded,
        change_set_id,
        session_id,
        SECOND,
        SECOND + unbounded_offset,
    )
    .await;
    let wide_told =
        told_at_each_surface(&recorded, &wide, change_set_id, session_id, SECOND, SECOND).await;
    for (kind, told) in [
        ("a bound", &bounded_told),
        ("no lower bound", &unbounded_told),
    ] {
        for (surface, answer) in told {
            for number in [FIRST, SECOND] {
                assert!(
                    !holds_number(answer, number),
                    "{kind}, {surface}: told the host's number {number}: {answer}"
                );
            }
            assert!(
                !answer.contains(&host_words),
                "{kind}, {surface}: told the host's words: {answer}"
            );
        }
    }
    let at = |told: &[(&'static str, String)], surface: &str| -> String {
        told.iter()
            .find(|(name, _)| *name == surface)
            .map(|(_, answer)| answer.clone())
            .unwrap_or_else(|| panic!("no answer was kept for {surface}"))
    };

    // A device with a bound, and one paired with no lower bound, which the pairing numbers from its
    // grant's start, are told their own numbers where they are shown one, and the sentences.
    for (kind, told, offset) in [
        ("a bound", &bounded_told, offset),
        ("no lower bound", &unbounded_told, unbounded_offset),
    ] {
        for surface in [
            "changeset.read, the number shown",
            "diff.read, the number shown",
        ] {
            assert!(
                at(told, surface).starts_with("answered"),
                "{kind}, {surface}"
            );
        }
        let newest = at(told, "changeset.read, newest");
        assert!(holds_number(&newest, FIRST + offset), "{kind}: {newest}");
        assert!(holds_number(&newest, SECOND + offset), "{kind}: {newest}");
        assert!(
            !holds_number(&newest, 1 + offset),
            "{kind}, a version below the floor: {newest}"
        );
        assert!(
            at(told, "changeset.read, the host's number").starts_with("refused"),
            "{kind}: the host's number is not one the device was shown"
        );
        let review = at(told, "review.read");
        assert!(holds_number(&review, SECOND + offset), "{kind}: {review}");
        let refusal = at(told, "review.acknowledge, the host's number");
        assert!(refusal.starts_with("refused"), "{kind}: {refusal}");
        assert!(
            holds_number(&refusal, SECOND + offset),
            "{kind}: the refusal states the number shown: {refusal}"
        );
        let feed = at(told, "visit.changed");
        assert!(feed.contains(FEED_SENTENCE), "{kind}: {feed}");
        assert!(!feed.contains(&change_set_id.to_string()), "{kind}: {feed}");
        for surface in ["workspace.list", "workspace.read", "project.read"] {
            let pinned = at(told, surface);
            assert!(
                pinned.starts_with("answered"),
                "{kind}, {surface}: {pinned}"
            );
            assert!(pinned.contains(PIN_SENTENCE), "{kind}, {surface}: {pinned}");
        }
    }

    // The control: a device from the start of time is told the host's numbers and words.
    let newest = at(&wide_told, "changeset.read, newest");
    assert!(
        holds_number(&newest, FIRST) && holds_number(&newest, SECOND),
        "{newest}"
    );
    for surface in [
        "changeset.read, the number shown",
        "diff.read, the number shown",
        "changeset.read, the host's number",
        "review.acknowledge, the host's number",
    ] {
        assert!(at(&wide_told, surface).starts_with("answered"), "{surface}");
    }
    assert!(holds_number(&at(&wide_told, "review.read"), SECOND));
    assert!(at(&wide_told, "visit.changed").contains(&host_words));
    for surface in ["workspace.list", "workspace.read", "project.read"] {
        let pinned = at(&wide_told, surface);
        assert!(!pinned.contains(PIN_SENTENCE), "{surface}: {pinned}");
        assert!(
            holds_number(&pinned, FIRST) || holds_number(&pinned, SECOND),
            "{surface}: {pinned}"
        );
    }
    recorded.stop().await;
}
