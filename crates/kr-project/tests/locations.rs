//! The owner's authorised locations: the policy, the held handles, the confirmation each decision
//! needs and the binding of a repository to the source it is read through.
//!
//! Every name this host resolves through a location descends from a handle the owner authorised.
//!
//! The owner's own location-bound path is here too: a clone and a workspace made through
//! locations, the withdrawal that stops each at its next admission, and the metadata discovery
//! that refuses a repository whose Git metadata would lead outside the location.
//!
//! The daemon's owner is stood in by [`support::TestOwner`], which issues and consumes challenges
//! the way the daemon's ceremony does; the ceremony's own cryptography is proved through the real
//! daemon in `kr-controller`'s suite.
//!
//! Every kr-project suite runs where the service runs Git, which Windows refuses outright; the
//! refusal itself is in `tests/boundary.rs`.

#![cfg(not(windows))]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_ipc::testing::volumes;
use kr_project::ProjectService;
use kr_project::discovery::{Discovered, MAX_ALTERNATE_DEPTH, discover, discover_through};
use kr_project::git::{Interposition, ReadAdmission};
use kr_project::identity::OpenedRepository;
use kr_project::policy::{Admitting, LocationUse};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, EnvironmentId, GrantId, ProjectLocationId, ProjectRepositoryId, WorkspaceId,
};
use kr_protocol::pairing::OwnerConfirmationRequest;
use kr_protocol::project::{
    AdoptionFlow, AuthorisedLocation, CloneSource, DestinationParent, DestinationRequest,
    InclusionChoice, InclusionPolicy, IsolationMechanism, LocationAttachment,
    LocationAuthorisation, LocationPurpose, LocationState, OperationState, ProjectAdoptParams,
    ProjectCloneParams, ProjectCloneResult, ProjectLocationAttachParams,
    ProjectLocationAttachResult, ProjectLocationAuthoriseParams, ProjectLocationListParams,
    ProjectLocationWithdrawParams, ProjectOperationCancelParams, RemoteSpecification,
    RemoteTransport, RetentionPolicy, WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceKind,
    WorkspaceListParams, WorkspaceRemoveParams, WorkspaceState,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_transfer::{AuthorisedDirectory, RelativeName};

use support::{
    Fixture, TestOwner, action, actor, destination, git_raw, names_in, ordinary_repository, sign,
    submission,
};

const AUTHORISE: &str = "project.location.authorise";
const ATTACH: &str = "project.location.attach";
const WITHDRAW: &str = "project.location.withdraw";

fn authorise_params(
    environment_id: EnvironmentId,
    path: &Path,
    purpose: LocationPurpose,
    grant: Option<GrantId>,
) -> ProjectLocationAuthoriseParams {
    ProjectLocationAuthoriseParams {
        location_id: Nullable(None),
        environment_id,
        grant_id: Nullable(grant),
        purpose,
        label: "a place the owner chose".to_owned(),
        path: path.display().to_string(),
        owner_confirmation: Nullable(None),
    }
}

/// Asks for a challenge, expecting one.
fn challenge_for(
    service: &ProjectService,
    owner: &TestOwner,
    params: &ProjectLocationAuthoriseParams,
    seed: u8,
) -> OwnerConfirmationRequest {
    let answered = service
        .project_location_authorise(
            &actor(),
            params,
            Some(&submission(AUTHORISE, seed, false)),
            Some(owner),
        )
        .expect("the first submission is answered");
    match answered.outcome {
        LocationAuthorisation::ConfirmationRequired { request } => request,
        LocationAuthorisation::Authorised { .. } => {
            panic!("a first submission with no proof authorises nothing")
        }
    }
}

/// Submits the same action again with the owner's proof.
fn confirm(
    service: &ProjectService,
    owner: &TestOwner,
    params: &ProjectLocationAuthoriseParams,
    request: &OwnerConfirmationRequest,
    seed: u8,
) -> Result<AuthorisedLocation, kr_project::ProjectError> {
    let proven = ProjectLocationAuthoriseParams {
        owner_confirmation: Nullable(Some(sign(request))),
        ..params.clone()
    };
    let answered = service.project_location_authorise(
        &actor(),
        &proven,
        Some(&submission(AUTHORISE, seed, true)),
        Some(owner),
    )?;
    match answered.outcome {
        LocationAuthorisation::Authorised { location } => Ok(location),
        LocationAuthorisation::ConfirmationRequired { .. } => {
            panic!("a submission carrying a proof is not answered with another challenge")
        }
    }
}

/// Authorises one location end to end.
fn authorised(
    service: &ProjectService,
    owner: &TestOwner,
    params: &ProjectLocationAuthoriseParams,
    seed: u8,
) -> AuthorisedLocation {
    let request = challenge_for(service, owner, params, seed);
    confirm(service, owner, params, &request, seed).expect("the confirmed authorisation succeeds")
}

fn adopt(fixture: &Fixture, parent: &Path, name: &str, seed: u8) -> ProjectRepositoryId {
    ordinary_repository(parent, name);
    adopt_checkout(fixture, parent, name, seed).expect("the checkout is adopted")
}

/// Registers the checkout at `name` in `parent` as it is, which another name may already have done.
fn adopt_checkout(
    fixture: &Fixture,
    parent: &Path,
    name: &str,
    seed: u8,
) -> kr_project::Result<ProjectRepositoryId> {
    fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(fixture.environment_id(), parent, name),
                label: name.to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", seed)),
        )
        .map(|adopted| adopted.project.project_repository_id)
}

fn attach_params(
    project: ProjectRepositoryId,
    location: Option<ProjectLocationId>,
) -> ProjectLocationAttachParams {
    ProjectLocationAttachParams {
        project_repository_id: project,
        location_id: Nullable(location),
        owner_confirmation: Nullable(None),
    }
}

/// Binds a repository to a source location end to end, or returns the refusal.
fn attach(
    service: &ProjectService,
    owner: &TestOwner,
    project: ProjectRepositoryId,
    location: ProjectLocationId,
    seed: u8,
) -> Result<ProjectLocationAttachResult, kr_project::ProjectError> {
    let params = attach_params(project, Some(location));
    let first = service.project_location_attach(
        &actor(),
        &params,
        Some(&submission(ATTACH, seed, false)),
        Some(owner),
    )?;
    let LocationAttachment::ConfirmationRequired { request } = first.outcome else {
        panic!("a binding's first submission is answered with its challenge");
    };
    service.project_location_attach(
        &actor(),
        &ProjectLocationAttachParams {
            owner_confirmation: Nullable(Some(sign(&request))),
            ..params
        },
        Some(&submission(ATTACH, seed, true)),
        Some(owner),
    )
}

fn source_use(environment_id: EnvironmentId, admitting: Admitting) -> LocationUse {
    LocationUse {
        purpose: LocationPurpose::Source,
        environment_id,
        admitting,
    }
}

/// A destination beneath a location.
fn through(
    environment_id: EnvironmentId,
    location: ProjectLocationId,
    name: &str,
) -> DestinationRequest {
    DestinationRequest {
        environment_id,
        parent: DestinationParent::Location {
            location_id: location,
        },
        name: name.to_owned(),
    }
}

/// A source beneath a location.
fn beneath(location: ProjectLocationId, relative_path: &str) -> CloneSource {
    CloneSource::Location {
        location_id: location,
        relative_path: relative_path.to_owned(),
    }
}

/// A remote at a path on this host, which only the owner names.
fn local_remote(path: &Path) -> CloneSource {
    CloneSource::Remote {
        remote: RemoteSpecification {
            remote_name: "origin".to_owned(),
            transport: RemoteTransport::LocalPath,
            url: path.display().to_string(),
            provider: String::new(),
            credential_broker: String::new(),
        },
    }
}

fn clone_into(
    service: &ProjectService,
    destination: DestinationRequest,
    source: CloneSource,
    seed: u8,
) -> Result<ProjectCloneResult, kr_project::ProjectError> {
    service.project_clone(
        &actor(),
        &ProjectCloneParams {
            destination,
            label: "cloned".to_owned(),
            source,
        },
        Some(&action("project.clone", seed)),
    )
}

/// An independent clone made through a destination, or its preview.
fn workspace_through(
    service: &ProjectService,
    project: ProjectRepositoryId,
    destination: DestinationRequest,
    preview_only: bool,
    seed: u8,
) -> Result<WorkspaceCreateResult, kr_project::ProjectError> {
    service.workspace_create(
        &actor(),
        &WorkspaceCreateParams {
            project_repository_id: project,
            label: "through a location".to_owned(),
            kind: WorkspaceKind::Isolated,
            isolation: Nullable(Some(IsolationMechanism::IndependentClone)),
            policy: InclusionPolicy {
                dirty_files: InclusionChoice::Include,
                untracked_files: InclusionChoice::Include,
                submodules: InclusionChoice::Exclude,
                binary_files: InclusionChoice::Exclude,
                generated_artefacts: InclusionChoice::Exclude,
            },
            base_revision: Nullable(None),
            base_change_set_id: Nullable(None),
            destination: Nullable(Some(destination)),
            preview_only,
        },
        Some(&action("workspace.create", seed)),
    )
}

/// Makes a directory and authorises it for the owner, for one purpose.
fn owner_location(
    fixture: &Fixture,
    owner: &TestOwner,
    root: &Path,
    purpose: LocationPurpose,
    seed: u8,
) -> ProjectLocationId {
    std::fs::create_dir_all(root).expect("a directory to authorise");
    authorised(
        fixture.service(),
        owner,
        &authorise_params(fixture.environment_id(), root, purpose, None),
        seed,
    )
    .location_id
}

fn withdraw(service: &ProjectService, location: ProjectLocationId, seed: u8) {
    service
        .project_location_withdraw(
            &ProjectLocationWithdrawParams {
                location_id: location,
            },
            Some(&action(WITHDRAW, seed)),
        )
        .expect("the owner withdraws the location");
}

/// Withdraws `location` just before the first Git child whose description starts with
/// `describe` starts, which is after that invocation's own admission, and lets the child start
/// only once the withdrawal has committed.
///
/// The withdrawal runs on another thread, as the owner's request would: the window this acts in
/// is the real one between one admission and the next.
fn withdrawing_during<R>(
    fixture: &mut Fixture,
    describe: &'static str,
    location: ProjectLocationId,
    seed: u8,
    run: impl FnOnce(&Fixture) -> R,
) -> R {
    let (ask, asked) = std::sync::mpsc::channel::<()>();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let ask = Mutex::new(ask);
    let finished = Mutex::new(finished);
    let once = AtomicBool::new(false);
    fixture.interpose(Interposition::new(Arc::new(
        move |described: &str, _: &Path, _: &Path| {
            if described.starts_with(describe) && !once.swap(true, Ordering::SeqCst) {
                let _ = ask.lock().expect("the channel").send(());
                let _ = finished
                    .lock()
                    .expect("the channel")
                    .recv_timeout(Duration::from_secs(60));
            }
        },
    )));
    let fixture = &*fixture;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            if asked.recv_timeout(Duration::from_secs(60)).is_ok() {
                withdraw(fixture.service(), location, seed);
                let _ = done.send(());
            }
        });
        run(fixture)
    })
}

fn journal(fixture: &Fixture) -> rusqlite::Connection {
    rusqlite::Connection::open(
        ProjectService::root_of(&fixture.host().environment())
            .join(kr_project::store::STORE_FILE_NAME),
    )
    .expect("the journal opens")
}

/// A nullable identifier column, as the journal holds it.
type IdColumn = Option<Vec<u8>>;

/// A nullable text column.
type TextColumn = Option<String>;

fn bytes(id: Uuid) -> Vec<u8> {
    id.as_bytes().to_vec()
}

#[test]
fn an_owner_location_is_authorised_after_its_confirmation_and_not_before() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("projects");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Destination,
        None,
    );
    let request = challenge_for(fixture.service(), &owner, &params, 1);
    // An owner location has no recipient device, and it carries both rights unintersected.
    assert!(request.destination_keys.0.is_none());
    assert_eq!(
        request.destination_rights,
        [ActionRight::ProjectCreate, ActionRight::WorkspaceManage]
            .into_iter()
            .collect()
    );
    // Nothing is authorised, and nothing is recorded, before the proof arrives.
    let listed = fixture
        .service()
        .project_location_list(&ProjectLocationListParams {
            environment_id: fixture.environment_id(),
            grant_id: Nullable(None),
        })
        .expect("the list reads");
    assert!(listed.locations.is_empty(), "{listed:?}");
    // A repeat of the same request is given the same challenge rather than a second one.
    let again = challenge_for(fixture.service(), &owner, &params, 1);
    assert_eq!(again, request);
    assert_eq!(owner.issued(), 1);

    let location = confirm(fixture.service(), &owner, &params, &request, 1)
        .expect("the confirmed authorisation succeeds");
    assert_eq!(location.state, LocationState::Active);
    assert_eq!(location.purpose, LocationPurpose::Destination);
    assert!(location.grant_id.0.is_none());
    assert_eq!(location.path, root.display().to_string());
    let listed = fixture
        .service()
        .project_location_list(&ProjectLocationListParams {
            environment_id: fixture.environment_id(),
            grant_id: Nullable(None),
        })
        .expect("the list reads");
    assert_eq!(listed.locations, vec![location]);
}

#[test]
fn authorisation_refuses_a_proof_for_anything_but_its_own_challenge() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let first = fixture.work().join("first");
    let second = fixture.work().join("second");
    std::fs::create_dir(&first).expect("a directory");
    std::fs::create_dir(&second).expect("a directory");
    let first_params = authorise_params(
        fixture.environment_id(),
        &first,
        LocationPurpose::Source,
        None,
    );
    let second_params = authorise_params(
        fixture.environment_id(),
        &second,
        LocationPurpose::Source,
        None,
    );
    let first_request = challenge_for(fixture.service(), &owner, &first_params, 3);
    let second_request = challenge_for(fixture.service(), &owner, &second_params, 4);

    // A proof for the other action's challenge answers nothing here.
    let crossed = confirm(fixture.service(), &owner, &first_params, &second_request, 3)
        .expect_err("a proof for another challenge is refused");
    assert_eq!(crossed.code(), ErrorCode::OwnerConfirmationRequired);

    // A proof with no challenge outstanding for its action is refused and records nothing.
    let unasked = confirm(fixture.service(), &owner, &first_params, &first_request, 5)
        .expect_err("an action that was never challenged has nothing to answer");
    assert_eq!(unasked.code(), ErrorCode::OwnerConfirmationRequired);

    // A signature that is not the owner's is refused by the ceremony, and the challenge stays
    // outstanding for the owner's own proof.
    let mut forged = sign(&first_request);
    forged.signature = kr_protocol::scalars::Signature64::from_bytes([0; 64]);
    let refused = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &ProjectLocationAuthoriseParams {
                owner_confirmation: Nullable(Some(forged)),
                ..first_params.clone()
            },
            Some(&submission(AUTHORISE, 3, true)),
            Some(&owner),
        )
        .expect_err("a forged proof is refused");
    assert_eq!(refused.code(), ErrorCode::OwnerConfirmationRequired);

    // The same action's request, changed after the challenge was issued, is not the request the
    // owner confirmed.
    let changed = ProjectLocationAuthoriseParams {
        label: "a different label".to_owned(),
        ..first_params.clone()
    };
    let refused = confirm(fixture.service(), &owner, &changed, &first_request, 3)
        .expect_err("a changed request is not the confirmed one");
    assert_eq!(refused.code(), ErrorCode::OwnerConfirmationRequired);

    // None of that spent the challenge or recorded an answer.
    let location = confirm(fixture.service(), &owner, &first_params, &first_request, 3)
        .expect("the owner's own proof for the unchanged request authorises it");
    assert_eq!(location.path, first.display().to_string());

    // A proof that was spent is spent: the second action's challenge is still its own, and the
    // first action's proof replayed under it does not answer it.
    let replayed = confirm(fixture.service(), &owner, &second_params, &first_request, 4)
        .expect_err("a spent proof is refused under another action");
    assert_eq!(replayed.code(), ErrorCode::OwnerConfirmationRequired);

    // No owner, no authorisation.
    let unowned = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &second_params,
            Some(&submission(AUTHORISE, 6, false)),
            None,
        )
        .expect_err("a host with no enrolled owner authorises nothing");
    assert_eq!(unowned.code(), ErrorCode::HostNotConfigured);
}

#[test]
fn location_matches_exact_grant_environment_and_purpose() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let grant = GrantId::new(Uuid::from_bytes([0x61; 16]));
    let root = fixture.work().join("shared");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let environment = fixture.environment_id();

    let owners_source = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, None),
        10,
    );
    let owners_destination = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Destination, None),
        11,
    );

    let policy = fixture.service().locations();
    // The owner's source admits the owner's own read of a source, and the owner's decision.
    policy
        .admit(
            owners_source.location_id,
            &source_use(environment, Admitting::Caller(None)),
        )
        .expect("the owner's source admits the owner");
    policy
        .admit(
            owners_source.location_id,
            &source_use(environment, Admitting::OwnerDecision),
        )
        .expect("and the owner's decision about it");
    // Nothing else: another purpose, another environment, or a caller bounded by a grant.
    for wanted in [
        LocationUse {
            purpose: LocationPurpose::Destination,
            ..source_use(environment, Admitting::Caller(None))
        },
        source_use(
            EnvironmentId::new(Uuid::from_bytes([0x63; 16])),
            Admitting::Caller(None),
        ),
        source_use(environment, Admitting::Caller(Some(grant))),
    ] {
        let refusal = policy
            .admit(owners_source.location_id, &wanted)
            .expect_err("no other use is admitted");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{wanted:?}");
    }
    // A destination is not a source, whoever asks.
    let refusal = policy
        .admit(
            owners_destination.location_id,
            &source_use(environment, Admitting::OwnerDecision),
        )
        .expect_err("a destination does not admit a source's read");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
}

/// The four public keys of one device, which differ from every other device's by `seed`.
fn device_keys(seed: u8) -> kr_protocol::pairing::DevicePublicKeys {
    kr_protocol::pairing::DevicePublicKeys {
        transport: kr_protocol::scalars::EndpointKey::from_bytes([seed; 32]),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes(
            [seed.wrapping_add(1); 32],
        ),
        stored_envelope: kr_protocol::scalars::StoredEnvelopeKey::from_bytes(
            [seed.wrapping_add(2); 32],
        ),
        notification_preview: kr_protocol::scalars::NotificationPreviewKey::from_bytes(
            [seed.wrapping_add(3); 32],
        ),
    }
}

#[test]
fn a_location_for_a_grant_is_confirmed_for_the_device_that_holds_it_and_admits_that_grants_caller()
{
    // The owner's confirmation of a device's location names the four public keys of the device
    // that holds the grant, as the daemon's records have them. The location then admits a caller
    // bounded by that grant and nobody else, and the owner's own location is as it was.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let grant = GrantId::new(Uuid::from_bytes([0x64; 16]));
    let other = GrantId::new(Uuid::from_bytes([0x65; 16]));
    let keys = device_keys(0x70);
    owner.knows_device(grant, keys);
    owner.knows_device(other, device_keys(0x80));
    let root = fixture.work().join("devices");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(environment, &root, LocationPurpose::Source, Some(grant));
    let request = challenge_for(fixture.service(), &owner, &params, 12);
    assert_eq!(
        request.destination_keys.0,
        Some(keys),
        "the challenge names the device that holds the grant, by all four keys"
    );
    // The control: the owner's own location names no device.
    let own = authorise_params(environment, &root, LocationPurpose::Source, None);
    assert_eq!(
        challenge_for(fixture.service(), &owner, &own, 14)
            .destination_keys
            .0,
        None,
        "an owner location is bound to no device"
    );
    let location = confirm(fixture.service(), &owner, &params, &request, 12)
        .expect("the owner's proof for the device's location authorises it");
    assert_eq!(location.grant_id.0, Some(grant));
    let policy = fixture.service().locations();
    let used_by = |admitting| LocationUse {
        purpose: LocationPurpose::Source,
        environment_id: environment,
        admitting,
    };
    policy
        .admit(
            location.location_id,
            &used_by(Admitting::Caller(Some(grant))),
        )
        .expect("the location admits the caller bounded by its grant");
    for admitting in [Admitting::Caller(None), Admitting::Caller(Some(other))] {
        let refusal = policy
            .admit(location.location_id, &used_by(admitting))
            .expect_err("and nobody else");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{admitting:?}");
    }
}

/// A caller bounded by a grant clones, makes an isolated working copy and removes it, all through
/// the locations the owner authorised for its grant, where every read it causes is bounded.
///
/// KR-REQ-23.42, the part about `project.clone` bounded by a grant: a caller bounded by a grant
/// clones from a source location into a destination location the owner authorised for that grant,
/// and the clone completes. Not shown here: a caller without the right, or a read outside a
/// caller's scope.
///
/// KR-REQ-23.43, the part about `workspace.create` and `workspace.remove` bounded by a grant: the
/// caller makes a working copy beneath a destination location the owner authorised for its grant
/// and removes it through the location it was made through. Not shown here: a caller without
/// `workspace.manage`, or a read.
#[cfg(target_os = "linux")]
#[test]
fn a_caller_bounded_by_a_grant_clones_makes_a_working_copy_and_removes_it_through_its_locations() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let grant = GrantId::new(Uuid::from_bytes([0x68; 16]));
    owner.knows_device(grant, device_keys(0x74));
    let root = fixture.work().join("granted");
    std::fs::create_dir(&root).expect("a directory");
    let project = adopt(&fixture, &root, "repo", 20);
    let source = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, Some(grant)),
        21,
    );
    let into = authorised(
        fixture.service(),
        &owner,
        &authorise_params(
            environment,
            &root,
            LocationPurpose::Destination,
            Some(grant),
        ),
        22,
    );
    attach(fixture.service(), &owner, project, source.location_id, 23)
        .expect("the owner binds the repository to the grant's source location");
    let beneath = |name: &str| DestinationRequest {
        environment_id: environment,
        parent: DestinationParent::Location {
            location_id: into.location_id,
        },
        name: name.to_owned(),
    };

    let cloning = action("project.clone", 24);
    let cloned = fixture
        .service()
        .project_clone(
            &actor(),
            &ProjectCloneParams {
                destination: beneath("cloned"),
                label: "cloned".to_owned(),
                source: CloneSource::Location {
                    location_id: source.location_id,
                    relative_path: "repo".to_owned(),
                },
            },
            kr_project::store::Performed::from(Some(&cloning)).bounded_by(grant),
        )
        .expect("the caller bounded by the grant clones through its locations");
    assert_eq!(cloned.operation.state, OperationState::Completed);
    assert!(root.join("cloned/README.md").is_file());

    let creating = action("workspace.create", 25);
    let created = fixture
        .service()
        .workspace_create(
            &actor(),
            &WorkspaceCreateParams {
                project_repository_id: project,
                label: "review".to_owned(),
                kind: WorkspaceKind::Isolated,
                isolation: Nullable(Some(IsolationMechanism::IndependentClone)),
                policy: InclusionPolicy {
                    dirty_files: InclusionChoice::Include,
                    untracked_files: InclusionChoice::Exclude,
                    submodules: InclusionChoice::Exclude,
                    binary_files: InclusionChoice::Exclude,
                    generated_artefacts: InclusionChoice::Exclude,
                },
                base_revision: Nullable(None),
                base_change_set_id: Nullable(None),
                destination: Nullable(Some(beneath("review"))),
                preview_only: false,
            },
            kr_project::store::Performed::from(Some(&creating)).bounded_by(grant),
        )
        .expect("the caller bounded by the grant makes a working copy through its locations")
        .workspace
        .0
        .expect("a workspace");
    assert!(root.join("review/README.md").is_file());

    let removing = action("workspace.remove", 26);
    let removed = fixture
        .service()
        .workspace_remove(
            &WorkspaceRemoveParams {
                workspace_id: created.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            },
            kr_project::store::Performed::from(Some(&removing)).bounded_by(grant),
        )
        .expect("and removes it through the location it was made through");
    assert!(removed.working_files_removed);
    assert!(!root.join("review").exists());
}

/// A repository's tree removed from under the source location a caller bounded by a grant reaches
/// it through, with nothing put in its place, is a source that changed: the record names an object
/// and the location holds nothing at its name.
#[cfg(target_os = "linux")]
#[test]
fn a_tree_removed_from_under_its_source_location_is_a_source_that_changed() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let grant = GrantId::new(Uuid::from_bytes([0x69; 16]));
    owner.knows_device(grant, device_keys(0x75));
    let root = fixture.work().join("shared-gone");
    std::fs::create_dir(&root).expect("a directory");
    let project = adopt(&fixture, &root, "repo", 30);
    let source = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, Some(grant)),
        31,
    );
    attach(fixture.service(), &owner, project, source.location_id, 32)
        .expect("the owner binds the repository to the grant's source location");
    let selection = WorkspaceCreateParams {
        project_repository_id: project,
        label: "selected".to_owned(),
        kind: WorkspaceKind::SharedExisting,
        isolation: Nullable(None),
        policy: support::include_everything(),
        base_revision: Nullable(None),
        base_change_set_id: Nullable(None),
        destination: Nullable(None),
        preview_only: false,
    };
    let selected = fixture
        .service()
        .workspace_create(
            &actor(),
            &selection,
            kr_project::store::Performed::from(Some(&action("workspace.create", 33)))
                .bounded_by(grant),
        )
        .expect("the caller bounded by the grant selects the repository's own tree")
        .workspace
        .0
        .expect("a workspace");
    std::fs::remove_dir_all(root.join("repo")).expect("the tree is removed");

    let refusal = fixture
        .service()
        .open_workspace_repository_for(selected.workspace_id, grant)
        .expect_err("a record whose tree is gone from under its location names nothing there");

    assert_eq!(refusal.code(), ErrorCode::SourceChanged, "{refusal}");
}

/// A caller bounded by a grant selects the repository's own tree as a working copy through the
/// source location it is bound to, and removes the selection through that location again. The
/// tree is never removed. The controls: a working copy made by naming a path is reached through no
/// location and stays the owner's, and once the source location is withdrawn the removal is
/// refused, so the grant reaches nothing the owner withdrew.
///
/// KR-REQ-23.43, the part about a grant-bounded `workspace.create` and `workspace.remove` of a
/// shared workspace: the caller selects the repository's own tree through the source location it is
/// bound to and removes the selection through it, which removes no file; the removal of a working
/// copy made through no location is refused as permission denied, and so is a removal after the
/// source location is withdrawn. Not shown here: a caller without `workspace.manage`, or a read.
#[cfg(target_os = "linux")]
#[test]
fn a_caller_bounded_by_a_grant_removes_the_shared_working_copy_it_selected_through_its_source() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let grant = GrantId::new(Uuid::from_bytes([0x69; 16]));
    owner.knows_device(grant, device_keys(0x75));
    let root = fixture.work().join("shared-granted");
    std::fs::create_dir(&root).expect("a directory");
    let project = adopt(&fixture, &root, "repo", 30);
    let source = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, Some(grant)),
        31,
    );
    attach(fixture.service(), &owner, project, source.location_id, 32)
        .expect("the owner binds the repository to the grant's source location");
    let shared = |label: &str| WorkspaceCreateParams {
        project_repository_id: project,
        label: label.to_owned(),
        kind: WorkspaceKind::SharedExisting,
        isolation: Nullable(None),
        policy: support::include_everything(),
        base_revision: Nullable(None),
        base_change_set_id: Nullable(None),
        destination: Nullable(None),
        preview_only: false,
    };
    let removal = |workspace_id| WorkspaceRemoveParams {
        workspace_id,
        retention: RetentionPolicy::RemoveRetained,
        through_location_id: Nullable(None),
    };
    let made = |label: &str, seed: u8| {
        fixture
            .service()
            .workspace_create(
                &actor(),
                &shared(label),
                kr_project::store::Performed::from(Some(&action("workspace.create", seed)))
                    .bounded_by(grant),
            )
            .expect("the caller bounded by the grant selects the repository's own tree")
            .workspace
            .0
            .expect("a workspace")
    };

    let first = made("selected", 33);
    let removed = fixture
        .service()
        .workspace_remove(
            &removal(first.workspace_id),
            kr_project::store::Performed::from(Some(&action("workspace.remove", 34)))
                .bounded_by(grant),
        )
        .expect("the selection is removed through the source location it was made through");
    assert_eq!(removed.workspace.state, WorkspaceState::Removed);
    assert!(
        !removed.working_files_removed,
        "the repository's own tree is not the removal's to take"
    );
    assert!(
        root.join("repo/README.md").is_file(),
        "and it is where it was"
    );

    // The control: the owner's working copy made by naming a path is reached through no location.
    let by_path = fixture
        .service()
        .workspace_create(
            &actor(),
            &WorkspaceCreateParams {
                kind: WorkspaceKind::Isolated,
                isolation: Nullable(Some(IsolationMechanism::IndependentClone)),
                destination: Nullable(Some(destination(environment, &root, "by-path"))),
                ..shared("by path")
            },
            Some(&action("workspace.create", 35)),
        )
        .expect("the owner makes a working copy by naming a path")
        .workspace
        .0
        .expect("a workspace");
    let refusal = fixture
        .service()
        .workspace_remove(
            &removal(by_path.workspace_id),
            kr_project::store::Performed::from(Some(&action("workspace.remove", 36)))
                .bounded_by(grant),
        )
        .expect_err("a working copy made through no location is the owner's");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert!(root.join("by-path/.git").exists(), "nothing was removed");

    // And once the source location is withdrawn the grant reaches nothing through it.
    let second = made("selected again", 37);
    support::withdraw_location(fixture.service(), source.location_id, 38);
    let refusal = fixture
        .service()
        .workspace_remove(
            &removal(second.workspace_id),
            kr_project::store::Performed::from(Some(&action("workspace.remove", 39)))
                .bounded_by(grant),
        )
        .expect_err("a withdrawn location reaches nothing");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
}

#[test]
fn a_location_confirmation_for_a_grant_names_a_device_this_host_holds_in_full() {
    // A grant no paired device holds has no keys to bind the confirmation to, so nothing is
    // issued for it. The control is the same request for a grant whose device is known.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let grant = GrantId::new(Uuid::from_bytes([0x66; 16]));
    let root = fixture.work().join("unknown");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Source,
        Some(grant),
    );
    let refusal = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &params,
            Some(&submission(AUTHORISE, 15, false)),
            Some(&owner),
        )
        .expect_err("a grant no device holds is not given a challenge");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert_eq!(owner.outstanding(), 0, "nothing was issued");
    owner.knows_device(grant, device_keys(0x71));
    challenge_for(fixture.service(), &owner, &params, 16);
    assert_eq!(
        owner.outstanding(),
        1,
        "the same request, once its device is known"
    );
}

#[test]
fn a_proof_for_a_device_whose_keys_have_changed_since_its_challenge_authorises_nothing() {
    // The challenge names the keys the device held when it was issued. A device that declares
    // others before the owner's proof is spent is not the device the owner confirmed, and the
    // proof is refused without being spent. The control: with the keys restored, the same proof
    // authorises the location.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let grant = GrantId::new(Uuid::from_bytes([0x67; 16]));
    let keys = device_keys(0x72);
    owner.knows_device(grant, keys);
    let root = fixture.work().join("changing");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Source,
        Some(grant),
    );
    let request = challenge_for(fixture.service(), &owner, &params, 17);
    owner.knows_device(grant, device_keys(0x73));
    let refusal = confirm(fixture.service(), &owner, &params, &request, 17)
        .expect_err("a proof for keys the device no longer holds");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    owner.knows_device(grant, keys);
    confirm(fixture.service(), &owner, &params, &request, 17)
        .expect("with its keys back, the same proof authorises the location");
}

#[test]
fn a_challenge_the_ledger_lets_go_is_dropped_with_its_directory() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("lapsing");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Source,
        None,
    );
    let first = challenge_for(fixture.service(), &owner, &params, 13);
    // The ledger's own deadline ends the challenge, whatever any wall clock says. The service
    // lets go of it when asked, and a sweep lets go of it when nobody asks.
    owner.let_everything_go();
    assert_eq!(
        fixture
            .service()
            .expire_challenges(&owner)
            .expect("the sweep runs"),
        1,
        "the challenge the ledger let go is dropped, with the directory it held"
    );
    let refusal = confirm(fixture.service(), &owner, &params, &first, 13)
        .expect_err("a challenge that ran out answers nothing");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    // A repeat of the request is given a fresh challenge rather than the one that ran out.
    let second = challenge_for(fixture.service(), &owner, &params, 13);
    assert_ne!(second, first);
    confirm(fixture.service(), &owner, &params, &second, 13)
        .expect("the fresh challenge's proof authorises the location");
}

#[test]
fn the_challenge_bound_refuses_before_anything_is_issued() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let bound = kr_project::policy::MAX_OUTSTANDING_CHALLENGES;
    for index in 0..bound {
        let directory = fixture.work().join(format!("held-{index}"));
        std::fs::create_dir(&directory).expect("a directory");
        let seed = u8::try_from(100 + index).expect("a seed");
        challenge_for(
            fixture.service(),
            &owner,
            &authorise_params(environment, &directory, LocationPurpose::Source, None),
            seed,
        );
    }
    let issued = owner.issued();
    let beyond = fixture.work().join("beyond");
    std::fs::create_dir(&beyond).expect("a directory");
    let refusal = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &authorise_params(environment, &beyond, LocationPurpose::Source, None),
            Some(&submission(AUTHORISE, 99, false)),
            Some(&owner),
        )
        .expect_err("the bound refuses another challenge");
    assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
    assert_eq!(
        owner.issued(),
        issued,
        "a refused challenge was never issued"
    );
    assert_eq!(owner.outstanding(), bound);
}

#[test]
fn a_repeat_during_a_confirmation_waits_for_it_and_is_given_its_answer() {
    // The action is claimed before its challenge is spent, so a repeat that arrives in between
    // finds a claim. A claim is not an answer: the daemon's retained lookup reads nothing, and the
    // repeat goes on into the service, where it waits for the submission holding the transition
    // and is then given that submission's answer.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("repeated");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Source,
        None,
    );
    let request = challenge_for(fixture.service(), &owner, &params, 15);
    let proven = ProjectLocationAuthoriseParams {
        owner_confirmation: Nullable(Some(sign(&request))),
        ..params.clone()
    };
    let submitted = submission(AUTHORISE, 15, true);
    let (entered, release) = owner.hold_next_spending();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            fixture.service().project_location_authorise(
                &actor(),
                &proven,
                Some(&submitted),
                Some(&owner),
            )
        });
        entered
            .recv()
            .expect("the first submission has claimed its action");
        assert_eq!(
            fixture
                .service()
                .retained_action(
                    &actor(),
                    submitted.action_id,
                    &submitted.method,
                    submitted.payload_digest,
                )
                .expect("the lookup reads the journal"),
            None,
            "an open claim is not an answer, so the daemon's lookup sends a repeat on"
        );
        let repeat = scope.spawn(|| {
            fixture.service().project_location_authorise(
                &actor(),
                &proven,
                Some(&submitted),
                Some(&owner),
            )
        });
        // Long enough for the repeat to reach the transition the first submission holds. Were it
        // to arrive later, it would find the recorded answer instead, which is the same answer.
        std::thread::sleep(std::time::Duration::from_millis(200));
        release
            .send(())
            .expect("the first submission spends its challenge");
        let first = first
            .join()
            .expect("the first submission runs")
            .expect("and is authorised");
        let repeat = repeat
            .join()
            .expect("the repeat runs")
            .expect("and is given the first submission's answer");
        assert_eq!(repeat, first);
    });
}

#[test]
fn a_challenge_being_answered_keeps_its_place_in_the_bound() {
    // While one proof is being verified, its challenge is not waiting any more, and it is not
    // spent either. It keeps its place, so nothing can be issued into it, and a proof that fails
    // puts it back with the bound where it was.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let bound = kr_project::policy::MAX_OUTSTANDING_CHALLENGES;
    let mut first = None;
    for index in 0..bound {
        let directory = fixture.work().join(format!("answering-{index}"));
        std::fs::create_dir(&directory).expect("a directory");
        let params = authorise_params(environment, &directory, LocationPurpose::Source, None);
        let seed = u8::try_from(100 + index).expect("a seed");
        let request = challenge_for(fixture.service(), &owner, &params, seed);
        first.get_or_insert((params, request, seed));
    }
    let (params, request, seed) = first.expect("the first challenge");
    let beyond = fixture.work().join("beyond");
    std::fs::create_dir(&beyond).expect("a directory");
    let (entered, release) = owner.hold_next_verification();
    std::thread::scope(|scope| {
        let answering = scope.spawn(|| {
            let mut forged = sign(&request);
            forged.signature = kr_protocol::scalars::Signature64::from_bytes([0; 64]);
            fixture.service().project_location_authorise(
                &actor(),
                &ProjectLocationAuthoriseParams {
                    owner_confirmation: Nullable(Some(forged)),
                    ..params.clone()
                },
                Some(&submission(AUTHORISE, seed, true)),
                Some(&owner),
            )
        });
        entered.recv().expect("the proof is being verified");
        let refusal = fixture
            .service()
            .project_location_authorise(
                &actor(),
                &authorise_params(environment, &beyond, LocationPurpose::Source, None),
                Some(&submission(AUTHORISE, 99, false)),
                Some(&owner),
            )
            .expect_err("the challenge being answered still holds its place");
        assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
        release.send(()).expect("the verification finishes");
        let refused = answering
            .join()
            .expect("the answering thread runs")
            .expect_err("a forged proof is refused");
        assert_eq!(refused.code(), ErrorCode::OwnerConfirmationRequired);
    });
    assert_eq!(owner.outstanding(), bound, "the bound is where it was");
    // The challenge that was put back is still the owner's to answer.
    confirm(fixture.service(), &owner, &params, &request, seed)
        .expect("the owner's own proof still answers it");
}

#[test]
fn a_challenge_that_lapses_after_its_proof_is_verified_leaves_the_action_answered() {
    // The action is claimed before the challenge is spent, so a spend that fails is this action's
    // answer: a repeat is told what happened rather than that there is no challenge to answer.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("lapse");
    std::fs::create_dir(&root).expect("a directory");
    let params = authorise_params(
        fixture.environment_id(),
        &root,
        LocationPurpose::Destination,
        None,
    );
    let request = challenge_for(fixture.service(), &owner, &params, 14);
    owner.lapse_after_verifying();
    let refusal = confirm(fixture.service(), &owner, &params, &request, 14)
        .expect_err("the challenge lapsed before it could be spent");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    let repeated = confirm(fixture.service(), &owner, &params, &request, 14)
        .expect_err("the repeat is given the kept answer");
    assert_eq!(repeated.code(), refusal.code());
    assert_eq!(repeated.to_string(), refusal.to_string());
    assert!(
        fixture
            .service()
            .project_location_list(&ProjectLocationListParams {
                environment_id: fixture.environment_id(),
                grant_id: Nullable(None),
            })
            .expect("the list reads")
            .locations
            .is_empty(),
        "nothing was authorised"
    );
}

#[test]
fn withdrawal_takes_a_location_out_of_every_later_admission_and_is_final() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("withdrawn");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let environment = fixture.environment_id();
    let location = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, None),
        20,
    );
    let wanted = source_use(environment, Admitting::Caller(None));
    let held = fixture
        .service()
        .locations()
        .admit(location.location_id, &wanted)
        .expect("an admission before the withdrawal");
    let withdrawn = fixture
        .service()
        .project_location_withdraw(
            &ProjectLocationWithdrawParams {
                location_id: location.location_id,
            },
            Some(&action(WITHDRAW, 21)),
        )
        .expect("the owner withdraws it");
    assert_eq!(withdrawn.location.state, LocationState::Withdrawn);
    assert!(withdrawn.location.withdrawn_at_ms.0.is_some());
    // A read admitted before the commit keeps the handle it was given.
    held.handle()
        .revalidate()
        .expect("an admitted read finishes on the handle it holds");
    // No read is admitted after it.
    let refusal = fixture
        .service()
        .locations()
        .admit(location.location_id, &wanted)
        .expect_err("nothing is admitted after a withdrawal");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    // A withdrawal is final: authorising the identifier again is refused, before and after a
    // restart.
    let again = ProjectLocationAuthoriseParams {
        location_id: Nullable(Some(location.location_id)),
        ..authorise_params(environment, &root, LocationPurpose::Source, None)
    };
    let refusal = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &again,
            Some(&submission(AUTHORISE, 22, false)),
            Some(&owner),
        )
        .expect_err("a withdrawn location is never authorised again");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    let replacement = fixture.reopen();
    let refusal = replacement
        .project_location_authorise(
            &actor(),
            &again,
            Some(&submission(AUTHORISE, 23, false)),
            Some(&owner),
        )
        .expect_err("a restart does not revive a withdrawal");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    let listed = replacement
        .project_location_list(&ProjectLocationListParams {
            environment_id: environment,
            grant_id: Nullable(None),
        })
        .expect("the list reads");
    assert_eq!(listed.locations.len(), 1);
    assert_eq!(listed.locations[0].state, LocationState::Withdrawn);
}

#[test]
fn reauthorisation_restores_a_dormant_location_in_place() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("sources");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let environment = fixture.environment_id();
    let params = authorise_params(environment, &root, LocationPurpose::Source, None);
    let location = authorised(fixture.service(), &owner, &params, 30);
    let project = adopt(&fixture, &root, "repo", 31);
    attach(fixture.service(), &owner, project, location.location_id, 32)
        .expect("the repository is bound to the location");

    // A replacement daemon holds no handle, so the location is dormant and admits nothing.
    let replacement = fixture.reopen();
    let listed = replacement
        .project_location_list(&ProjectLocationListParams {
            environment_id: environment,
            grant_id: Nullable(None),
        })
        .expect("the list reads");
    assert_eq!(listed.locations[0].state, LocationState::Dormant);
    let wanted = source_use(environment, Admitting::Caller(None));
    replacement
        .locations()
        .admit(location.location_id, &wanted)
        .expect_err("a dormant location admits nothing");

    // Authorising the identifier again restores the same row, under a fresh confirmation.
    let again = ProjectLocationAuthoriseParams {
        location_id: Nullable(Some(location.location_id)),
        ..params.clone()
    };
    let restored = authorised(&replacement, &owner, &again, 33);
    assert_eq!(restored.location_id, location.location_id);
    assert_eq!(restored.state, LocationState::Active);
    replacement
        .locations()
        .admit(location.location_id, &wanted)
        .expect("the restored location admits its reads again");
    // The binding that names it works as it did.
    let rebound = attach(&replacement, &owner, project, location.location_id, 34)
        .expect("a repository bound to the restored location is reached through it");
    assert!(matches!(rebound.outcome, LocationAttachment::Bound { .. }));

    // An active location is not authorised again, and the identifier cannot change its kind.
    let refusal = replacement
        .project_location_authorise(
            &actor(),
            &again,
            Some(&submission(AUTHORISE, 35, false)),
            Some(&owner),
        )
        .expect_err("an active location is withdrawn before anything replaces it");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    let later = fixture.reopen();
    drop(replacement);
    let refusal = later
        .project_location_authorise(
            &actor(),
            &ProjectLocationAuthoriseParams {
                purpose: LocationPurpose::Destination,
                ..again.clone()
            },
            Some(&submission(AUTHORISE, 36, false)),
            Some(&owner),
        )
        .expect_err("a source does not become a destination by being authorised again");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    let refusal = later
        .project_location_authorise(
            &actor(),
            &ProjectLocationAuthoriseParams {
                location_id: Nullable(Some(ProjectLocationId::new(Uuid::from_bytes([0x71; 16])))),
                ..params
            },
            Some(&submission(AUTHORISE, 37, false)),
            Some(&owner),
        )
        .expect_err("an identifier this environment never had is refused");
    assert_eq!(refusal.code(), ErrorCode::ResourceUnavailable);
}

#[test]
fn replaced_location_is_refused_before_and_after_restart() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("root");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let environment = fixture.environment_id();
    let params = authorise_params(environment, &root, LocationPurpose::Source, None);
    let location = authorised(fixture.service(), &owner, &params, 40);
    let original = adopt(&fixture, &root, "repo", 41);

    // The directory the owner authorised moves away, and another takes its name, holding a
    // repository of its own at the same relative name.
    std::fs::rename(&root, fixture.work().join("moved")).expect("the directory moves");
    std::fs::create_dir(&root).expect("another directory takes the name");
    let impostor = adopt(&fixture, &root, "repo", 42);

    // Before a restart the held handle still reaches the object the owner authorised, wherever
    // its name went, and never the replacement.
    attach(
        fixture.service(),
        &owner,
        original,
        location.location_id,
        43,
    )
    .expect("the authorised object is still reached through its handle");
    let refusal = attach(
        fixture.service(),
        &owner,
        impostor,
        location.location_id,
        44,
    )
    .expect_err("the replacement at the path is not beneath the held handle");
    assert_eq!(refusal.code(), ErrorCode::SourceChanged);

    // After a restart nothing is held, and nothing reaches either.
    let replacement = fixture.reopen();
    for (project, seed) in [(original, 45), (impostor, 46)] {
        let refusal = attach(&replacement, &owner, project, location.location_id, seed)
            .expect_err("a dormant location reaches nothing");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    }
    // Authorising it again opens whatever holds the path now, and the challenge is bound to that
    // object: the owner confirms the replacement or nothing.
    let again = ProjectLocationAuthoriseParams {
        location_id: Nullable(Some(location.location_id)),
        ..params
    };
    let fresh = challenge_for(&replacement, &owner, &again, 47);
    let replaced_identity = kr_transfer::AuthorisedDirectory::open_root(environment, &root)
        .expect("the replacement opens")
        .identity();
    let original_identity =
        kr_transfer::AuthorisedDirectory::open_root(environment, &fixture.work().join("moved"))
            .expect("the original opens")
            .identity();
    assert_ne!(replaced_identity, original_identity);
    confirm(&replacement, &owner, &again, &fresh, 47).expect("the owner confirms the replacement");
    attach(&replacement, &owner, impostor, location.location_id, 48)
        .expect("what the owner confirmed is what the location now reaches");
}

#[test]
fn a_repository_is_bound_to_a_source_through_the_held_handle_and_released_without_confirmation() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("team");
    std::fs::create_dir_all(root.join("nested")).expect("directories");
    let environment = fixture.environment_id();
    let location = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, None),
        50,
    );
    let project = adopt(&fixture, &root.join("nested"), "repo", 51);
    let bound = attach(fixture.service(), &owner, project, location.location_id, 52)
        .expect("the repository is bound");
    let LocationAttachment::Bound {
        project: summary,
        source,
    } = bound.outcome
    else {
        panic!("a confirmed binding is bound");
    };
    assert_eq!(summary.project_repository_id, project);
    let source = source.0.expect("the binding names its location");
    assert_eq!(source.location_id, location.location_id);
    assert_eq!(source.relative_path, "nested/repo");

    // Clearing the binding needs no confirmation, and a proof on it is refused as meaningless.
    let cleared = fixture
        .service()
        .project_location_attach(
            &actor(),
            &attach_params(project, None),
            Some(&submission(ATTACH, 53, false)),
            Some(&owner),
        )
        .expect("clearing a binding is answered at once");
    let LocationAttachment::Bound { source, .. } = cleared.outcome else {
        panic!("clearing a binding is not challenged");
    };
    assert!(source.0.is_none());
    let challenged = owner.issued();
    let refusal = fixture
        .service()
        .project_location_attach(
            &actor(),
            &ProjectLocationAttachParams {
                owner_confirmation: Nullable(Some(sign(&challenge_for(
                    fixture.service(),
                    &owner,
                    &authorise_params(environment, &root, LocationPurpose::Source, None),
                    54,
                )))),
                ..attach_params(project, None)
            },
            Some(&submission(ATTACH, 55, true)),
            Some(&owner),
        )
        .expect_err("a proof for clearing a binding is refused");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    assert_eq!(owner.issued(), challenged + 1);
}

#[test]
fn source_outside_every_location_is_refused() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let inside = fixture.work().join("inside");
    let outside = fixture.work().join("outside");
    std::fs::create_dir(&inside).expect("a directory");
    std::fs::create_dir(&outside).expect("a directory");
    let source = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &inside, LocationPurpose::Source, None),
        60,
    );
    let destination_location = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &inside, LocationPurpose::Destination, None),
        61,
    );
    let elsewhere = adopt(&fixture, &outside, "repo", 62);
    let refusal = attach(fixture.service(), &owner, elsewhere, source.location_id, 63)
        .expect_err("a repository outside the location is not reached through it");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);

    // A location that is the working tree itself names nothing beneath it.
    let itself = adopt(&fixture, &inside, "own", 64);
    let own_tree = authorised(
        fixture.service(),
        &owner,
        &authorise_params(
            environment,
            &inside.join("own"),
            LocationPurpose::Source,
            None,
        ),
        65,
    );
    let refusal = attach(fixture.service(), &owner, itself, own_tree.location_id, 66)
        .expect_err("a source is authorised over the directory a repository is in");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);

    // A destination is not a source, and an unknown location is no location.
    let refusal = attach(
        fixture.service(),
        &owner,
        itself,
        destination_location.location_id,
        67,
    )
    .expect_err("a destination does not bind a source");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    let refusal = attach(
        fixture.service(),
        &owner,
        itself,
        ProjectLocationId::new(Uuid::from_bytes([0x72; 16])),
        68,
    )
    .expect_err("an unknown location binds nothing");
    assert_eq!(refusal.code(), ErrorCode::ResourceUnavailable);
    // A repository recorded through a link beneath the location is outside it, and the link is
    // not followed to find it: a name that would fabricate containment does not resolve.
    std::os::unix::fs::symlink(&outside, inside.join("link")).expect("a link out of the location");
    ordinary_repository(&outside, "reached");
    let through_link = fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(environment, &inside.join("link"), "reached"),
                label: "reached".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 69)),
        )
        .expect("the owner's own adoption resolves the path it was given")
        .project;
    assert!(
        through_link
            .display_path
            .starts_with(&inside.display().to_string()),
        "the record's path reads as though it were inside: {}",
        through_link.display_path
    );
    let refusal = attach(
        fixture.service(),
        &owner,
        through_link.project_repository_id,
        source.location_id,
        70,
    )
    .expect_err("a link beneath the location is not descended through");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    assert!(
        refusal.to_string().contains("link"),
        "the refusal names the link: {refusal}"
    );
}

#[test]
fn a_binding_whose_location_is_withdrawn_after_its_challenge_is_refused_and_kept() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("racing");
    std::fs::create_dir(&root).expect("a directory");
    let environment = fixture.environment_id();
    let location = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Source, None),
        80,
    );
    let project = adopt(&fixture, &root, "repo", 81);
    let params = attach_params(project, Some(location.location_id));
    let first = fixture
        .service()
        .project_location_attach(
            &actor(),
            &params,
            Some(&submission(ATTACH, 82, false)),
            Some(&owner),
        )
        .expect("the challenge is issued");
    let LocationAttachment::ConfirmationRequired { request } = first.outcome else {
        panic!("a binding's first submission is answered with its challenge");
    };
    fixture
        .service()
        .project_location_withdraw(
            &ProjectLocationWithdrawParams {
                location_id: location.location_id,
            },
            Some(&action(WITHDRAW, 83)),
        )
        .expect("the owner withdraws the location meanwhile");
    let proven = ProjectLocationAttachParams {
        owner_confirmation: Nullable(Some(sign(&request))),
        ..params
    };
    let refusal = fixture
        .service()
        .project_location_attach(
            &actor(),
            &proven,
            Some(&submission(ATTACH, 82, true)),
            Some(&owner),
        )
        .expect_err("the binding is checked against the policy under its lock before it commits");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    // The challenge was spent, so the refusal is this action's answer from now on.
    let repeated = fixture
        .service()
        .project_location_attach(
            &actor(),
            &proven,
            Some(&submission(ATTACH, 82, true)),
            Some(&owner),
        )
        .expect_err("the kept refusal answers a repeat");
    assert_eq!(repeated.code(), ErrorCode::PermissionDenied);
    assert_eq!(repeated.to_string(), refusal.to_string());
}

#[test]
fn policy_actions_and_outbox_survive_retry_and_crash() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("journalled");
    std::fs::create_dir(&root).expect("a directory");
    let environment = fixture.environment_id();
    let params = authorise_params(environment, &root, LocationPurpose::Source, None);

    // A daemon that ends between the challenge and the proof leaves nothing behind: the challenge
    // and the handle go with it, and the proof answers nothing afterwards.
    let request = challenge_for(fixture.service(), &owner, &params, 90);
    let replacement = fixture.reopen();
    let refusal = confirm(&replacement, &owner, &params, &request, 90)
        .expect_err("a challenge does not outlive the process that issued it");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    assert!(
        replacement
            .project_location_list(&ProjectLocationListParams {
                environment_id: environment,
                grant_id: Nullable(None),
            })
            .expect("the list reads")
            .locations
            .is_empty()
    );
    drop(replacement);

    // A confirmed authorisation's retry is answered from its record, even after a restart.
    let location = authorised(fixture.service(), &owner, &params, 91);
    let retried = confirm(fixture.service(), &owner, &params, &request, 91)
        .expect("a retry of the confirmed action is answered from its record");
    assert_eq!(retried, location);
    let project = adopt(&fixture, &root, "repo", 92);
    let bound = attach(fixture.service(), &owner, project, location.location_id, 93)
        .expect("the repository is bound");
    let withdrawn = fixture
        .service()
        .project_location_withdraw(
            &ProjectLocationWithdrawParams {
                location_id: location.location_id,
            },
            Some(&action(WITHDRAW, 94)),
        )
        .expect("the location is withdrawn");
    let replacement = fixture.reopen();
    let after = confirm(&replacement, &owner, &params, &request, 91)
        .expect("the authorisation's receipt survives the restart");
    assert_eq!(
        after, location,
        "the receipt is the answer the action was given"
    );
    let rebound = replacement
        .project_location_attach(
            &actor(),
            &ProjectLocationAttachParams {
                owner_confirmation: Nullable(Some(sign(&request))),
                ..attach_params(project, Some(location.location_id))
            },
            Some(&submission(ATTACH, 93, true)),
            Some(&owner),
        )
        .expect("the binding's receipt survives the restart");
    assert_eq!(rebound, bound);
    let rewithdrawn = replacement
        .project_location_withdraw(
            &ProjectLocationWithdrawParams {
                location_id: location.location_id,
            },
            Some(&action(WITHDRAW, 94)),
        )
        .expect("the withdrawal's receipt survives the restart");
    assert_eq!(rewithdrawn, withdrawn);
    // The same identifier with the other submission's request is a different request.
    let conflict = replacement
        .project_location_authorise(
            &actor(),
            &params,
            Some(&submission(AUTHORISE, 91, false)),
            Some(&owner),
        )
        .expect_err("an answered action's identifier is not reused for another payload");
    assert_eq!(conflict.code(), ErrorCode::IdConflict);

    // Every transition was announced in the transaction that made it.
    let events = support::outbox(fixture.host());
    let subject = location.location_id.to_string();
    for kind in ["project.location.authorised", "project.location.withdrawn"] {
        assert_eq!(
            events
                .iter()
                .filter(|(event, about)| event == kind && about == &subject)
                .count(),
            1,
            "{kind} is announced once: {events:?}"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|(event, about)| event == "project.location.attached"
                && about == &project.to_string())
            .count(),
        1,
        "the binding is announced once: {events:?}"
    );
    // A restart announces the dormancy of what was active, and a withdrawn row stays withdrawn.
    assert!(
        !events
            .iter()
            .any(|(event, about)| event == "project.location.dormant" && about == &subject),
        "a withdrawn location is not made dormant by a restart: {events:?}"
    );
    let other = fixture.work().join("other");
    std::fs::create_dir(&other).expect("a directory");
    let active = authorised(
        &replacement,
        &owner,
        &authorise_params(environment, &other, LocationPurpose::Destination, None),
        95,
    );
    drop(replacement);
    let _third = fixture.reopen();
    let events = support::outbox(fixture.host());
    assert!(
        events
            .iter()
            .any(|(event, about)| event == "project.location.dormant"
                && about == &active.location_id.to_string()),
        "the restart announced the active location's dormancy: {events:?}"
    );
}

#[test]
fn a_cleared_binding_is_an_action_whose_failure_is_kept() {
    // Clearing a binding needs no confirmation, and it is an action like any other: what it
    // answered, a failure included, is what a repeat is answered with, and its identifier is not
    // free for another request afterwards.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("clearing");
    std::fs::create_dir(&root).expect("a directory");
    let project = adopt(&fixture, &root, "repo", 120);
    let unknown = ProjectRepositoryId::new(Uuid::from_bytes([0x73; 16]));
    let clear = |project| {
        fixture.service().project_location_attach(
            &actor(),
            &attach_params(project, None),
            Some(&action(ATTACH, 121)),
            Some(&owner),
        )
    };
    let refusal = clear(unknown).expect_err("an unknown repository has no binding to clear");
    assert_eq!(refusal.code(), ErrorCode::ResourceUnavailable);
    let repeated = clear(unknown).expect_err("the repeat is given the kept answer");
    assert_eq!(repeated.to_string(), refusal.to_string());
    let reused = fixture
        .service()
        .project_location_attach(
            &actor(),
            &attach_params(project, None),
            Some(&kr_project::store::Action {
                payload_digest: kr_protocol::scalars::Digest256::from_bytes([0x74; 32]),
                ..action(ATTACH, 121)
            }),
            Some(&owner),
        )
        .expect_err("the identifier is not free for another request");
    assert_eq!(reused.code(), ErrorCode::IdConflict);
}

#[test]
fn recovery_preserves_location_authority() {
    // An operation that recorded the location its destination was resolved through keeps that
    // record through a restart. Recovery reaches nothing through it, because the location is
    // dormant until the owner authorises it again, so it takes no filesystem effect, says why and
    // names the location; the row still names it for the owner's reconciliation.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let root = fixture.work().join("destinations");
    std::fs::create_dir(&root).expect("a directory to authorise");
    let environment = fixture.environment_id();
    let location = authorised(
        fixture.service(),
        &owner,
        &authorise_params(environment, &root, LocationPurpose::Destination, None),
        40,
    );
    let source = ordinary_repository(fixture.work(), "source");
    let submitted = action("project.clone", 41);
    let cloned = fixture
        .service()
        .project_clone(
            &actor(),
            &ProjectCloneParams {
                destination: destination(environment, &root, "cloned"),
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
            Some(&submitted),
        )
        .expect("the clone completes");
    // The state a daemon that died mid-clone through that location leaves: the row names the
    // location and the staging directory inside it, and the claim is open.
    let staging = root.join(".kr-project-through-a-location");
    support::staging_directory(&staging);
    let identity = std::fs::metadata(&staging).expect("its metadata");
    let journal = rusqlite::Connection::open(
        ProjectService::root_of(&fixture.host().environment())
            .join(kr_project::store::STORE_FILE_NAME),
    )
    .expect("the journal opens");
    journal
        .execute(
            "UPDATE operations SET state = 'staging', ended_at_ms = NULL, staged_device = NULL,
                    staged_file_id = NULL, staging_name = ?2, staging_device = ?3,
                    staging_file_id = ?4, destination_location_id = ?5
              WHERE action_id = ?1",
            rusqlite::params![
                cloned.operation.action_id.get().as_bytes().to_vec(),
                ".kr-project-through-a-location",
                std::os::unix::fs::MetadataExt::dev(&identity) as i64,
                std::os::unix::fs::MetadataExt::ino(&identity) as i64,
                location.location_id.get().as_bytes().to_vec(),
            ],
        )
        .expect("the row names its location");
    journal
        .execute(
            "UPDATE actions SET result = NULL, error_code = NULL, error_detail = NULL
              WHERE action_id = ?1",
            rusqlite::params![submitted.action_id.as_bytes().to_vec()],
        )
        .expect("the claim is open again");
    drop(journal);

    let replacement = fixture.reopen();
    let recovery = replacement.recover().expect("recovery runs");
    assert_eq!(recovery.unresolved, 1);
    assert!(
        staging.join("tree").is_dir(),
        "a dormant location reaches nothing, so nothing is removed"
    );
    let operation = replacement
        .read_operation(cloned.operation.action_id)
        .expect("the operation reads");
    assert_eq!(operation.state, OperationState::Failed);
    let detail = operation.detail.0.expect("the record says why");
    assert!(
        detail.contains(&format!("location {}", location.location_id)),
        "and names the location: {detail}"
    );
    let journal = rusqlite::Connection::open(
        ProjectService::root_of(&fixture.host().environment())
            .join(kr_project::store::STORE_FILE_NAME),
    )
    .expect("the journal opens");
    let recorded: Vec<u8> = journal
        .query_row(
            "SELECT destination_location_id FROM operations WHERE action_id = ?1",
            rusqlite::params![cloned.operation.action_id.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("the row reads");
    assert_eq!(
        recorded,
        location.location_id.get().as_bytes().to_vec(),
        "the row still names the location it recorded"
    );
}

#[test]
fn an_owner_clone_and_materialisation_succeed_through_a_location() {
    // The positive case: a location is usable, not merely safe. The owner clones a repository
    // found beneath a source location into a destination location, binds the clone to a source
    // location, makes a workspace of it through another destination location and removes it
    // again, and each step reaches its names through a handle the owner authorised.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 100);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        101,
    );
    let projects_as_source =
        owner_location(&fixture, &owner, &projects, LocationPurpose::Source, 102);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        103,
    );
    ordinary_repository(&sources.join("team"), "upstream");

    let cloned = clone_into(
        fixture.service(),
        through(environment, into, "cloned"),
        beneath(source, "team/upstream"),
        104,
    )
    .expect("the owner clones through two locations");
    assert_eq!(cloned.operation.state, OperationState::Completed);
    assert!(projects.join("cloned/src/lib.rs").is_file());
    assert_eq!(
        cloned.project.display_path,
        projects.join("cloned").display().to_string()
    );
    let journal = journal(&fixture);
    let recorded: (IdColumn, IdColumn, IdColumn) = journal
        .query_row(
            "SELECT grant_id, destination_location_id, source_location_id FROM operations
              WHERE action_id = ?1",
            rusqlite::params![bytes(cloned.operation.action_id.get())],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the operation's row reads");
    assert_eq!(
        recorded,
        (None, Some(bytes(into.get())), Some(bytes(source.get()))),
        "the row records the owner's authority and both locations"
    );
    let project = cloned.project.project_repository_id;
    let provenance: (IdColumn, TextColumn, IdColumn) = journal
        .query_row(
            "SELECT created_location_id, created_relative_path, source_location_id FROM projects
              WHERE project_repository_id = ?1",
            rusqlite::params![bytes(project.get())],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the repository's row reads");
    assert_eq!(
        provenance,
        (Some(bytes(into.get())), Some("cloned".to_owned()), None),
        "creation records where it happened and binds no source"
    );

    attach(fixture.service(), &owner, project, projects_as_source, 105)
        .expect("the clone is bound to a source location");
    let made = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "feature"),
        false,
        106,
    )
    .expect("the workspace is made through a location")
    .workspace
    .0
    .expect("a workspace, not a preview");
    assert!(workspaces.join("feature/src/lib.rs").is_file());
    let placed: (IdColumn, TextColumn) = journal
        .query_row(
            "SELECT location_id, relative_path FROM workspaces WHERE workspace_id = ?1",
            rusqlite::params![bytes(made.workspace_id.get())],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the workspace's row reads");
    assert_eq!(
        placed,
        (Some(bytes(made_in.get())), Some("feature".to_owned()))
    );

    let removed = fixture
        .service()
        .workspace_remove(
            &WorkspaceRemoveParams {
                workspace_id: made.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(None),
            },
            Some(&action("workspace.remove", 107)),
        )
        .expect("the workspace is removed through its location");
    assert!(removed.working_files_removed);
    support::assert_absent(&workspaces.join("feature"), "the removed workspace");
}

#[test]
fn withdrawal_before_admission_refuses_prepared_operation() {
    // The source location is withdrawn while the repository beneath it is being audited, after
    // that read was admitted. The resolution completes, and the transaction that would begin the
    // operation asks the policy again and refuses: no row, no staging directory, nothing cloned.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 110);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        111,
    );
    ordinary_repository(&sources, "upstream");
    let refusal = withdrawing_during(&mut fixture, "git config", source, 112, |fixture| {
        clone_into(
            fixture.service(),
            through(environment, into, "prepared"),
            beneath(source, "upstream"),
            113,
        )
    })
    .expect_err("the prepared operation does not begin");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert!(
        refusal
            .to_string()
            .contains(&format!("location {source} is not active")),
        "{refusal}"
    );
    assert!(
        names_in(&projects).is_empty(),
        "nothing was staged: {:?}",
        names_in(&projects)
    );
    fixture
        .service()
        .read_operation(ActionId::new(action("project.clone", 113).action_id))
        .expect_err("no operation was recorded");
}

#[test]
fn an_owner_operation_after_withdrawal_does_not_begin() {
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let later = fixture.work().join("later");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 120);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        121,
    );
    let then = owner_location(&fixture, &owner, &later, LocationPurpose::Destination, 122);
    ordinary_repository(&sources, "upstream");

    // At a read: the destination location goes while the clone runs, after that invocation's
    // admission. The next invocation is refused, and the staging directory the operation made
    // there is kept and named with the reason rather than removed through a location that no
    // longer admits it.
    let refusal = withdrawing_during(&mut fixture, "git clone", into, 123, |fixture| {
        clone_into(
            fixture.service(),
            through(environment, into, "interrupted"),
            beneath(source, "upstream"),
            124,
        )
    })
    .expect_err("the read after the withdrawal is refused");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
    let operation = fixture
        .service()
        .read_operation(ActionId::new(action("project.clone", 124).action_id))
        .expect("the operation reads");
    assert_eq!(operation.state, OperationState::Failed);
    let kept = names_in(&projects);
    assert_eq!(kept.len(), 1, "the staging directory is kept: {kept:?}");
    let detail = operation.detail.0.expect("the record says why");
    assert!(
        detail.contains(&projects.join(&kept[0]).display().to_string()),
        "{detail}"
    );
    assert!(
        detail.contains(&format!("location {into} is not active")),
        "{detail}"
    );

    // At the resolution: an operation through the withdrawn location is refused before anything.
    let refusal = clone_into(
        fixture.service(),
        through(environment, into, "after"),
        beneath(source, "upstream"),
        125,
    )
    .expect_err("a withdrawn location resolves nothing");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert_eq!(names_in(&projects), kept);

    // And through a location that is still active, the same operation completes.
    clone_into(
        fixture.service(),
        through(environment, then, "after"),
        beneath(source, "upstream"),
        126,
    )
    .expect("an active location still reaches");
}

#[test]
fn withdrawal_survives_a_restart_and_owner_cleanup_works() {
    // A workspace and an operation are left behind by locations the owner withdrew. The withdrawal
    // outlives a restart, and nothing is reached through a withdrawn location or by a recorded
    // path. The owner authorises new locations over the same directories and names them: the
    // workspace is removed through one, its tree's recorded identity still proving it is the one
    // this host made, and so is the staging directory it recorded; the operation's staging
    // directory goes through the other, and its outcome stays. A caller bounded by a grant that
    // names a location is refused, so a withdrawal stays withdrawn for every device.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 60);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        61,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        62,
    );
    let project = adopt(&fixture, &sources, "repo", 63);
    attach(fixture.service(), &owner, project, source, 64).expect("the repository is bound");
    ordinary_repository(&sources, "upstream");
    let made = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "feature"),
        false,
        65,
    )
    .expect("the workspace is made through a location")
    .workspace
    .0
    .expect("a workspace, not a preview");
    // The workspace recorded a staging directory its materialisation could not take away.
    let leftover = workspaces.join(".kr-project-leftover");
    support::staging_directory(&leftover);
    let identity = std::fs::metadata(&leftover).expect("its metadata");
    journal(&fixture)
        .execute(
            "UPDATE workspaces SET staging_name = ?2, staging_device = ?3, staging_file_id = ?4
              WHERE workspace_id = ?1",
            rusqlite::params![
                bytes(made.workspace_id.get()),
                ".kr-project-leftover",
                std::os::unix::fs::MetadataExt::dev(&identity) as i64,
                std::os::unix::fs::MetadataExt::ino(&identity) as i64,
            ],
        )
        .expect("the staging directory is recorded with its identity");
    // An operation whose destination goes while its clone runs keeps its staging directory.
    withdrawing_during(&mut fixture, "git clone", into, 66, |fixture| {
        clone_into(
            fixture.service(),
            through(environment, into, "interrupted"),
            beneath(source, "upstream"),
            67,
        )
    })
    .expect_err("the operation stops at the withdrawal");
    let kept = names_in(&projects);
    assert_eq!(kept.len(), 1, "the staging directory is kept: {kept:?}");
    withdraw(fixture.service(), made_in, 68);

    // Neither withdrawn location reaches anything, before a restart or after one.
    let remove = |through: Option<ProjectLocationId>| WorkspaceRemoveParams {
        workspace_id: made.workspace_id,
        retention: RetentionPolicy::RemoveRetained,
        through_location_id: Nullable(through),
    };
    let refusal = fixture
        .service()
        .workspace_remove(&remove(None), Some(&action("workspace.remove", 69)))
        .expect_err("the withdrawn location reaches nothing");
    assert!(
        refusal
            .to_string()
            .contains(&format!("location {made_in} is not active")),
        "{refusal}"
    );
    let replacement = fixture.reopen();
    replacement.recover().expect("recovery runs");
    let listed = replacement
        .project_location_list(&ProjectLocationListParams {
            environment_id: environment,
            grant_id: Nullable(None),
        })
        .expect("the locations list");
    for (location, state) in [
        (made_in, LocationState::Withdrawn),
        (into, LocationState::Withdrawn),
        (source, LocationState::Dormant),
    ] {
        let row = listed
            .locations
            .iter()
            .find(|row| row.location_id == location)
            .expect("the location is listed");
        assert_eq!(row.state, state, "{location}");
    }
    replacement
        .workspace_remove(&remove(None), Some(&action("workspace.remove", 70)))
        .expect_err("still withdrawn after the restart");
    assert!(workspaces.join("feature/src/lib.rs").is_file());
    assert!(leftover.join("tree").is_dir());

    // The owner authorises the two directories again, as new locations.
    let again_workspaces = support::authorise_location(
        &replacement,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        71,
    );
    let again_projects = support::authorise_location(
        &replacement,
        &owner,
        &projects,
        LocationPurpose::Destination,
        72,
    );
    // A caller bounded by a grant names no location, whatever it is.
    let grant = GrantId::new(Uuid::from_bytes([0x51; 16]));
    let bounded = action("workspace.remove", 73);
    let refusal = replacement
        .workspace_remove(
            &remove(Some(again_workspaces)),
            kr_project::store::Performed::from(Some(&bounded)).bounded_by(grant),
        )
        .expect_err("only the owner names a location");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert!(
        refusal.to_string().contains("bounded by grant"),
        "{refusal}"
    );
    // A location that does not contain the tree reaches nothing, and neither does a withdrawn one.
    for (location, seed, why) in [
        (again_projects, 74, "is not beneath the location"),
        (made_in, 75, "is not active"),
    ] {
        let refusal = replacement
            .workspace_remove(
                &remove(Some(location)),
                Some(&action("workspace.remove", seed)),
            )
            .expect_err("nothing is reached through it");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
        assert!(refusal.to_string().contains(why), "{refusal}");
    }
    assert!(workspaces.join("feature/src/lib.rs").is_file());

    // Named by the owner, the new location reaches the workspace and its staging directory.
    let removed = replacement
        .workspace_remove(
            &remove(Some(again_workspaces)),
            Some(&action("workspace.remove", 76)),
        )
        .expect("the workspace is removed through the location the owner named");
    assert!(removed.working_files_removed);
    assert!(
        removed
            .workspace
            .detail
            .0
            .as_deref()
            .is_none_or(|detail| !detail.contains(".kr-project-leftover")),
        "the staging directory is no longer named: {:?}",
        removed.workspace.detail
    );
    support::assert_absent(&workspaces.join("feature"), "the removed workspace");
    support::assert_absent(&leftover, "the workspace's staging directory");

    // And the operation's staging directory goes through the other; its outcome stays.
    let operation = ActionId::new(action("project.clone", 67).action_id);
    let reconcile = |through: ProjectLocationId| ProjectOperationCancelParams {
        operation_action_id: operation,
        through_location_id: Nullable(Some(through)),
    };
    let refusal = replacement
        .project_operation_cancel(
            &actor(),
            &reconcile(again_workspaces),
            kr_project::store::Performed::default(),
        )
        .expect_err("that location does not contain the staging directory");
    assert!(
        refusal.to_string().contains("is not beneath the location"),
        "{refusal}"
    );
    let refusal = replacement
        .project_operation_cancel(
            &actor(),
            &reconcile(again_projects),
            kr_project::store::Performed::from(Some(&action("project.operation.cancel", 77)))
                .bounded_by(grant),
        )
        .expect_err("only the owner names a location");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert_eq!(names_in(&projects), kept);
    let reconciled = replacement
        .project_operation_cancel(
            &actor(),
            &reconcile(again_projects),
            kr_project::store::Performed::default(),
        )
        .expect("the owner reconciles the operation through the location");
    assert_eq!(reconciled.operation.state, OperationState::Failed);
    assert!(
        reconciled.operation.retained_staging_paths.is_empty(),
        "{:?}",
        reconciled.operation.retained_staging_paths
    );
    assert_eq!(reconciled.operation.removed_staging_paths.len(), 1);
    assert!(names_in(&projects).is_empty(), "{:?}", names_in(&projects));
}

/// A repository registered on a filesystem that is numbered differently since, as a container's
/// root filesystem is when the container starts again, is still the repository that was
/// registered when its source is bound: the record takes the number the working tree has now, in
/// the transaction that writes the binding. A working tree that is another object is refused under
/// any number.
///
/// KR-REQ-14.06, the part about identity being the filesystem object: a repository whose recorded
/// device number is stale is still the registered one when its source is bound, and the record
/// takes the number the filesystem has now; a working tree that is another object is refused as a
/// source that changed. Not shown here: a rename, or a worktree.
#[cfg(unix)]
#[test]
fn a_repository_recorded_under_another_device_number_is_bound_to_the_source_that_reaches_it() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let sources = fixture.work().join("sources");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 140);
    let project = adopt(&fixture, &sources, "repo", 141);
    let work_tree_device = || -> i64 {
        journal(&fixture)
            .query_row("SELECT work_tree_device FROM projects", [], |row| {
                row.get(0)
            })
            .expect("the repository's record reads")
    };
    let number = work_tree_device();

    journal(&fixture)
        .execute_batch("UPDATE projects SET work_tree_device = work_tree_device + 1;")
        .expect("the record is rewritten");
    attach(fixture.service(), &owner, project, source, 142)
        .expect("the working tree is the registered one under its new number");
    assert_eq!(
        work_tree_device(),
        number,
        "the record takes the number the filesystem has now"
    );

    journal(&fixture)
        .execute_batch(
            "UPDATE projects SET work_tree_device = work_tree_device + 1,
                                 work_tree_file_id = work_tree_file_id + 1;",
        )
        .expect("the record is rewritten");
    let refusal = attach(fixture.service(), &owner, project, source, 143)
        .expect_err("another working tree is not the registered one");
    assert_eq!(refusal.code(), ErrorCode::SourceChanged);
}

/// A repository registered on a filesystem that is numbered differently since, and bound to a
/// source location, is still the registered one when it is cloned by registration and when a
/// workspace is made of it through a location: each takes the numbers the repository has now into
/// the record.
#[cfg(unix)]
#[test]
fn a_bound_repository_recorded_under_other_device_numbers_is_cloned_from_and_worked_in() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 160);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        161,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        162,
    );
    let project = adopt(&fixture, &sources, "repo", 163);
    attach(fixture.service(), &owner, project, source, 164).expect("the repository is bound");
    let devices = || -> (i64, i64) {
        journal(&fixture)
            .query_row(
                "SELECT git_dir_device, work_tree_device FROM projects
                  WHERE project_repository_id = ?1",
                rusqlite::params![bytes(project.get())],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the repository's record reads")
    };
    let numbers = devices();
    let renumber = || {
        journal(&fixture)
            .execute_batch(
                "UPDATE projects SET git_dir_device = git_dir_device + 1,
                                     work_tree_device = work_tree_device + 2;",
            )
            .expect("the record is rewritten");
    };

    renumber();
    clone_into(
        fixture.service(),
        through(environment, into, "copy"),
        CloneSource::Registered {
            project_repository_id: project,
        },
        165,
    )
    .expect("the repository is the registered one under its new numbers");
    assert_eq!(devices(), numbers, "cloning by registration takes them in");

    renumber();
    workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        false,
        166,
    )
    .expect("a workspace of the registered repository is made through a location");
    assert_eq!(devices(), numbers, "so does making a workspace of it");
}

/// A directory that is not the repository a source location is bound to is not read through it: a
/// clone by registration and a workspace made through a location are each refused, and no Git
/// invocation starts in that directory.
///
/// KR-REQ-14.06, the part about identity being the recorded object and not the path: when the
/// record names another directory than the one at the bound path, a clone by registration and a
/// workspace made through a location are each refused as a source that changed and no Git
/// invocation starts there. Not shown here: a rename, or a worktree.
#[cfg(unix)]
#[test]
fn a_directory_that_is_not_the_bound_repository_is_not_read_through_its_source() {
    let mut fixture = Fixture::create();
    let started = support::watching_git(&mut fixture);
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 170);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        171,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        172,
    );
    let project = adopt(&fixture, &sources, "repo", 173);
    attach(fixture.service(), &owner, project, source, 174).expect("the repository is bound");
    let named = std::fs::canonicalize(&sources)
        .expect("the directory resolves")
        .join("repo");

    // The repository the record names is read where it is.
    let _ = support::git_started_in(&started, &named);
    workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "control"),
        true,
        175,
    )
    .expect("the bound repository is the registered one");
    assert!(
        support::git_started_in(&started, &named),
        "Git is started in the bound repository"
    );

    // The record names another directory than the one at the bound path.
    journal(&fixture)
        .execute(
            "UPDATE projects SET work_tree_file_id = work_tree_file_id + 1
              WHERE project_repository_id = ?1",
            rusqlite::params![bytes(project.get())],
        )
        .expect("the record is rewritten");
    let cloned = clone_into(
        fixture.service(),
        through(environment, into, "copy"),
        CloneSource::Registered {
            project_repository_id: project,
        },
        176,
    )
    .expect_err("another directory is not the registered repository");
    assert_eq!(cloned.code(), ErrorCode::SourceChanged);
    let worked = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        true,
        177,
    )
    .expect_err("another directory is not the repository a workspace is made of");
    assert_eq!(worked.code(), ErrorCode::SourceChanged);
    assert!(
        !support::git_started_in(&started, &named),
        "no Git invocation started in the directory the record does not name"
    );
}

/// A repository whose Git directory is not the one a source location's record names is refused
/// before its configuration is read, whatever the tree around it is: nothing of it is audited.
///
/// KR-REQ-14.06, the part about identity being the object and not its contents: a bound repository
/// whose Git directory was replaced by a copy with the same contents is refused as a source that
/// changed, and the configuration of what took the directory's place is not read. Not shown here: a
/// rename, or a worktree.
#[cfg(unix)]
#[test]
fn a_bound_repository_whose_git_directory_was_replaced_is_refused_before_it_is_audited() {
    let mut fixture = Fixture::create();
    let started = support::watching_git(&mut fixture);
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 180);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        181,
    );
    let project = adopt(&fixture, &sources, "repo", 182);
    attach(fixture.service(), &owner, project, source, 183).expect("the repository is bound");
    let named = std::fs::canonicalize(&sources)
        .expect("the directory resolves")
        .join("repo");

    // The bound repository's configuration is audited when it is read.
    workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "control"),
        true,
        184,
    )
    .expect("the bound repository is the registered one");
    assert!(
        support::git_ran_in(&started, &named, "git config"),
        "the configuration of the bound repository is read"
    );

    // Its Git directory is replaced by a copy, which is another object with the same contents.
    support::replace_by_a_copy(&sources.join("repo/.git"));
    let refusal = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "copy"),
        true,
        185,
    )
    .expect_err("another Git directory is not the repository's");
    assert_eq!(refusal.code(), ErrorCode::SourceChanged);
    assert!(
        !support::git_ran_in(&started, &named, "git config"),
        "the configuration of the repository that took the Git directory's place was not read"
    );
}

/// An independent clone made through a location is held to its own Git directory, which was
/// recorded when it was made: a directory that took the place of its `.git` is another
/// repository, and no Git invocation starts in the clone.
#[cfg(unix)]
#[test]
fn a_clone_made_through_a_location_whose_git_directory_was_replaced_is_not_read() {
    let mut fixture = Fixture::create();
    let started = support::watching_git(&mut fixture);
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 190);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        191,
    );
    let project = adopt(&fixture, &sources, "repo", 192);
    attach(fixture.service(), &owner, project, source, 193).expect("the repository is bound");
    let made = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "feature"),
        false,
        194,
    )
    .expect("the workspace is made through a location")
    .workspace
    .0
    .expect("a workspace, not a preview");
    let named = std::fs::canonicalize(&workspaces)
        .expect("the directory resolves")
        .join("feature");
    let measured = |seed: u8| {
        fixture
            .service()
            .workspace_remove(
                &WorkspaceRemoveParams {
                    workspace_id: made.workspace_id,
                    retention: RetentionPolicy::KeepEverything,
                    through_location_id: Nullable(Some(made_in)),
                },
                Some(&action("workspace.remove", seed)),
            )
            .expect("the removal is answered")
            .retained
    };
    std::fs::write(
        workspaces.join("feature/mine.txt"),
        b"this workspace's own work\n",
    )
    .expect("work in the clone");
    let _ = support::git_started_in(&started, &named);
    let held = measured(195);
    assert!(
        held.iter()
            .any(|item| item.detail.contains("hold uncommitted work")),
        "the work in the clone is counted: {held:?}"
    );
    assert!(
        support::git_started_in(&started, &named),
        "Git is started in the clone"
    );

    support::replace_by_a_copy(&workspaces.join("feature/.git"));
    let held = measured(196);
    assert!(
        held.iter().any(|item| item
            .detail
            .contains("could not read what this workspace holds")),
        "the host says it could not inspect the clone: {held:?}"
    );
    assert!(
        !support::git_started_in(&started, &named),
        "no Git invocation started in a clone whose repository is not the recorded one"
    );
}

/// The owner removes a workspace through its location, and the staging directory its row recorded,
/// when the filesystem is numbered differently since the row was written: each is still the object
/// the row recorded. A tree that is another object is not removed under any number, and the
/// staging directory, which a removal takes first, is the recorded one under its other number.
#[cfg(unix)]
#[test]
fn owner_cleanup_finds_what_the_journal_recorded_under_another_device_number() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 150);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        151,
    );
    let project = adopt(&fixture, &sources, "repo", 152);
    attach(fixture.service(), &owner, project, source, 153).expect("the repository is bound");
    let made = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "feature"),
        false,
        154,
    )
    .expect("the workspace is made through a location")
    .workspace
    .0
    .expect("a workspace, not a preview");
    // The workspace recorded a staging directory its materialisation could not take away.
    let leftover = workspaces.join(".kr-project-leftover");
    support::staging_directory(&leftover);
    let identity = std::fs::metadata(&leftover).expect("its metadata");
    let rewrite = |statement: &str, name: Option<&str>, device: i64, file_id: i64| {
        journal(&fixture)
            .execute(
                statement,
                rusqlite::params![bytes(made.workspace_id.get()), name, device, file_id],
            )
            .expect("the record is rewritten");
    };
    // What the row recorded was recorded under another number than the filesystem has now.
    rewrite(
        "UPDATE workspaces SET staging_name = ?2, staging_device = ?3, staging_file_id = ?4,
                              tree_device = tree_device + 1
          WHERE workspace_id = ?1",
        Some(".kr-project-leftover"),
        std::os::unix::fs::MetadataExt::dev(&identity) as i64 + 1,
        std::os::unix::fs::MetadataExt::ino(&identity) as i64,
    );
    let remove = |seed: u8| {
        fixture.service().workspace_remove(
            &WorkspaceRemoveParams {
                workspace_id: made.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(Some(made_in)),
            },
            Some(&action("workspace.remove", seed)),
        )
    };

    // Another directory is not removed because its number moved as well as the recorded one's.
    journal(&fixture)
        .execute(
            "UPDATE workspaces SET tree_file_id = tree_file_id + 1 WHERE workspace_id = ?1",
            rusqlite::params![bytes(made.workspace_id.get())],
        )
        .expect("the record is rewritten");
    let refusal = remove(155).expect_err("another directory is not the recorded tree");
    assert_eq!(refusal.code(), ErrorCode::SourceChanged);
    assert!(workspaces.join("feature/src/lib.rs").is_file());
    // The staging directory is taken away before the tree is looked at, so this call took it,
    // recorded under another number as it was.
    support::assert_absent(&leftover, "the workspace's staging directory");

    journal(&fixture)
        .execute(
            "UPDATE workspaces SET tree_file_id = tree_file_id - 1 WHERE workspace_id = ?1",
            rusqlite::params![bytes(made.workspace_id.get())],
        )
        .expect("the record is rewritten");
    let removed = remove(156).expect("the tree and its staging directory are the recorded ones");
    assert!(removed.working_files_removed);
    support::assert_absent(&workspaces.join("feature"), "the removed workspace");
}

/// What a workspace made through a location holds is read from the directory its record names and
/// from no other: a directory that is not the recorded tree is not counted as the workspace's, and
/// no Git invocation starts in it.
#[cfg(unix)]
#[test]
fn a_directory_that_is_not_the_recorded_tree_is_not_read_through_its_location() {
    let mut fixture = Fixture::create();
    let started = support::watching_git(&mut fixture);
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 160);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        161,
    );
    let project = adopt(&fixture, &sources, "repo", 162);
    attach(fixture.service(), &owner, project, source, 163).expect("the repository is bound");
    let made = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "feature"),
        false,
        164,
    )
    .expect("the workspace is made through a location")
    .workspace
    .0
    .expect("a workspace, not a preview");
    let named = std::fs::canonicalize(&workspaces)
        .expect("the directory resolves")
        .join("feature");
    let measured = |seed: u8| {
        fixture
            .service()
            .workspace_remove(
                &WorkspaceRemoveParams {
                    workspace_id: made.workspace_id,
                    retention: RetentionPolicy::KeepEverything,
                    through_location_id: Nullable(Some(made_in)),
                },
                Some(&action("workspace.remove", seed)),
            )
            .expect("the removal is answered")
            .retained
    };

    // The tree the record names holds uncommitted work, so the removal that keeps everything keeps
    // it, and it is read where it is.
    std::fs::write(
        workspaces.join("feature/mine.txt"),
        b"this workspace's own work\n",
    )
    .expect("work in the tree");
    let _ = support::git_started_in(&started, &named);
    let held = measured(165);
    assert!(
        held.iter()
            .any(|item| item.detail.contains("hold uncommitted work")),
        "the work in the recorded tree is counted: {held:?}"
    );
    assert!(
        support::git_started_in(&started, &named),
        "Git is started in the recorded tree"
    );

    // The record names another directory than the one at the tree's path.
    journal(&fixture)
        .execute(
            "UPDATE workspaces SET tree_file_id = tree_file_id + 1 WHERE workspace_id = ?1",
            rusqlite::params![bytes(made.workspace_id.get())],
        )
        .expect("the record is rewritten");
    let held = measured(166);
    assert!(
        held.iter().any(|item| item
            .detail
            .contains("could not read what this workspace holds")),
        "the host says it could not inspect the tree: {held:?}"
    );
    assert!(
        !support::git_started_in(&started, &named),
        "no Git invocation started in the directory the record does not name"
    );
    assert!(
        workspaces.join("feature/mine.txt").is_file(),
        "nothing was removed"
    );
}

/// The owner's cleanup of a workspace through its location does not remove the staging directory
/// its row recorded when another filesystem has taken the place of the location and gives a
/// directory at that name the numbers the recorded one had: what the other filesystem holds there
/// is left as it is.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "needs a mount namespace this account may create (`unshare -r -m`), which Ubuntu 24.04 and later deny an unprivileged account by default; the rust job of .github/workflows/core-ci.yml lifts that restriction on its runner and runs it with --ignored"
)]
fn owner_cleanup_does_not_remove_a_staging_directory_on_another_filesystem() {
    volumes::with_volumes(
        "owner_cleanup_does_not_remove_a_staging_directory_on_another_filesystem",
        || {
            use std::os::unix::fs::MetadataExt as _;

            let fixture = Fixture::create();
            let owner = TestOwner::default();
            let environment = fixture.environment_id();
            let sources = fixture.work().join("sources");
            let workspaces = fixture.work().join("workspaces");
            let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 170);
            let made_in = owner_location(
                &fixture,
                &owner,
                &workspaces,
                LocationPurpose::Destination,
                171,
            );
            let project = adopt(&fixture, &sources, "repo", 172);
            attach(fixture.service(), &owner, project, source, 173)
                .expect("the repository is bound");
            let made = workspace_through(
                fixture.service(),
                project,
                through(environment, made_in, "feature"),
                false,
                174,
            )
            .expect("the workspace is made through a location")
            .workspace
            .0
            .expect("a workspace, not a preview");

            // The workspace recorded a staging directory its materialisation could not take away,
            // with the filesystem it is on.
            let leftover = workspaces.join(".kr-project-leftover");
            support::staging_directory(&leftover);
            let recorded = AuthorisedDirectory::open_root(environment, &leftover)
                .expect("opens the directory")
                .recorded()
                .expect("reads its identity");
            journal(&fixture)
                .execute(
                    "UPDATE workspaces SET staging_name = ?2, staging_device = ?3,
                                           staging_file_id = ?4, staging_fs = ?5
                      WHERE workspace_id = ?1",
                    rusqlite::params![
                        bytes(made.workspace_id.get()),
                        ".kr-project-leftover",
                        recorded.object.device as i64,
                        recorded.object.file_id as i64,
                        recorded.filesystem,
                    ],
                )
                .expect("the record is rewritten");

            // Another filesystem takes the place of the location, with a directory of its own at
            // that name, and the row carries the numbers that directory has.
            let scratch = tempfile::tempdir().expect("a directory on the host's own filesystem");
            let volume = volumes::Volume::attach(&workspaces, scratch.path(), "other")
                .unwrap_or_else(|why| volumes::not_attachable(why));
            support::staging_directory(&leftover);
            std::fs::write(leftover.join("theirs.txt"), b"not this host's\n").expect("their file");
            let found =
                std::fs::metadata(&leftover).expect("the directory on the other filesystem");
            journal(&fixture)
                .execute(
                    "UPDATE workspaces SET staging_device = ?2, staging_file_id = ?3
                      WHERE workspace_id = ?1",
                    rusqlite::params![
                        bytes(made.workspace_id.get()),
                        found.dev() as i64,
                        found.ino() as i64,
                    ],
                )
                .expect("the record is rewritten");

            // A replacement service is told by the owner that the location is the directory at
            // that path, which is now the other filesystem's.
            let replacement = fixture.reopen();
            let again = support::authorise_location(
                &replacement,
                &owner,
                &workspaces,
                LocationPurpose::Destination,
                176,
            );
            let removed = replacement.workspace_remove(
                &WorkspaceRemoveParams {
                    workspace_id: made.workspace_id,
                    retention: RetentionPolicy::RemoveRetained,
                    through_location_id: Nullable(Some(again)),
                },
                Some(&action("workspace.remove", 175)),
            );
            removed.expect("the removal runs, and keeps what it cannot show is its own");
            let kept: (Option<String>, Option<String>) = journal(&fixture)
                .query_row(
                    "SELECT staging_name, staging_detail FROM workspaces WHERE workspace_id = ?1",
                    rusqlite::params![bytes(made.workspace_id.get())],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("reads the record");
            assert!(
                kept.0.is_some() && kept.1.is_some(),
                "the staging directory is kept, with the reason it was: {kept:?}"
            );
            assert!(
                leftover.join("theirs.txt").is_file(),
                "what the other filesystem holds is as it was"
            );
            volume.detach();
        },
    );
}

/// A workspace made through a location, whose row names a staging directory its materialisation
/// could not take away, recorded as a store written before filesystems were recorded holds it: by
/// its numbers, with no filesystem. A directory inside it that a removal cannot empty while it is
/// shut is there too.
#[cfg(unix)]
struct LeftBehind {
    workspace_id: WorkspaceId,
    location: ProjectLocationId,
    staging: std::path::PathBuf,
    shut: std::path::PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    fixture: Fixture,
}

#[cfg(unix)]
impl LeftBehind {
    fn made() -> Self {
        let fixture = Fixture::create();
        let owner = TestOwner::default();
        let environment = fixture.environment_id();
        let sources = fixture.work().join("sources");
        let workspaces = fixture.work().join("workspaces");
        let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 180);
        let location = owner_location(
            &fixture,
            &owner,
            &workspaces,
            LocationPurpose::Destination,
            181,
        );
        let project = adopt(&fixture, &sources, "repo", 182);
        attach(fixture.service(), &owner, project, source, 183).expect("the repository is bound");
        let made = workspace_through(
            fixture.service(),
            project,
            through(environment, location, "feature"),
            false,
            184,
        )
        .expect("the workspace is made through a location")
        .workspace
        .0
        .expect("a workspace, not a preview");
        let staging = workspaces.join(".kr-project-leftover");
        support::staging_directory(&staging);
        let shut = staging.join("tree/inner");
        std::fs::create_dir(&shut).expect("a directory inside it");
        std::fs::write(shut.join("entry"), b"what a removal takes away\n").expect("a file in it");
        let recorded = AuthorisedDirectory::open_root(environment, &staging)
            .expect("opens the directory")
            .recorded()
            .expect("reads its identity");
        journal(&fixture)
            .execute(
                "UPDATE workspaces SET staging_name = ?2, staging_device = ?3,
                                       staging_file_id = ?4, staging_fs = NULL
                  WHERE workspace_id = ?1",
                rusqlite::params![
                    bytes(made.workspace_id.get()),
                    ".kr-project-leftover",
                    recorded.object.device as i64,
                    recorded.object.file_id as i64,
                ],
            )
            .expect("the record is rewritten");
        Self {
            fixture,
            workspace_id: made.workspace_id,
            location,
            staging,
            shut,
        }
    }

    /// Removes the workspace through its location.
    fn remove(&self, seed: u8) -> Result<(), kr_project::ProjectError> {
        self.fixture
            .service()
            .workspace_remove(
                &WorkspaceRemoveParams {
                    workspace_id: self.workspace_id,
                    retention: RetentionPolicy::RemoveRetained,
                    through_location_id: Nullable(Some(self.location)),
                },
                Some(&action("workspace.remove", seed)),
            )
            .map(|_| ())
    }

    /// Returns the filesystem the row records for the staging directory, and the reason it was kept.
    fn staging_record(&self) -> (Option<Vec<u8>>, Option<String>) {
        journal(&self.fixture)
            .query_row(
                "SELECT staging_fs, staging_detail FROM workspaces WHERE workspace_id = ?1",
                rusqlite::params![bytes(self.workspace_id.get())],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("reads the record")
    }
}

/// Whether this process is stopped from emptying a directory by its mode, which a process that
/// removes entries whatever the mode says is not.
#[cfg(unix)]
fn modes_bind(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let binds = std::fs::metadata(path).is_ok_and(|metadata| metadata.uid() != 0);
    if !binds {
        println!("not exercised: this process removes entries whatever a directory's mode says");
    }
    binds
}

#[cfg(unix)]
fn forbid_removals_in(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500))
        .expect("its entries cannot be removed");
}

#[cfg(unix)]
fn allow_removals_in(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .expect("the directory is writable again");
}

/// A removal of a workspace's staging directory that stops part way leaves its row naming the
/// filesystem the directory was found on, whatever the row held before, so a repeat cannot take
/// another filesystem's directory at that name for it.
#[cfg(unix)]
#[test]
fn a_workspace_staging_removal_that_stops_leaves_the_row_naming_the_filesystem_it_was_found_on() {
    let left = LeftBehind::made();
    if !modes_bind(&left.shut) {
        return;
    }
    assert_eq!(
        left.staging_record().0,
        None,
        "the row starts as a legacy one"
    );

    forbid_removals_in(&left.shut);
    let removed = left.remove(185);
    allow_removals_in(&left.shut);
    removed.expect("the workspace is removed, and its staging directory kept with the reason");
    let (filesystem, detail) = left.staging_record();
    assert_eq!(
        filesystem.as_ref().map(Vec::len),
        Some(kr_transfer::FilesystemId::LEN),
        "the row took the filesystem the directory was found on before anything was removed"
    );
    assert!(detail.is_some(), "the directory is kept, with the reason");
    assert!(
        left.shut.join("entry").is_file(),
        "the removal started and stopped inside the directory"
    );
}

/// A workspace's staging directory is not removed when its row cannot be given the filesystem the
/// directory was found on, whether the write fails or finds the row already changed.
#[cfg(unix)]
#[test]
fn a_workspace_staging_directory_whose_row_cannot_be_settled_is_not_removed() {
    for fault in support::Unrecorded::BOTH {
        let left = LeftBehind::made();
        fault.impose(&journal(&left.fixture), "workspaces", "staging_fs");
        left.remove(186)
            .expect("the workspace is removed, and its staging directory kept with the reason");
        let (filesystem, detail) = left.staging_record();
        assert_eq!(filesystem, None, "{fault:?}: the row is as it was");
        assert!(
            detail.is_some(),
            "{fault:?}: the directory is kept, with the reason"
        );
        assert!(
            left.shut.join("entry").is_file(),
            "{fault:?}: nothing in the staging directory is removed"
        );

        support::Unrecorded::lift(&journal(&left.fixture), "staging_fs");
        left.remove(187)
            .expect("the removal is repeated once the journal can be written");
        support::assert_absent(
            &left.staging,
            "the staging directory, once its row could be settled",
        );
        assert_eq!(
            left.staging_record().1,
            None,
            "{fault:?}: and the reason it was kept is gone with it"
        );
    }
}

/// A clone whose destination was withdrawn while it ran and that kept its staging directory, the
/// row recorded as a store written before filesystems were recorded holds it, and the owner's
/// location for the directory it is in. A directory inside the staging directory that a removal
/// cannot empty while it is shut is there too.
#[cfg(unix)]
struct KeptClone {
    operation: ActionId,
    location: ProjectLocationId,
    projects: std::path::PathBuf,
    shut: std::path::PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    fixture: Fixture,
}

#[cfg(unix)]
impl KeptClone {
    fn made() -> Self {
        let mut fixture = Fixture::create();
        let owner = TestOwner::default();
        let environment = fixture.environment_id();
        let sources = fixture.work().join("sources");
        let projects = fixture.work().join("projects");
        let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 190);
        let into = owner_location(
            &fixture,
            &owner,
            &projects,
            LocationPurpose::Destination,
            191,
        );
        let project = adopt(&fixture, &sources, "repo", 192);
        attach(fixture.service(), &owner, project, source, 193).expect("the repository is bound");
        ordinary_repository(&sources, "upstream");
        withdrawing_during(&mut fixture, "git clone", into, 194, |fixture| {
            clone_into(
                fixture.service(),
                through(environment, into, "interrupted"),
                beneath(source, "upstream"),
                195,
            )
        })
        .expect_err("the operation stops at the withdrawal");
        let kept = names_in(&projects);
        assert_eq!(kept.len(), 1, "the staging directory is kept: {kept:?}");
        let shut = projects.join(&kept[0]).join("inner");
        std::fs::create_dir(&shut).expect("a directory inside it");
        std::fs::write(shut.join("entry"), b"what a removal takes away\n").expect("a file in it");
        let location = support::authorise_location(
            fixture.service(),
            &owner,
            &projects,
            LocationPurpose::Destination,
            196,
        );
        let operation = ActionId::new(action("project.clone", 195).action_id);
        journal(&fixture)
            .execute(
                "UPDATE operations SET staging_fs = NULL WHERE action_id = ?1",
                rusqlite::params![bytes(operation.get())],
            )
            .expect("the record is rewritten");
        Self {
            fixture,
            operation,
            location,
            projects,
            shut,
        }
    }

    /// The owner reconciles the operation through the location.
    fn reconcile(&self) -> kr_protocol::project::OperationRecord {
        self.fixture
            .service()
            .project_operation_cancel(
                &actor(),
                &ProjectOperationCancelParams {
                    operation_action_id: self.operation,
                    through_location_id: Nullable(Some(self.location)),
                },
                kr_project::store::Performed::default(),
            )
            .expect("the owner reconciles the operation through the location")
            .operation
    }

    /// Returns the filesystem the row records for the staging directory.
    fn staging_fs(&self) -> Option<Vec<u8>> {
        journal(&self.fixture)
            .query_row(
                "SELECT staging_fs FROM operations WHERE action_id = ?1",
                rusqlite::params![bytes(self.operation.get())],
                |row| row.get(0),
            )
            .expect("reads the record")
    }
}

/// A reconciliation of an operation's staging directory that stops part way leaves the row naming
/// the filesystem the directory was found on, whatever the row held before, and the repeat takes
/// the directory away.
#[cfg(unix)]
#[test]
fn an_operation_staging_removal_that_stops_leaves_the_row_naming_the_filesystem_it_was_found_on() {
    let kept = KeptClone::made();
    if !modes_bind(&kept.shut) {
        return;
    }
    assert_eq!(kept.staging_fs(), None, "the row starts as a legacy one");

    forbid_removals_in(&kept.shut);
    let stopped = kept.reconcile();
    allow_removals_in(&kept.shut);
    assert_eq!(
        stopped.retained_staging_paths.len(),
        1,
        "the staging directory is kept"
    );
    assert_eq!(
        kept.staging_fs().as_ref().map(Vec::len),
        Some(kr_transfer::FilesystemId::LEN),
        "the row took the filesystem the directory was found on before anything was removed"
    );
    let again = kept.reconcile();
    assert!(again.retained_staging_paths.is_empty());
    assert!(names_in(&kept.projects).is_empty());
}

/// An operation's staging directory is not removed when its row cannot be given the filesystem the
/// directory was found on, whether the write fails or finds the row already changed, and the
/// repeat once the journal can be written takes it away.
#[cfg(unix)]
#[test]
fn an_operation_staging_directory_whose_row_cannot_be_settled_is_not_removed() {
    for fault in support::Unrecorded::BOTH {
        let kept = KeptClone::made();
        fault.impose(&journal(&kept.fixture), "operations", "staging_fs");
        let refused = kept.reconcile();
        assert_eq!(
            refused.retained_staging_paths.len(),
            1,
            "{fault:?}: the staging directory is kept"
        );
        assert_eq!(kept.staging_fs(), None, "{fault:?}: the row is as it was");
        assert!(
            kept.shut.join("entry").is_file(),
            "{fault:?}: nothing in the staging directory is removed"
        );

        support::Unrecorded::lift(&journal(&kept.fixture), "staging_fs");
        let again = kept.reconcile();
        assert!(again.retained_staging_paths.is_empty(), "{fault:?}");
        assert!(names_in(&kept.projects).is_empty(), "{fault:?}");
    }
}

#[test]
fn a_workspace_whose_tree_was_never_made_is_removed_through_a_location_the_owner_names() {
    // The destination is withdrawn as a workspace's clone ends, so its tree is never made and the
    // staging directory it made is kept. The owner authorises the directory again and removes the
    // workspace through that location: the staging directory goes, as the directory the row
    // recorded creating, and a tree that is not there needs no identity to be found absent.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 90);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        91,
    );
    let project = adopt(&fixture, &sources, "repo", 92);
    attach(fixture.service(), &owner, project, source, 93).expect("the repository is bound");
    withdrawing_after(
        &mut fixture,
        "git clone",
        |_| {},
        made_in,
        94,
        |fixture| {
            workspace_through(
                fixture.service(),
                project,
                through(environment, made_in, "ws"),
                false,
                95,
            )
        },
    )
    .expect_err("the withdrawal stops the materialisation");
    let kept = names_in(&workspaces);
    assert_eq!(kept.len(), 1, "only the staging directory: {kept:?}");
    let listed = fixture
        .service()
        .workspace_list(&WorkspaceListParams {
            environment_id: environment,
            project_repository_id: Nullable(Some(project)),
        })
        .expect("the workspaces list");
    let [workspace] = listed.workspaces.as_slice() else {
        panic!("one workspace was begun: {:?}", listed.workspaces);
    };
    assert!(
        workspace.filesystem_identity.0.is_none(),
        "no tree was made"
    );

    let again = support::authorise_location(
        fixture.service(),
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        96,
    );
    let removed = fixture
        .service()
        .workspace_remove(
            &WorkspaceRemoveParams {
                workspace_id: workspace.workspace_id,
                retention: RetentionPolicy::RemoveRetained,
                through_location_id: Nullable(Some(again)),
            },
            Some(&action("workspace.remove", 97)),
        )
        .expect("the owner removes it through the location it named");
    assert_eq!(removed.workspace.state, WorkspaceState::Removed);
    assert!(removed.working_files_removed);
    assert!(
        names_in(&workspaces).is_empty(),
        "{:?}",
        names_in(&workspaces)
    );
}

#[test]
fn preview_after_withdrawal_does_not_begin() {
    // A preview returns without the transaction that begins an effect, so it is admitted as a
    // read: once a location it reaches through is withdrawn, neither the preview nor the creation
    // it prepared begins, and nothing is created.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let workspaces = fixture.work().join("workspaces");
    let elsewhere = fixture.work().join("elsewhere");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 130);
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        131,
    );
    let other = owner_location(
        &fixture,
        &owner,
        &elsewhere,
        LocationPurpose::Destination,
        132,
    );
    let project = adopt(&fixture, &sources, "repo", 133);
    attach(fixture.service(), &owner, project, source, 134).expect("the repository is bound");

    let previewed = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        true,
        135,
    )
    .expect("the preview is taken");
    assert!(previewed.workspace.0.is_none());
    withdraw(fixture.service(), made_in, 136);
    for (seed, preview_only) in [(137, true), (138, false)] {
        let refusal = workspace_through(
            fixture.service(),
            project,
            through(environment, made_in, "ws"),
            preview_only,
            seed,
        )
        .expect_err("a withdrawn destination begins nothing");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    }
    assert!(names_in(&workspaces).is_empty());

    // The source location's withdrawal refuses a preview through another destination too.
    workspace_through(
        fixture.service(),
        project,
        through(environment, other, "ws"),
        true,
        139,
    )
    .expect("the other destination previews");
    withdraw(fixture.service(), source, 140);
    let refusal = workspace_through(
        fixture.service(),
        project,
        through(environment, other, "ws"),
        true,
        141,
    )
    .expect_err("the repository is read through nothing now");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert!(names_in(&elsewhere).is_empty());
}

#[test]
fn the_three_metadata_refusals_apply_to_an_owner_location() {
    // A worktree backlink, a core.worktree and a submodule each refuse a repository to the
    // owner's own location, before anything is created: the owner reaches such a repository by
    // naming its path, never through a location.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let sources = fixture.work().join("sources");
    let projects = fixture.work().join("projects");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 150);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        151,
    );
    let linked = ordinary_repository(&sources, "linked");
    git_raw(&linked, ["worktree", "add", "--quiet", "../linked-tree"]);
    let configured = ordinary_repository(&sources, "configured");
    git_raw(
        &configured,
        [
            "config",
            "core.worktree",
            configured.to_str().expect("a path in text"),
        ],
    );
    let child = ordinary_repository(fixture.work(), "child");
    let with_submodule = ordinary_repository(&sources, "with-submodule");
    git_raw(
        &with_submodule,
        [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            child.to_str().expect("a path in text"),
            "child",
        ],
    );
    for (seed, relative, named) in [
        (152, "linked", "worktree"),
        (153, "linked-tree", ".git"),
        (154, "configured", "core.worktree"),
        (155, "with-submodule", "submodule"),
    ] {
        let refusal = clone_into(
            fixture.service(),
            through(environment, into, relative),
            beneath(source, relative),
            seed,
        )
        .expect_err("the repository is refused to the location");
        assert_eq!(
            refusal.code(),
            ErrorCode::PermissionDenied,
            "{relative}: {refusal}"
        );
        assert!(refusal.to_string().contains(named), "{relative}: {refusal}");
    }
    assert!(
        names_in(&projects).is_empty(),
        "nothing was created: {:?}",
        names_in(&projects)
    );
}

#[test]
fn destination_name_cannot_escape() {
    // Through a location, a destination is one entry in the directory the location's handle
    // holds. A separator, a traversal segment, an absolute name and an empty one are refused
    // before anything is created, and a link already at the name is neither followed nor
    // replaced, by a creation or by an adoption.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        160,
    );
    let upstream = ordinary_repository(fixture.work(), "upstream");
    let outside = ordinary_repository(fixture.work(), "outside");
    let outside_before = names_in(&outside);
    let before = names_in(fixture.work());
    for (seed, name) in [
        (161, ".."),
        (162, "."),
        (163, ""),
        (164, "nested/name"),
        (165, "../outside"),
        (166, "/absolute"),
    ] {
        clone_into(
            fixture.service(),
            through(environment, into, name),
            local_remote(&upstream),
            seed,
        )
        .expect_err("the name is not one entry beneath the location");
    }
    assert!(names_in(&projects).is_empty());
    std::os::unix::fs::symlink(&outside, projects.join("linked")).expect("a link at the name");
    clone_into(
        fixture.service(),
        through(environment, into, "linked"),
        local_remote(&upstream),
        167,
    )
    .expect_err("a taken name is not created over");
    fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: through(environment, into, "linked"),
                label: "linked".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 168)),
        )
        .expect_err("a link at the name is not adopted through");
    assert_eq!(
        names_in(&outside),
        outside_before,
        "nothing went through the link"
    );
    assert_eq!(names_in(&projects), vec!["linked".to_owned()]);
    assert!(
        std::fs::symlink_metadata(projects.join("linked"))
            .expect("the link")
            .file_type()
            .is_symlink()
    );
    assert_eq!(names_in(fixture.work()), before);
}

#[test]
fn destination_symlink_and_replacement_races_do_not_redirect() {
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let moved = fixture.work().join("moved");
    let elsewhere = fixture.work().join("elsewhere");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        170,
    );
    let upstream = ordinary_repository(fixture.work(), "upstream");

    // A link put at the name while the clone runs is not published over, and nothing goes
    // through it.
    std::fs::create_dir(&elsewhere).expect("somewhere else");
    let racing = projects.join("raced");
    let target = elsewhere.clone();
    let once = AtomicBool::new(false);
    fixture.interpose(Interposition::new(Arc::new(
        move |described: &str, _: &Path, _: &Path| {
            if described.starts_with("git clone") && !once.swap(true, Ordering::SeqCst) {
                std::os::unix::fs::symlink(&target, &racing).expect("a link at the name");
            }
        },
    )));
    let refusal = clone_into(
        fixture.service(),
        through(environment, into, "raced"),
        local_remote(&upstream),
        171,
    )
    .expect_err("the publication does not replace what took the name");
    assert!(refusal.to_string().contains("was taken"), "{refusal}");
    assert!(
        names_in(&elsewhere).is_empty(),
        "nothing went through the link"
    );
    assert!(
        std::fs::symlink_metadata(projects.join("raced"))
            .expect("the name")
            .file_type()
            .is_symlink()
    );
    // The staged object is still where it was staged, so nothing was published: the operation
    // failed rather than waiting for a decision, and its staging directory went through the
    // location's handle.
    let operation = fixture
        .service()
        .read_operation(ActionId::new(action("project.clone", 171).action_id))
        .expect("the operation reads");
    assert_eq!(operation.state, OperationState::Failed);
    let after_the_race = names_in(&projects);
    assert_eq!(after_the_race, vec!["raced".to_owned()]);

    // The location's directory is moved after it was authorised and a link to somewhere else put
    // at its path. The held handle is still the directory the owner authorised, and nothing is
    // written through the link: Git is given the staging directory by path, and the invocation
    // requires the object there to be the one this host created, so it does not run elsewhere.
    std::fs::rename(&projects, &moved).expect("the location's directory is moved");
    std::os::unix::fs::symlink(&elsewhere, &projects).expect("a link at the location's path");
    clone_into(
        fixture.service(),
        through(environment, into, "landed"),
        local_remote(&upstream),
        172,
    )
    .expect_err("the directory Git would be given is not the one this host made");
    assert!(
        names_in(&elsewhere).is_empty(),
        "nothing went through the link"
    );
    assert_eq!(
        names_in(&moved),
        after_the_race,
        "and the staging directory made through the handle is gone again"
    );
}

#[test]
fn a_location_withdrawn_before_a_reconciliation_reads_leaves_the_operation_to_no_handle() {
    // A publication that fails is reconciled through its destination, which asks the location
    // first and again as it reads the two names. The location goes between the two questions: the
    // second is refused, so the operation is settled the way a recovery settles one, as an outcome
    // no handle reaches now, and its staging directory is named rather than looked at or removed.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        230,
    );
    let upstream = ordinary_repository(fixture.work(), "upstream");
    // Something takes the destination's name while the clone runs, so the publication fails.
    let taken = projects.join("taken");
    let once = AtomicBool::new(false);
    fixture.interpose(Interposition::new(Arc::new(
        move |described: &str, _: &Path, _: &Path| {
            if described.starts_with("git clone") && !once.swap(true, Ordering::SeqCst) {
                std::fs::create_dir(&taken).expect("something takes the name");
            }
        },
    )));
    // And the location is withdrawn, on another thread as the owner's request would be, the
    // moment before the reconciliation reads the two names.
    let (ask, asked) = std::sync::mpsc::channel::<()>();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let ask = Mutex::new(ask);
    let finished = Mutex::new(finished);
    let first = AtomicBool::new(false);
    fixture.before_reconciling(Arc::new(move || {
        if !first.swap(true, Ordering::SeqCst) {
            let _ = ask.lock().expect("the channel").send(());
            let _ = finished
                .lock()
                .expect("the channel")
                .recv_timeout(Duration::from_secs(60));
        }
    }));
    let fixture = &fixture;
    let refusal = std::thread::scope(|scope| {
        scope.spawn(move || {
            if asked.recv_timeout(Duration::from_secs(60)).is_ok() {
                withdraw(fixture.service(), into, 231);
                let _ = done.send(());
            }
        });
        clone_into(
            fixture.service(),
            through(environment, into, "taken"),
            local_remote(&upstream),
            232,
        )
    })
    .expect_err("nothing is published");
    assert_eq!(refusal.code(), ErrorCode::OutcomeUnknown, "{refusal}");
    let operation = fixture
        .service()
        .read_operation(ActionId::new(action("project.clone", 232).action_id))
        .expect("the operation reads");
    assert_eq!(operation.state, OperationState::Unknown);
    let detail = operation.detail.0.expect("the record says why");
    assert!(
        detail.contains("holds nothing that reaches it now")
            && detail.contains(&format!("location {into} holds no directory now")),
        "{detail}"
    );
    let names = names_in(&projects);
    assert_eq!(
        names.len(),
        2,
        "what took the name and the staging directory: {names:?}"
    );
    let staging = names
        .iter()
        .find(|name| name.starts_with(kr_project::operation::STAGING_PREFIX))
        .expect("the staging directory is still there");
    assert!(
        projects.join(staging).join("tree").is_dir(),
        "with what was staged in it"
    );
    assert!(
        operation
            .retained_staging_paths
            .iter()
            .any(|path| path.ends_with(staging.as_str())),
        "and named: {:?}",
        operation.retained_staging_paths
    );
}

#[test]
fn a_repository_created_through_a_destination_needs_an_attached_source() {
    // Where a repository was created is recorded, and it is not source authority: a clone of it by
    // registration and a workspace of it made through a location are refused until the owner
    // binds it to a source location, and succeed once the owner has.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        180,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        181,
    );
    let upstream = ordinary_repository(fixture.work(), "upstream");
    let project = clone_into(
        fixture.service(),
        through(environment, into, "made"),
        local_remote(&upstream),
        182,
    )
    .expect("the owner clones into a destination location")
    .project
    .project_repository_id;
    let registered = CloneSource::Registered {
        project_repository_id: project,
    };
    let refusal = clone_into(
        fixture.service(),
        through(environment, into, "copy"),
        registered.clone(),
        183,
    )
    .expect_err("a repository bound to no source is reached through nothing");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    let refusal = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        false,
        184,
    )
    .expect_err("nor is a workspace of it made through a location");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert_eq!(names_in(&projects), vec!["made".to_owned()]);
    assert!(names_in(&workspaces).is_empty());

    let source = owner_location(&fixture, &owner, &projects, LocationPurpose::Source, 185);
    attach(fixture.service(), &owner, project, source, 186).expect("the owner binds it");
    clone_into(
        fixture.service(),
        through(environment, into, "copy"),
        registered,
        187,
    )
    .expect("a bound repository is cloned by registration");
    assert!(projects.join("copy/README.md").is_file());
    workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        false,
        188,
    )
    .expect("and a workspace of it is made through a location");
    assert!(workspaces.join("ws/README.md").is_file());
}

#[test]
fn attaching_a_different_source_root_keeps_creation_provenance() {
    // A repository created through `srv/projects` records `repo` there, and a later binding
    // through `srv` records `projects/repo`: each pair keeps its own relative path.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let srv = fixture.work().join("srv");
    let projects = srv.join("projects");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        190,
    );
    let above = owner_location(&fixture, &owner, &srv, LocationPurpose::Source, 191);
    let upstream = ordinary_repository(fixture.work(), "upstream");
    let project = clone_into(
        fixture.service(),
        through(environment, into, "repo"),
        local_remote(&upstream),
        192,
    )
    .expect("the clone")
    .project
    .project_repository_id;
    let bound = attach(fixture.service(), &owner, project, above, 193)
        .expect("bound through the directory above");
    let LocationAttachment::Bound { source, .. } = bound.outcome else {
        panic!("a confirmed binding is bound");
    };
    let source = source.0.expect("the binding names its location");
    assert_eq!(source.location_id, above);
    assert_eq!(source.relative_path, "projects/repo");
    let pairs: (IdColumn, TextColumn, IdColumn, TextColumn) = journal(&fixture)
        .query_row(
            "SELECT created_location_id, created_relative_path, source_location_id,
                    source_relative_path
               FROM projects WHERE project_repository_id = ?1",
            rusqlite::params![bytes(project.get())],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("the repository's row reads");
    assert_eq!(
        pairs,
        (
            Some(bytes(into.get())),
            Some("repo".to_owned()),
            Some(bytes(above.get())),
            Some("projects/repo".to_owned())
        )
    );
}

/// KR-REQ-14.06, the part about renames: after the parent of a bound source is moved out of its
/// location and another repository put in its place, a clone by registration is refused as a source
/// that changed and nothing is cloned; a repository recorded outside a location and then moved
/// inside it is not bound through the location. Not shown here: a worktree.
#[test]
fn source_parent_rename_cannot_fabricate_containment() {
    // A source S in a parent P beneath a location's root R. The binding names S's object: once P
    // is moved out of R and another repository put where S was, a read by registration is refused
    // rather than given the impostor. And a repository recorded outside R and then moved inside it
    // is not bound through R: the record, not where the object is now, says where it was.
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let root = fixture.work().join("root");
    let projects = fixture.work().join("projects");
    let source = owner_location(&fixture, &owner, &root, LocationPurpose::Source, 200);
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        201,
    );
    let project = adopt(&fixture, &root.join("team"), "repo", 202);
    attach(fixture.service(), &owner, project, source, 203).expect("bound");
    std::fs::rename(root.join("team"), fixture.work().join("away")).expect("P leaves R");
    ordinary_repository(&root.join("team"), "repo");
    let refusal = clone_into(
        fixture.service(),
        through(environment, into, "copy"),
        CloneSource::Registered {
            project_repository_id: project,
        },
        204,
    )
    .expect_err("the impostor is not the bound repository");
    assert_eq!(refusal.code(), ErrorCode::SourceChanged, "{refusal}");
    assert!(names_in(&projects).is_empty());

    let outside = fixture.work().join("outside");
    let moved_in = adopt(&fixture, &outside.join("p"), "repo", 205);
    std::fs::rename(outside.join("p"), root.join("p")).expect("the parent moves into R");
    let refusal = attach(fixture.service(), &owner, moved_in, source, 206)
        .expect_err("the record says it is outside");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
}

/// KR-REQ-14.06, the part about case aliases: a location the owner granted at one name is not a
/// grant for a name that differs from it only by letter case. On a case-sensitive volume the other
/// name holds an unrelated tree, and a repository recorded there is not bound through the location.
/// On a case-insensitive volume the other name is the granted directory itself, so what is reached
/// through it is the granted tree and no other. The leg names the clause it ran. Not shown here: a
/// rename, a worktree or another environment.
#[test]
fn a_name_that_differs_by_case_from_a_granted_location_is_the_granted_tree_and_no_other() {
    let fixture = Fixture::create();
    let rule = support::case_rule_of(fixture.work());
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let granted = fixture.work().join("Sources");
    let alias = fixture.work().join("sources");
    let location = owner_location(&fixture, &owner, &granted, LocationPurpose::Source, 210);
    let inside = adopt(&fixture, &granted, "repo", 211);
    attach(fixture.service(), &owner, inside, location, 212)
        .expect("a repository in the granted tree is bound through the location");
    let held = fixture
        .service()
        .locations()
        .admit(location, &source_use(environment, Admitting::Caller(None)))
        .expect("the grant admits the owner");
    let granted_identity = held.handle().identity();
    match rule {
        support::CaseRule::Sensitive => {
            std::fs::create_dir(&alias).expect("an unrelated tree whose name differs by case");
            let unrelated = adopt(&fixture, &alias, "repo", 213);
            let other = AuthorisedDirectory::open_root(environment, &alias)
                .expect("the unrelated tree opens");
            assert_ne!(
                other.identity(),
                granted_identity,
                "the two names are two objects on this volume"
            );
            let refusal = attach(fixture.service(), &owner, unrelated, location, 214)
                .expect_err("a grant to one name is not a grant to the other");
            assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
            // What the grant reaches is unchanged: the repository in the granted tree is still
            // bound, and the held handle is still the granted object.
            attach(fixture.service(), &owner, inside, location, 215)
                .expect("the granted tree is still reached");
            assert_eq!(held.handle().identity(), granted_identity);
        }
        support::CaseRule::Insensitive => {
            let through_alias =
                AuthorisedDirectory::open_root(environment, &alias).expect("the alias opens");
            assert_eq!(
                through_alias.identity(),
                granted_identity,
                "the alias is the granted directory, not another"
            );
            // The repository found through the alias is the one in the granted tree.
            let profile = fixture.service().profile();
            let in_granted = OpenedRepository::open(profile, environment, &granted.join("repo"))
                .expect("the granted repository opens");
            let in_alias = OpenedRepository::open(profile, environment, &alias.join("repo"))
                .expect("the repository opens through the alias");
            assert_eq!(in_alias.identity(), in_granted.identity());
            // Registered through the alias, it is the same repository under a spelling the grant
            // does not carry: the name the owner authorised is what a binding is proved by, so it
            // is refused and bound as nothing.
            let registered = adopt_checkout(&fixture, &alias, "repo", 213)
                .expect("the same checkout is registered through its alias");
            let refusal = attach(fixture.service(), &owner, registered, location, 214)
                .expect_err("the alias is not the name that was granted");
            assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
            attach(fixture.service(), &owner, inside, location, 215)
                .expect("the granted tree is still reached");
            assert_eq!(
                names_in(fixture.work()),
                ["Sources"],
                "one tree on this volume"
            );
        }
    }
}

/// KR-REQ-14.06, the part about environments: a location the owner granted in one environment, the
/// handle held for it and the identity read through that handle are refused when another
/// environment presents them, whatever object they name. The location is not listed, authorised,
/// admitted or reached through a destination in the other environment, and a second handle on the
/// very same directory opened for that environment is a different authority: nothing moves between
/// the two. Not shown here: a rename, a worktree or a case alias.
#[test]
fn a_handle_made_in_one_environment_is_refused_in_another() {
    let fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([0x64; 16]));
    let root = fixture.work().join("granted");
    let location = owner_location(&fixture, &owner, &root, LocationPurpose::Destination, 220);
    let held = fixture
        .service()
        .locations()
        .admit(
            location,
            &LocationUse {
                purpose: LocationPurpose::Destination,
                environment_id: environment,
                admitting: Admitting::Caller(None),
            },
        )
        .expect("the grant admits the owner in its own environment");

    // The grant's row names its environment, and the other one is refused at the policy.
    let refusal = fixture
        .service()
        .locations()
        .admit(
            location,
            &LocationUse {
                purpose: LocationPurpose::Destination,
                environment_id: elsewhere,
                admitting: Admitting::Caller(None),
            },
        )
        .expect_err("another environment is not admitted");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
    assert!(
        refusal.to_string().contains("belongs to environment"),
        "the refusal says why: {refusal}"
    );

    // The service answers for one environment: a request that names another is refused before a
    // name is resolved, and nothing is made in the granted directory.
    let origin = ordinary_repository(fixture.work(), "origin");
    let refusal = clone_into(
        fixture.service(),
        through(elsewhere, location, "copy"),
        local_remote(&origin),
        221,
    )
    .expect_err("a destination in another environment is refused");
    assert_eq!(
        refusal.code(),
        ErrorCode::EnvironmentUnavailable,
        "{refusal}"
    );
    assert!(names_in(&root).is_empty());
    // The resolution of the destination refuses it again on its own, whoever asks it.
    let refusal = kr_project::operation::Destination::resolve(
        &through(elsewhere, location, "copy"),
        environment,
        fixture.service().locations(),
        Admitting::Caller(None),
    )
    .expect_err("a destination named for another environment resolves to no handle");
    assert_eq!(
        refusal.code(),
        ErrorCode::EnvironmentUnavailable,
        "{refusal}"
    );
    clone_into(
        fixture.service(),
        through(environment, location, "copy"),
        local_remote(&origin),
        222,
    )
    .expect("the same request in the granting environment is served");
    assert_eq!(names_in(&root), ["copy"]);

    // Another environment lists none of it and authorises nothing of its own.
    let refusal = fixture
        .service()
        .project_location_list(&ProjectLocationListParams {
            environment_id: elsewhere,
            grant_id: Nullable(None),
        })
        .expect_err("another environment's locations are not read here");
    assert_eq!(
        refusal.code(),
        ErrorCode::EnvironmentUnavailable,
        "{refusal}"
    );
    let beyond = fixture.work().join("beyond");
    std::fs::create_dir(&beyond).expect("a directory another environment would authorise");
    let refusal = fixture
        .service()
        .project_location_authorise(
            &actor(),
            &authorise_params(elsewhere, &beyond, LocationPurpose::Destination, None),
            Some(&submission(AUTHORISE, 223, false)),
            Some(&owner),
        )
        .expect_err("another environment's authorisation is refused");
    assert_eq!(
        refusal.code(),
        ErrorCode::EnvironmentUnavailable,
        "{refusal}"
    );

    // The handle the policy holds is the granting environment's. A second handle on the very
    // same directory opened for another environment reads the same object and is still another
    // authority: the first refuses the other's name and no operation joins the two.
    let held_handle = held.handle();
    assert_eq!(held_handle.environment_id(), environment);
    let foreign = AuthorisedDirectory::open_root(elsewhere, &root)
        .expect("the same directory opens for another environment");
    assert_eq!(foreign.identity(), held_handle.identity());
    assert!(matches!(
        held_handle.check_environment(elsewhere),
        Err(kr_transfer::Escape::WrongEnvironment { .. })
    ));
    assert!(matches!(
        foreign.check_environment(environment),
        Err(kr_transfer::Escape::WrongEnvironment { .. })
    ));
    let name = RelativeName::parse("copy").expect("a relative name");
    let moved = RelativeName::parse("moved").expect("a relative name");
    let refusal = held_handle
        .rename_into(&name, &foreign, &moved, || {
            std::ops::ControlFlow::<std::convert::Infallible>::Continue(())
        })
        .expect_err("the two environments are never one authority");
    assert!(
        matches!(refusal, kr_transfer::Escape::WrongEnvironment { .. }),
        "{refusal:?}"
    );
    assert_eq!(names_in(&root), ["copy"], "and nothing moved");
}

// ----- metadata discovery through a location's handle -----------------------------------------

fn held_root(root: &Path) -> AuthorisedDirectory {
    AuthorisedDirectory::open_root(EnvironmentId::new(Uuid::from_bytes([6; 16])), root)
        .and_then(AuthorisedDirectory::confined_to_one_mount)
        .expect("the location opens, confined to its mount")
}

/// Lays out the directories Git would make, without running Git: this is about names.
fn laid_out(root: &Path, name: &str) -> std::path::PathBuf {
    let tree = root.join(name);
    std::fs::create_dir_all(tree.join(".git/objects/info")).expect("a Git directory");
    std::fs::create_dir_all(tree.join(".git/info")).expect("its info directory");
    tree
}

fn discovered_at(root: &Path, name: &str) -> kr_project::Result<Discovered> {
    let tree = held_root(root)
        .subdirectory(&relative(name))
        .expect("the tree opens");
    discover(tree, name)
}

fn relative(text: &str) -> RelativeName {
    RelativeName::parse(text).expect("a relative name")
}

fn refusal_of(outcome: kr_project::Result<Discovered>) -> String {
    match outcome {
        Ok(_) => panic!("the repository is refused to the location"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn metadata_bases_are_git_s_own() {
    // A `.git` directory is the Git directory; a `.git` file names one relative to the working
    // tree that holds it; `commondir` is relative to the Git directory; the objects are the
    // common directory's.
    let root = tempfile::tempdir().expect("a directory");
    laid_out(root.path(), "plain");
    let plain = discovered_at(root.path(), "plain").expect("an ordinary repository is found");
    assert_eq!(plain.git_dir.identity(), plain.common_dir.identity());
    assert_eq!(plain.objects.len(), 1);

    std::fs::create_dir_all(root.path().join("filed/meta/objects")).expect("a Git directory");
    std::fs::write(root.path().join("filed/.git"), b"gitdir: meta\n").expect("a .git file");
    let filed =
        discovered_at(root.path(), "filed").expect("a .git file naming a directory beneath");
    assert_eq!(
        filed.git_dir.identity(),
        held_root(root.path())
            .subdirectory(&relative("filed/meta"))
            .expect("it opens")
            .identity(),
        "the value is relative to the working tree"
    );

    // An absolute value and one that climbs are both refused, naming the file.
    std::fs::write(
        root.path().join("filed/.git"),
        format!("gitdir: {}\n", root.path().join("filed/meta").display()),
    )
    .expect("an absolute .git file");
    let refused = refusal_of(discovered_at(root.path(), "filed"));
    assert!(refused.contains(".git"), "{refused}");
    std::fs::write(root.path().join("filed/.git"), b"gitdir: ../elsewhere\n")
        .expect("a .git file that climbs");
    let refused = refusal_of(discovered_at(root.path(), "filed"));
    assert!(refused.contains(".git"), "{refused}");
}

#[test]
fn a_downward_commondir_uses_the_common_object_directory() {
    // With a `commondir`, the object directory is the common directory's, not the Git
    // directory's: reading alternates from the wrong one would resolve them against the wrong
    // base.
    let root = tempfile::tempdir().expect("a directory");
    let tree = root.path().join("split");
    std::fs::create_dir_all(tree.join(".git/shared/objects/info")).expect("a common directory");
    std::fs::create_dir_all(tree.join(".git/objects/info")).expect("a decoy object directory");
    std::fs::write(tree.join(".git/commondir"), b"shared\n").expect("a commondir");
    std::fs::write(tree.join(".git/objects/info/alternates"), b"/etc\n")
        .expect("alternates in the directory Git does not read");
    let split = discovered_at(root.path(), "split").expect("the common directory is beneath");
    assert_eq!(
        split.objects[0].identity(),
        held_root(root.path())
            .subdirectory(&relative("split/.git/shared/objects"))
            .expect("it opens")
            .identity(),
        "the object directory is the common directory's"
    );
    std::fs::write(tree.join(".git/commondir"), b"../..\n").expect("a climbing commondir");
    let refused = refusal_of(discovered_at(root.path(), "split"));
    assert!(refused.contains("commondir"), "{refused}");
}

#[test]
fn recursive_alternates_are_bounded_and_acyclic() {
    let root = tempfile::tempdir().expect("a directory");
    let tree = laid_out(root.path(), "alternated");
    let objects = tree.join(".git/objects");
    // A chain, each resolved from the object directory that names it.
    std::fs::create_dir_all(objects.join("one/info")).expect("an alternate");
    std::fs::create_dir_all(objects.join("one/two/info")).expect("its alternate");
    std::fs::write(
        objects.join("info/alternates"),
        b"# a comment Git skips\none\n",
    )
    .expect("the first link");
    std::fs::write(objects.join("one/info/alternates"), b"two\n").expect("the second link");
    let chained = discovered_at(root.path(), "alternated").expect("a chain beneath is followed");
    assert_eq!(chained.objects.len(), 3);

    // A loop is refused rather than gone round.
    std::fs::write(objects.join("one/two/info/alternates"), b"../..\n").expect("a link back up");
    let refused = refusal_of(discovered_at(root.path(), "alternated"));
    assert!(refused.contains("alternates"), "{refused}");
    std::fs::remove_file(objects.join("one/two/info/alternates")).expect("unlinked");

    // A chain past the bound is refused.
    let mut here = objects.join("one/two");
    for step in 0..MAX_ALTERNATE_DEPTH {
        let next = format!("d{step}");
        std::fs::create_dir_all(here.join(&next).join("info")).expect("a deeper alternate");
        std::fs::write(here.join("info/alternates"), format!("{next}\n")).expect("a deeper link");
        here = here.join(next);
    }
    let refused = refusal_of(discovered_at(root.path(), "alternated"));
    assert!(refused.contains("deep"), "{refused}");
}

/// KR-REQ-14.06, the part about worktrees: discovery through a location refuses a main tree whose
/// Git directory carries the backlink of a linked tree, and a linked tree whose `.git` file names
/// an absolute Git directory. Not shown here: a rename, or a record of one tree covering another.
#[test]
fn an_ordinary_linked_worktree_is_refused_through_a_location() {
    // A linked worktree's `.git` file names an absolute Git directory, and its repository carries
    // the backlink: neither is something a location reaches.
    let root = tempfile::tempdir().expect("a directory");
    let main = laid_out(root.path(), "main");
    std::fs::create_dir_all(main.join(".git/worktrees/linked")).expect("a backlink");
    std::fs::write(main.join(".git/worktrees/linked/gitdir"), b"linked/.git\n")
        .expect("a relative backlink, which a name check alone would pass");
    let refused = refusal_of(discovered_at(root.path(), "main"));
    assert!(refused.contains("worktree"), "{refused}");
    std::fs::create_dir(root.path().join("linked")).expect("the linked tree");
    std::fs::write(
        root.path().join("linked/.git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/linked").display()),
    )
    .expect("its .git file");
    let refused = refusal_of(discovered_at(root.path(), "linked"));
    assert!(refused.contains(".git"), "{refused}");
}

#[test]
fn common_pattern_files_and_per_worktree_sparse_checkout_are_distinguished() {
    // `info/exclude` and `info/attributes` belong to the common directory and
    // `info/sparse-checkout` to the per-worktree one; each has to be a file beneath its own base,
    // and a link at any of them refuses the repository.
    let root = tempfile::tempdir().expect("a directory");
    let tree = root.path().join("patterned");
    std::fs::create_dir_all(tree.join(".git/shared/objects")).expect("a common directory");
    std::fs::create_dir_all(tree.join(".git/shared/info")).expect("its info");
    std::fs::create_dir_all(tree.join(".git/info")).expect("the per-worktree info");
    std::fs::write(tree.join(".git/commondir"), b"shared\n").expect("a commondir");
    std::fs::write(tree.join(".git/shared/info/exclude"), b"*.o\n").expect("patterns");
    std::fs::write(tree.join(".git/info/sparse-checkout"), b"/src/\n").expect("patterns");
    discovered_at(root.path(), "patterned").expect("pattern files beneath their own bases");

    let outside = root.path().join("outside");
    std::fs::write(&outside, b"*\n").expect("a file outside");
    std::os::unix::fs::symlink(&outside, tree.join(".git/shared/info/attributes"))
        .expect("a common pattern file that is a link");
    let refused = refusal_of(discovered_at(root.path(), "patterned"));
    assert!(refused.contains("info/attributes"), "{refused}");
    std::fs::remove_file(tree.join(".git/shared/info/attributes")).expect("unlinked");
    std::fs::remove_file(tree.join(".git/info/sparse-checkout")).expect("unlinked");
    std::os::unix::fs::symlink(&outside, tree.join(".git/info/sparse-checkout"))
        .expect("a per-worktree pattern file that is a link");
    let refused = refusal_of(discovered_at(root.path(), "patterned"));
    assert!(refused.contains("info/sparse-checkout"), "{refused}");
}

#[test]
fn discovery_reads_nothing_the_location_does_not_authorise() {
    // An alternate outside the location, an alternate that is a link, a `.git` that is a link, a
    // submodule and a network alternate each refuse the repository before anything is read from
    // where they point.
    let root = tempfile::tempdir().expect("a directory");
    let elsewhere = tempfile::tempdir().expect("somewhere the location does not reach");
    let tree = laid_out(root.path(), "reaching");
    let objects = tree.join(".git/objects");
    std::fs::write(
        objects.join("info/alternates"),
        format!("{}\n", elsewhere.path().display()),
    )
    .expect("an absolute alternate");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("alternates"));
    std::fs::remove_file(objects.join("info/alternates")).expect("unlinked");

    std::os::unix::fs::symlink(elsewhere.path(), objects.join("outward"))
        .expect("a link inside the object directory");
    std::fs::write(objects.join("info/alternates"), b"outward\n").expect("naming the link");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("link"));
    std::fs::remove_file(objects.join("info/alternates")).expect("unlinked");

    std::fs::write(
        objects.join("info/http-alternates"),
        b"https://example.invalid\n",
    )
    .expect("a network alternate");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("network"));
    std::fs::remove_file(objects.join("info/http-alternates")).expect("unlinked");

    std::fs::write(tree.join(".gitmodules"), b"[submodule \"x\"]\n").expect("a submodule");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("submodule"));
    std::fs::remove_file(tree.join(".gitmodules")).expect("unlinked");

    // `objects/info` itself a link: whatever it names would hide its alternates from the check.
    let info = objects.join("info");
    std::fs::rename(&info, objects.join("info-set-aside")).expect("the directory is moved aside");
    std::fs::create_dir(elsewhere.path().join("info")).expect("an info directory elsewhere");
    std::fs::write(
        elsewhere.path().join("info/alternates"),
        format!("{}\n", elsewhere.path().display()),
    )
    .expect("alternates the check would never see");
    std::os::unix::fs::symlink(elsewhere.path().join("info"), &info)
        .expect("a link at objects/info");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("objects/info"));
    std::fs::remove_file(&info).expect("unlinked");
    std::fs::rename(objects.join("info-set-aside"), &info).expect("put back");

    // An `alternates` that is not a file is refused too, rather than skipped.
    std::fs::create_dir(objects.join("info/alternates")).expect("a directory at the name");
    assert!(refusal_of(discovered_at(root.path(), "reaching")).contains("not a file"));
    std::fs::remove_dir(objects.join("info/alternates")).expect("removed");

    std::fs::create_dir(root.path().join("linked-git")).expect("a tree");
    std::os::unix::fs::symlink(tree.join(".git"), root.path().join("linked-git/.git"))
        .expect("a .git that is a link");
    assert!(refusal_of(discovered_at(root.path(), "linked-git")).contains("link"));

    discovered_at(root.path(), "reaching").expect("and with all of that gone, it is found");
}

#[test]
fn discovery_asks_its_admission_before_its_first_read() {
    // Discovery is one read through the location, and its first step is the descent to the
    // working tree: a refusal from the admission comes before it, so a name that is not there is
    // never even looked for.
    let root = tempfile::tempdir().expect("a directory");
    let refusing = ReadAdmission::new(|| {
        Err(kr_project::ProjectError::PermissionDenied {
            detail: "the location was withdrawn a moment ago".to_owned().into(),
        })
    });
    let refusal = discover_through(
        &held_root(root.path()),
        &relative("absent"),
        "absent",
        Some(&refusing),
    )
    .expect_err("nothing is read after a refusal");
    assert!(
        refusal.to_string().contains("withdrawn a moment ago"),
        "{refusal}"
    );
}

/// Moves a directory aside and puts a link to `target` at its name.
fn swap_for_link(directory: &Path, target: &Path) {
    std::fs::rename(directory, directory.with_file_name("set-aside"))
        .expect("the directory is moved aside");
    std::os::unix::fs::symlink(target, directory).expect("a link in its place");
}

#[test]
fn a_tree_swapped_for_a_link_mid_operation_is_not_written_through() {
    // Every Git invocation in a directory this host created requires the object there to be the
    // one it found through its own handle. A link put in place of the staged tree between two
    // invocations sends the next one nowhere: the clone and the workspace both fail, and the
    // repository the link names is not checked out.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        210,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        211,
    );
    let sources = fixture.work().join("sources");
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 212);
    let upstream = ordinary_repository(fixture.work(), "upstream");
    git_raw(
        fixture.work(),
        [
            "clone",
            "--quiet",
            "--no-checkout",
            upstream.to_str().expect("a path in text"),
            "outside",
        ],
    );
    let outside = fixture.work().join("outside");
    let untouched = names_in(&outside);

    // The clone's tree is swapped as soon as its clone has finished, before the next invocation
    // reads the remote it stored. That repository is a clone of the same remote, so without the
    // identity each invocation requires the whole sequence would run there, checkout included.
    let target = outside.clone();
    let once = AtomicBool::new(false);
    fixture.interpose(
        Interposition::new(Arc::new(|_: &str, _: &Path, _: &Path| {})).and_after(Arc::new(
            move |described: &str, directory: &Path, _: &Path| {
                if described.starts_with("git clone") && !once.swap(true, Ordering::SeqCst) {
                    swap_for_link(&directory.join("tree"), &target);
                }
            },
        )),
    );
    let refusal = clone_into(
        fixture.service(),
        through(environment, into, "cloned"),
        local_remote(&upstream),
        213,
    )
    .expect_err("the next invocation's directory is not the tree this host staged");
    assert!(
        refusal.to_string().contains("is a link"),
        "the descent to the tree refuses the link: {refusal}"
    );
    assert_eq!(
        names_in(&outside),
        untouched,
        "nothing was checked out there"
    );
    assert!(
        names_in(&projects).is_empty(),
        "and the staging directory went, the link with it and not through it: {:?}",
        names_in(&projects)
    );

    // The workspace's tree is swapped as soon as its clone has finished, before its checkout.
    let project = adopt(&fixture, &sources, "repo", 214);
    attach(fixture.service(), &owner, project, source, 215).expect("the repository is bound");
    let target = outside.clone();
    let once = AtomicBool::new(false);
    fixture.interpose(
        Interposition::new(Arc::new(|_: &str, _: &Path, _: &Path| {})).and_after(Arc::new(
            move |described: &str, directory: &Path, _: &Path| {
                if described.starts_with("git clone") && !once.swap(true, Ordering::SeqCst) {
                    swap_for_link(&directory.join("tree"), &target);
                }
            },
        )),
    );
    let refusal = workspace_through(
        fixture.service(),
        project,
        through(environment, made_in, "ws"),
        false,
        216,
    )
    .expect_err("the workspace's checkout is refused for the same reason");
    assert!(refusal.to_string().contains("is a link"), "{refusal}");
    assert_eq!(
        names_in(&outside),
        untouched,
        "nothing was checked out there"
    );
    assert!(
        names_in(&workspaces).is_empty(),
        "{:?}",
        names_in(&workspaces)
    );
}

/// Runs `act` on the directory of the first Git child whose description starts with `describe`,
/// the moment that child has ended, then withdraws `location` and lets the service go on only once
/// the withdrawal has committed.
///
/// The withdrawal runs on another thread, as the owner's request would, in the window between an
/// invocation that was admitted and whatever the service reads next.
fn withdrawing_after<R>(
    fixture: &mut Fixture,
    describe: &'static str,
    act: impl Fn(&Path) + Send + Sync + 'static,
    location: ProjectLocationId,
    seed: u8,
    run: impl FnOnce(&Fixture) -> R,
) -> R {
    let (ask, asked) = std::sync::mpsc::channel::<()>();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let ask = Mutex::new(ask);
    let finished = Mutex::new(finished);
    let once = AtomicBool::new(false);
    fixture.interpose(
        Interposition::new(Arc::new(|_: &str, _: &Path, _: &Path| {})).and_after(Arc::new(
            move |described: &str, directory: &Path, _: &Path| {
                if described.starts_with(describe) && !once.swap(true, Ordering::SeqCst) {
                    act(directory);
                    let _ = ask.lock().expect("the channel").send(());
                    let _ = finished
                        .lock()
                        .expect("the channel")
                        .recv_timeout(Duration::from_secs(60));
                }
            },
        )),
    );
    let fixture = &*fixture;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            if asked.recv_timeout(Duration::from_secs(60)).is_ok() {
                withdraw(fixture.service(), location, seed);
                let _ = done.send(());
            }
        });
        run(fixture)
    })
}

#[test]
fn a_staged_tree_is_not_looked_at_once_its_location_is_withdrawn() {
    // The descent into the tree a clone made is a read through the destination's location, so it
    // asks that location first. Each clone below ends with its destination withdrawn and its tree
    // swapped for a link: the refusal is the withdrawal's rather than the link's, so the descent
    // was never made. The staging directory is kept and named with the reason, and nothing is
    // written through the link.
    let mut fixture = Fixture::create();
    let owner = TestOwner::default();
    let environment = fixture.environment_id();
    let projects = fixture.work().join("projects");
    let workspaces = fixture.work().join("workspaces");
    let sources = fixture.work().join("sources");
    let into = owner_location(
        &fixture,
        &owner,
        &projects,
        LocationPurpose::Destination,
        220,
    );
    let made_in = owner_location(
        &fixture,
        &owner,
        &workspaces,
        LocationPurpose::Destination,
        221,
    );
    let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 222);
    let upstream = ordinary_repository(fixture.work(), "upstream");
    git_raw(
        fixture.work(),
        [
            "clone",
            "--quiet",
            "--no-checkout",
            upstream.to_str().expect("a path in text"),
            "outside",
        ],
    );
    let outside = fixture.work().join("outside");
    let untouched = names_in(&outside);

    // A repository's clone.
    let target = outside.clone();
    let refusal = withdrawing_after(
        &mut fixture,
        "git clone",
        move |directory| swap_for_link(&directory.join("tree"), &target),
        into,
        223,
        |fixture| {
            clone_into(
                fixture.service(),
                through(environment, into, "cloned"),
                local_remote(&upstream),
                224,
            )
        },
    )
    .expect_err("nothing beneath the withdrawn location is read");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
    assert!(
        refusal
            .to_string()
            .contains(&format!("location {into} is not active")),
        "the refusal is the withdrawal's: {refusal}"
    );
    assert_eq!(
        names_in(&outside),
        untouched,
        "nothing went through the link"
    );
    let operation = fixture
        .service()
        .read_operation(ActionId::new(action("project.clone", 224).action_id))
        .expect("the operation reads");
    assert_eq!(operation.state, OperationState::Failed);
    let kept = names_in(&projects);
    assert_eq!(kept.len(), 1, "the staging directory is kept: {kept:?}");
    let detail = operation.detail.0.expect("the record says why");
    assert!(
        detail.contains(&projects.join(&kept[0]).display().to_string())
            && detail.contains(&format!("location {into} is not active")),
        "{detail}"
    );

    // A workspace's independent clone.
    let project = adopt(&fixture, &sources, "repo", 225);
    attach(fixture.service(), &owner, project, source, 226).expect("the repository is bound");
    let target = outside.clone();
    let refusal = withdrawing_after(
        &mut fixture,
        "git clone",
        move |directory| swap_for_link(&directory.join("tree"), &target),
        made_in,
        227,
        |fixture| {
            workspace_through(
                fixture.service(),
                project,
                through(environment, made_in, "ws"),
                false,
                228,
            )
        },
    )
    .expect_err("nothing beneath the withdrawn location is read");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{refusal}");
    assert!(
        refusal
            .to_string()
            .contains(&format!("location {made_in} is not active")),
        "the refusal is the withdrawal's: {refusal}"
    );
    assert_eq!(
        names_in(&outside),
        untouched,
        "nothing went through the link"
    );
    let kept = names_in(&workspaces);
    assert_eq!(kept.len(), 1, "the staging directory is kept: {kept:?}");
    let listed = fixture
        .service()
        .workspace_list(&WorkspaceListParams {
            environment_id: environment,
            project_repository_id: Nullable(Some(project)),
        })
        .expect("the workspaces list");
    let [workspace] = listed.workspaces.as_slice() else {
        panic!("one workspace was begun: {:?}", listed.workspaces);
    };
    assert_eq!(workspace.state, WorkspaceState::RemovalPending);
    let detail = workspace.detail.0.clone().expect("the record says why");
    assert!(
        detail.contains(&workspaces.join(&kept[0]).display().to_string())
            && detail.contains(&format!("location {made_in} is not active")),
        "{detail}"
    );
}

// ----- another mount grafted beneath a location --------------------------------------------------

/// The exit code the half inside a mount namespace uses to say the namespace would not mount.
#[cfg(target_os = "linux")]
const NOT_EXERCISED: i32 = 77;

/// Set in the environment of the copy of a test that runs inside a mount namespace.
#[cfg(target_os = "linux")]
const IN_NAMESPACE: &str = "KR_PROJECT_LOCATION_GRAFTS";

/// Another mount put at a directory: a disk image this account attaches on macOS, a bind mount
/// inside this account's own mount namespace on Linux. The case takes it off with
/// [`Self::remove`] before it ends.
///
/// Dropped without that, as when the case fails first, it still takes the mount off, and a
/// removal that fails then is reported rather than passed over: on macOS an image left attached
/// keeps its helper serving it, and that helper holds the volume the image lives on.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Graft {
    /// The disk image on macOS, and what is bound at `at` on Linux.
    source: std::path::PathBuf,
    at: std::path::PathBuf,
    removed: bool,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Graft {
    fn new(source: std::path::PathBuf, at: &Path) -> Self {
        Self {
            source,
            at: at.to_path_buf(),
            removed: false,
        }
    }

    /// Takes the mount off.
    ///
    /// # Errors
    ///
    /// Returns what [`take_off`] reports when the mount does not come off.
    fn remove(mut self) -> Result<(), String> {
        self.removed = true;
        take_off(&self.source, &self.at)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Drop for Graft {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        if let Err(report) = take_off(&self.source, &self.at) {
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

/// Takes the mount at `at` off: detaches the disk image `source` from it.
///
/// # Errors
///
/// Returns why it did not come off: what `hdiutil` said, the image and the mount point, and every
/// process `hdiutil info` still shows serving the image.
#[cfg(target_os = "macos")]
fn take_off(source: &Path, at: &Path) -> Result<(), String> {
    volumes::detach_attached(at).map_err(|said| {
        format!(
            "the disk image {} did not detach from {} ({said}); {}",
            source.display(),
            at.display(),
            serving(source)
        )
    })
}

/// Says which processes `hdiutil info` shows serving `image`, by number and name.
#[cfg(target_os = "macos")]
fn serving(image: &Path) -> String {
    // The listing names an image by its resolved path: the temporary directory is reached
    // through a link.
    let resolved = std::fs::canonicalize(image).unwrap_or_else(|_| image.to_path_buf());
    match std::process::Command::new("/usr/bin/hdiutil")
        .arg("info")
        .output()
    {
        Ok(output) if output.status.success() => described(&serving_in(
            &String::from_utf8_lossy(&output.stdout),
            &resolved,
        )),
        Ok(output) => format!("hdiutil info ended with {}", output.status),
        Err(error) => format!("hdiutil info could not be run: {error}"),
    }
}

/// The process of each attachment of `image` an `hdiutil info` listing shows, by number, in the
/// order the listing gives them.
#[cfg(target_os = "macos")]
fn serving_in(listing: &str, image: &Path) -> Vec<String> {
    let mut current = None;
    let mut processes = Vec::new();
    for line in listing.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "image-path" => current = Some(std::path::PathBuf::from(value.trim())),
            "process ID" if current.as_deref() == Some(image) => {
                processes.push(value.trim().to_owned());
            }
            _ => {}
        }
    }
    processes
}

/// Says which processes serve an image, each by number and by the name `ps` gives it.
#[cfg(target_os = "macos")]
fn described(processes: &[String]) -> String {
    if processes.is_empty() {
        return "hdiutil info shows no process serving it".to_owned();
    }
    let named: Vec<String> = processes
        .iter()
        .map(|pid| {
            let name = std::process::Command::new("/bin/ps")
                .args(["-o", "comm=", "-p", pid])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default();
            format!("{pid} ({name})")
        })
        .collect();
    format!(
        "hdiutil info shows it still served by process {}",
        named.join(", ")
    )
}

/// A report names the processes `hdiutil info` shows serving the image it is about, every
/// attachment of it and nothing another image has, each by number and by the name `ps` gives it.
#[cfg(target_os = "macos")]
#[test]
fn the_processes_serving_an_image_are_named_from_hdiutil_info() {
    let own = std::process::id().to_string();
    let listing = format!(
        "framework       : 683.160.3\n\
         ================================================\n\
         image-path      : /private/tmp/another.dmg\n\
         process ID      : 101\n\
         /dev/disk4s1\tGUID\t/private/tmp/another\n\
         ================================================\n\
         image-path      : /private/tmp/served.dmg\n\
         process ID      : {own}\n\
         /dev/disk5s1\tGUID\t/private/tmp/first\n\
         ================================================\n\
         image-path      : /private/tmp/served.dmg\n\
         process ID      : 303\n\
         /dev/disk6s1\tGUID\t/private/tmp/second\n"
    );
    assert_eq!(
        serving_in(&listing, Path::new("/private/tmp/served.dmg")),
        [own.clone(), "303".to_owned()],
        "both attachments of the image, and not the other image's"
    );
    assert!(serving_in(&listing, Path::new("/private/tmp/absent.dmg")).is_empty());
    let this_test = std::env::current_exe().expect("this test's own executable");
    let name = this_test
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    let said = described(std::slice::from_ref(&own));
    assert!(
        said.contains(&format!("{own} (")) && said.contains(&name),
        "the process is named by number and by name: {said}"
    );
    assert_eq!(described(&[]), "hdiutil info shows no process serving it");
}

/// Takes the mount at `at` off: the bind mount of `source` there, inside this namespace.
///
/// # Errors
///
/// Returns why it did not come off: what `umount` said, with what was bound and where.
#[cfg(target_os = "linux")]
fn take_off(source: &Path, at: &Path) -> Result<(), String> {
    let said = match std::process::Command::new("umount")
        .arg("-l")
        .arg(at)
        .output()
    {
        Ok(output) if output.status.success() => return Ok(()),
        Ok(output) => format!(
            "umount ended with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => format!("umount could not be run: {error}"),
    };
    Err(format!(
        "the bind mount of {} at {} did not come off ({said})",
        source.display(),
        at.display()
    ))
}

/// Takes a case's grafts off before it ends, every one of them, and fails the case with the
/// report of each that did not come off.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn take_off_all<const N: usize>(grafts: [Graft; N]) {
    let reports: Vec<String> = grafts
        .into_iter()
        .filter_map(|graft| graft.remove().err())
        .collect();
    assert!(reports.is_empty(), "{}", reports.join("; "));
}

/// A mount that does not come off is reported, naming what was mounted and where, rather than
/// passed over without a word. The removal here is of a mount point with nothing mounted on it,
/// which fails as any failed removal does.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_graft_that_does_not_come_off_is_reported_by_name() {
    let root = tempfile::tempdir().expect("a directory");
    let at = root.path().join("nothing-mounted");
    std::fs::create_dir(&at).expect("a mount point");
    let source = root.path().join("never-mounted");
    let report =
        take_off(&source, &at).expect_err("a mount point with nothing on it stays as it is");
    assert!(
        report.contains(&source.display().to_string())
            && report.contains(&at.display().to_string()),
        "the report names what was mounted and where: {report}"
    );
}

/// The same failure, met by a graft the case did not take off, fails the case with the report.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[should_panic(expected = "did not")]
fn a_graft_dropped_before_it_comes_off_fails_with_the_report() {
    let root = tempfile::tempdir().expect("a directory");
    let at = root.path().join("nothing-mounted");
    std::fs::create_dir(&at).expect("a mount point");
    drop(Graft::new(root.path().join("never-mounted"), &at));
}

/// Puts another mount at `at`, or returns `None` where this host will not.
#[cfg(target_os = "macos")]
fn graft(at: &Path, scratch: &Path) -> Option<Graft> {
    std::fs::create_dir_all(at).expect("the mount point");
    let name = at.file_name()?.to_string_lossy();
    let image = scratch.join(format!("graft-{name}.dmg"));
    let contents = volumes::never_indexed_contents(scratch, &format!("graft-{name}-contents"));
    let made = std::process::Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-size",
            "8m",
            "-fs",
            "HFS+",
            "-volname",
            "graft",
            "-format",
            "UDRW",
            "-quiet",
            "-srcfolder",
        ])
        .arg(&contents)
        .arg(&image)
        .status();
    if !made.is_ok_and(|status| status.success()) {
        return None;
    }
    let attached = std::process::Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-noverify",
            "-noautoopen",
            "-quiet",
            "-mountpoint",
        ])
        .arg(at)
        .arg(&image)
        .status();
    attached
        .is_ok_and(|status| status.success())
        .then(|| Graft::new(image, at))
}

/// Puts another mount at `at`, or returns `None` where this host will not.
#[cfg(target_os = "linux")]
fn graft(at: &Path, scratch: &Path) -> Option<Graft> {
    if at.is_file() {
        let source = scratch.join(format!("graft-{}", at.file_name()?.to_string_lossy()));
        std::fs::write(&source, b"*\n").expect("a file on the other side");
        return bind(&source, at);
    }
    std::fs::create_dir_all(at).expect("the mount point");
    let source = scratch.join(format!("graft-{}", at.file_name()?.to_string_lossy()));
    std::fs::create_dir_all(&source).expect("the tree to mount");
    bind(&source, at)
}

#[cfg(target_os = "linux")]
fn bind(source: &Path, at: &Path) -> Option<Graft> {
    std::process::Command::new("mount")
        .arg("--bind")
        .arg(source)
        .arg(at)
        .status()
        .is_ok_and(|status| status.success())
        .then(|| Graft::new(source.to_path_buf(), at))
}

/// Ends a case whose host would not put another mount inside the location, as a failure rather
/// than as a check that passed: on Linux the namespace's exit code, which the half outside it
/// turns into that failure, and on macOS the failure itself.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn no_graft_here() {
    #[cfg(target_os = "linux")]
    std::process::exit(NOT_EXERCISED);
    #[cfg(target_os = "macos")]
    panic!(
        "this host would not put another mount inside the location, so this check cannot run here"
    );
}

/// Runs `body` where this host can graft a mount beneath a location: on macOS directly, and on
/// Linux inside a mount namespace of this account's own. Some Linux distributions deny an
/// unprivileged account that namespace by default, so on Linux an ordinary run leaves these checks
/// out; run them with `--ignored` where the namespace is allowed. Where the host allows neither it
/// fails and says so, because a check that returned early would be counted as one that passed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn with_grafts(test: &str, body: fn()) {
    #[cfg(target_os = "macos")]
    {
        let _ = test;
        body();
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os(IN_NAMESPACE).is_some() {
            body();
            return;
        }
        let probe = std::process::Command::new("unshare")
            .args(["-r", "-m", "--", "true"])
            .output();
        let refused = match &probe {
            Ok(probe) if probe.status.success() => None,
            Ok(probe) => Some(String::from_utf8_lossy(&probe.stderr).trim().to_owned()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(refused) = refused {
            panic!(
                "this host does not give this account a mount namespace, so this check cannot \
                 run here: {refused}"
            );
        }
        let status = std::process::Command::new("unshare")
            .args(["-r", "-m", "--"])
            .arg(std::env::current_exe().expect("the test binary"))
            .args([
                "--exact",
                "--nocapture",
                "--test-threads=1",
                "--include-ignored",
                test,
            ])
            .env(IN_NAMESPACE, "1")
            .status()
            .expect("the test binary runs inside a mount namespace");
        assert_ne!(
            status.code(),
            Some(NOT_EXERCISED),
            "this namespace would not place a bind mount, so this check did not run"
        );
        assert!(
            status.success(),
            "the case inside the namespace failed: {status}"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "needs a mount namespace this account may create (`unshare -r -m`), which some Linux distributions deny an unprivileged account by default; run it with --ignored where one is allowed"
)]
fn bind_mount_and_cross_device_grafts_are_refused() {
    with_grafts("bind_mount_and_cross_device_grafts_are_refused", || {
        // A repository on another mount beneath a source location, a repository beneath it whose
        // object directory is another mount, and (where a file can be mounted over a file) a
        // pattern file that is another mount are each refused to the location before Git runs.
        let fixture = Fixture::create();
        let owner = TestOwner::default();
        let environment = fixture.environment_id();
        let sources = fixture.work().join("sources");
        let projects = fixture.work().join("projects");
        let scratch = fixture.work().join("scratch");
        std::fs::create_dir(&scratch).expect("a scratch directory");
        let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 220);
        let into = owner_location(
            &fixture,
            &owner,
            &projects,
            LocationPurpose::Destination,
            221,
        );

        let Some(grafted) = graft(&sources.join("grafted"), &scratch) else {
            return no_graft_here();
        };
        ordinary_repository(&sources.join("grafted"), "repo");
        let refusal = clone_into(
            fixture.service(),
            through(environment, into, "one"),
            beneath(source, "grafted/repo"),
            222,
        )
        .expect_err("a repository on another mount is not reached through the location");
        assert!(refusal.to_string().contains("mount"), "{refusal}");

        let metadata = ordinary_repository(&sources, "metadata");
        let Some(objects) = graft(&metadata.join(".git/objects"), &scratch) else {
            return no_graft_here();
        };
        let refusal = clone_into(
            fixture.service(),
            through(environment, into, "two"),
            beneath(source, "metadata"),
            223,
        )
        .expect_err("an object directory on another mount is not read through the location");
        assert!(refusal.to_string().contains("mount"), "{refusal}");

        #[cfg(target_os = "linux")]
        {
            let patterned = ordinary_repository(&sources, "patterned");
            std::fs::write(patterned.join(".git/info/exclude"), b"").expect("a pattern file");
            let Some(exclude) = graft(&patterned.join(".git/info/exclude"), &scratch) else {
                return no_graft_here();
            };
            let refusal = clone_into(
                fixture.service(),
                through(environment, into, "three"),
                beneath(source, "patterned"),
                224,
            )
            .expect_err("a pattern file on another mount refuses the repository");
            assert!(refusal.to_string().contains("info/exclude"), "{refusal}");
            take_off_all([exclude]);
        }
        assert!(
            names_in(&projects).is_empty(),
            "nothing was created: {:?}",
            names_in(&projects)
        );
        take_off_all([objects, grafted]);
    });
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "needs a mount namespace this account may create (`unshare -r -m`), which some Linux distributions deny an unprivileged account by default; run it with --ignored where one is allowed"
)]
fn recursive_removal_refuses_a_grafted_mount() {
    with_grafts("recursive_removal_refuses_a_grafted_mount", || {
        // A workspace made through a location is removed through that location's handle, and
        // the removal stops before another mount put inside its tree: nothing there is reached,
        // and the refusal says where it stopped.
        let fixture = Fixture::create();
        let owner = TestOwner::default();
        let environment = fixture.environment_id();
        let sources = fixture.work().join("sources");
        let workspaces = fixture.work().join("workspaces");
        let scratch = fixture.work().join("scratch");
        std::fs::create_dir(&scratch).expect("a scratch directory");
        let source = owner_location(&fixture, &owner, &sources, LocationPurpose::Source, 230);
        let made_in = owner_location(
            &fixture,
            &owner,
            &workspaces,
            LocationPurpose::Destination,
            231,
        );
        let project = adopt(&fixture, &sources, "repo", 232);
        attach(fixture.service(), &owner, project, source, 233).expect("the repository is bound");
        let made = workspace_through(
            fixture.service(),
            project,
            through(environment, made_in, "ws"),
            false,
            234,
        )
        .expect("the workspace is made")
        .workspace
        .0
        .expect("a workspace");
        let tree = workspaces.join("ws");
        let Some(grafted) = graft(&tree.join("grafted"), &scratch) else {
            return no_graft_here();
        };
        std::fs::write(tree.join("grafted/kept"), b"elsewhere\n").expect("a file over there");
        let refusal = fixture
            .service()
            .workspace_remove(
                &WorkspaceRemoveParams {
                    workspace_id: made.workspace_id,
                    retention: RetentionPolicy::RemoveRetained,
                    through_location_id: Nullable(None),
                },
                Some(&action("workspace.remove", 235)),
            )
            .expect_err("the removal stops before the other mount");
        assert!(refusal.to_string().contains("grafted"), "{refusal}");
        assert!(refusal.to_string().contains("mount"), "{refusal}");
        assert_eq!(
            std::fs::read(tree.join("grafted/kept")).expect("the file on the other mount"),
            b"elsewhere\n",
            "nothing on the other mount was reached"
        );
        take_off_all([grafted]);
    });
}

/// KR-REQ-09.07: an action kept under a word that a later build wrote is answered as an outcome
/// that is not known, with the word named; one kept under a defined code is answered as it was; and
/// text that is no code word is not copied into what is said.
#[test]
fn an_action_kept_under_a_word_no_build_here_defines_is_answered_as_an_outcome_not_known() {
    use kr_project::store::{ActionState, RetainedOutcome};
    let fixture = Fixture::create();
    let service = fixture.service();
    let actor = kr_protocol::ids::ActorId::new("local:1").expect("an actor");
    let digest = kr_protocol::scalars::Digest256::from_bytes([1; 32]);
    let journal = rusqlite::Connection::open(
        ProjectService::root_of(&fixture.host().environment())
            .join(kr_project::store::STORE_FILE_NAME),
    )
    .expect("the journal opens");
    let answer = |seed: u8, kept: &str| {
        let action = Uuid::from_bytes([seed; 16]);
        service
            .record_action(
                &actor,
                action,
                "workspace.create",
                digest,
                &RetainedOutcome::Error {
                    code: ErrorCode::InvalidArgument,
                    detail: "it was refused".to_owned(),
                },
            )
            .expect("the refusal is recorded");
        journal
            .execute(
                "UPDATE actions SET error_code = ?2 WHERE action_id = ?1",
                rusqlite::params![action.as_bytes().to_vec(), kept],
            )
            .expect("writes the kept code");
        match service
            .action_state(&actor, action, "workspace.create", digest)
            .expect("the record reads")
        {
            ActionState::Settled(RetainedOutcome::Error { code, detail }) => (code, detail),
            other => panic!("a kept failure is settled: {other:?}"),
        }
    };

    let (code, detail) = answer(1, "A_CODE_FROM_A_LATER_BUILD");
    assert_eq!(code, ErrorCode::OutcomeUnknown);
    assert!(detail.starts_with("it was refused"), "{detail}");
    assert!(detail.contains("A_CODE_FROM_A_LATER_BUILD"), "{detail}");

    // A repeat of that action is answered from the same record, never as a fresh refusal.
    let repeat = service.workspace_create(
        &actor,
        &WorkspaceCreateParams {
            project_repository_id: ProjectRepositoryId::new(Uuid::from_bytes([0x75; 16])),
            label: "a repeat".to_owned(),
            kind: WorkspaceKind::SharedExisting,
            isolation: Nullable(None),
            policy: InclusionPolicy {
                dirty_files: InclusionChoice::Include,
                untracked_files: InclusionChoice::Include,
                submodules: InclusionChoice::Exclude,
                binary_files: InclusionChoice::Exclude,
                generated_artefacts: InclusionChoice::Exclude,
            },
            base_revision: Nullable(None),
            base_change_set_id: Nullable(None),
            destination: Nullable(None),
            preview_only: false,
        },
        Some(&kr_project::store::Action {
            actor_id: actor.clone(),
            action_id: Uuid::from_bytes([1; 16]),
            method: "workspace.create".to_owned(),
            payload_digest: digest,
        }),
    );
    let refused = repeat.expect_err("the repeat is answered from the record");
    assert_eq!(refused.code(), ErrorCode::OutcomeUnknown);
    assert!(
        refused.to_string().contains("A_CODE_FROM_A_LATER_BUILD"),
        "{refused}"
    );

    let (code, detail) = answer(2, "PERMISSION_DENIED");
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert_eq!(detail, "it was refused");

    let (code, detail) = answer(3, "run `rm -rf ~` in /Users/someone\n");
    assert_eq!(code, ErrorCode::OutcomeUnknown);
    assert_eq!(detail, "it was refused");
}

/// Records a refusal for the `workspace.create` action `action`, then rewrites the code it is kept
/// under to `text` and drops the detail it was kept with, as a store that held only the text would
/// answer.
fn keep_under_text_with_no_detail(
    fixture: &Fixture,
    actor: &kr_protocol::ids::ActorId,
    action: Uuid,
    digest: kr_protocol::scalars::Digest256,
    text: &str,
) {
    fixture
        .service()
        .record_action(
            actor,
            action,
            "workspace.create",
            digest,
            &kr_project::store::RetainedOutcome::Error {
                code: ErrorCode::InvalidArgument,
                detail: "it was refused".to_owned(),
            },
        )
        .expect("the refusal is recorded");
    rusqlite::Connection::open(
        ProjectService::root_of(&fixture.host().environment())
            .join(kr_project::store::STORE_FILE_NAME),
    )
    .expect("the journal opens")
    .execute(
        "UPDATE actions SET error_code = ?2, error_detail = NULL WHERE action_id = ?1",
        rusqlite::params![action.as_bytes().to_vec(), text],
    )
    .expect("writes the text and drops the detail");
}

/// KR-REQ-09.07: an action kept under text that is no code word, with no detail kept, is settled as
/// an outcome that is not known. What it says names the action and holds none of the text.
#[test]
fn an_action_kept_under_text_that_is_no_code_names_the_action_and_not_the_text() {
    use kr_project::store::{ActionState, RetainedOutcome};
    let fixture = Fixture::create();
    let actor = kr_protocol::ids::ActorId::new("local:1").expect("an actor");
    let digest = kr_protocol::scalars::Digest256::from_bytes([1; 32]);
    let action = Uuid::from_bytes([4; 16]);
    keep_under_text_with_no_detail(
        &fixture,
        &actor,
        action,
        digest,
        "run `rm -rf ~` in /Users/someone\n",
    );

    let settled = fixture
        .service()
        .action_state(&actor, action, "workspace.create", digest)
        .expect("the record reads");
    let ActionState::Settled(RetainedOutcome::Error { code, detail }) = settled else {
        panic!("a kept failure is settled: {settled:?}");
    };
    assert_eq!(code, ErrorCode::OutcomeUnknown);
    assert!(detail.contains(&format!("action {action}")), "{detail}");
    assert!(!detail.contains("rm -rf"), "{detail}");
    assert!(!detail.contains("/Users/someone"), "{detail}");
}

/// KR-REQ-09.07: the repeat of a workspace create whose action is kept under text that is no code
/// word, with no detail kept, is answered as an outcome that is not known. What it says names the
/// action and holds none of the text.
#[test]
fn the_repeat_of_a_workspace_create_kept_under_text_that_is_no_code_names_the_action_and_not_the_text()
 {
    let fixture = Fixture::create();
    let actor = kr_protocol::ids::ActorId::new("local:1").expect("an actor");
    let digest = kr_protocol::scalars::Digest256::from_bytes([1; 32]);
    let action = Uuid::from_bytes([5; 16]);
    keep_under_text_with_no_detail(
        &fixture,
        &actor,
        action,
        digest,
        "run `rm -rf ~` in /Users/someone\n",
    );

    let refused = fixture
        .service()
        .workspace_create(
            &actor,
            &WorkspaceCreateParams {
                project_repository_id: ProjectRepositoryId::new(Uuid::from_bytes([0x75; 16])),
                label: "a repeat".to_owned(),
                kind: WorkspaceKind::SharedExisting,
                isolation: Nullable(None),
                policy: InclusionPolicy {
                    dirty_files: InclusionChoice::Include,
                    untracked_files: InclusionChoice::Include,
                    submodules: InclusionChoice::Exclude,
                    binary_files: InclusionChoice::Exclude,
                    generated_artefacts: InclusionChoice::Exclude,
                },
                base_revision: Nullable(None),
                base_change_set_id: Nullable(None),
                destination: Nullable(None),
                preview_only: false,
            },
            Some(&kr_project::store::Action {
                actor_id: actor.clone(),
                action_id: action,
                method: "workspace.create".to_owned(),
                payload_digest: digest,
            }),
        )
        .expect_err("the repeat is answered from the record");
    assert_eq!(refused.code(), ErrorCode::OutcomeUnknown);
    let said = refused.to_string();
    assert!(said.contains(&format!("action {action}")), "{said}");
    assert!(!said.contains("rm -rf"), "{said}");
    assert!(!said.contains("/Users/someone"), "{said}");
}
