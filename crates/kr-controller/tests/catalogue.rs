//! The two plugin method groups, as the control daemon serves them.
//!
//! The catalogue's own rules are the runtime crate's and are tested there. What this covers is the
//! daemon's half: that both groups reach the module at all, that every method in them has one
//! exhaustive generated authority entry, that a request for another environment is refused before
//! anything is read, and that the answers carry the checks section 23 names for those two rows.

use std::path::Path;

use std::sync::Arc;

use kr_controller::catalogue::{Admission, CatalogueModule, TestingPoint};
use kr_controller::sharing::{ConfirmedAction, ExactAction, OwnerConfirmations};
use kr_plugin_catalogue::{
    Authority, CapabilityCeiling, CatalogueError, CatalogueResult, Effect, Enrolment, Owner,
    RepositoryId, RepositoryKind,
};
use kr_protocol::actor::ActorIngress;
use kr_protocol::catalogue as wire;
use kr_protocol::confirmation::{CatalogueTrustPlan, PluginGrantPlan, PluginInstallPlan};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ActionWindowId, ActorId, EnvironmentId, PluginId, RepositoryGeneration, RequestId,
};
use kr_protocol::method::{Method, MethodName, MethodVersion};
use kr_protocol::pairing::{ConfirmationChannel, OwnerConfirmationProof, SensitiveAction};
use kr_protocol::scalars::{Digest256, DurationMs, Nullable, U64};

/// Where the copied development generation lives inside this checkout.
fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/catalogue/development")
}

/// Puts the adapters an organisation's policy allows in force on the module, as the daemon does
/// when a policy moves, and says whether that changed what was in force.
#[cfg(unix)]
async fn put_allowed(
    module: &CatalogueModule,
    allowed: Option<std::collections::BTreeSet<PluginId>>,
) -> bool {
    module
        .put_allowed_adapters(
            || allowed.clone(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .await
        .expect("put")
}

struct Host {
    module: CatalogueModule,
    environment_id: EnvironmentId,
    working: std::path::PathBuf,
    _working_temp: tempfile::TempDir,
    ceremony: Ceremony,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    fn confirmations(&self) -> &dyn OwnerConfirmations {
        &self.ceremony
    }
}

/// This host's clock, derived the way the daemon derives its own.
///
/// A fixed boot value would make every confirmation built here look like one from another boot.
/// A test that lets a confirmation expire moves the clock on rather than waiting two minutes.
#[derive(Debug, Default)]
struct Clock {
    ahead_ms: Arc<std::sync::atomic::AtomicU64>,
}

impl Clock {
    fn ahead(&self) -> u64 {
        self.ahead_ms.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_pairing::platform::PairingClock for Clock {
    fn monotonic_ms(&self) -> u64 {
        kr_ipc::clock::SharedClock::boot_elapsed_ms(&kr_ipc::clock::SystemSharedClock)
            + self.ahead()
    }

    fn boot_identity(&self) -> kr_pairing::platform::BootIdentity {
        let value = kr_ipc::identity::boot_identity()
            .map(|identity| identity.value.as_slice().to_vec())
            .unwrap_or_default();
        kr_pairing::platform::BootIdentity(kr_cbor::sha256(&value))
    }

    fn wall_clock_ms(&self) -> u64 {
        kr_ipc::now_ms().get() + self.ahead()
    }
}

/// The owner's ceremony, as a host that has an enrolled owner signer runs it.
///
/// This is the real acceptance: the challenge is issued and recorded here, the proof is signed by
/// the enrolled key, and the ledger consumes it exactly once. Nothing in these tests asserts a
/// confirmation by writing one down.
struct Ceremony {
    owner: kr_crypto::keys::AuthorisationKeyPair,
    ledger: std::sync::Mutex<kr_pairing::confirm::ConfirmationLedger>,
    clock: Clock,
    device_id: kr_protocol::ids::DeviceId,
    endpoint_id: kr_protocol::scalars::EndpointKey,
    /// A step of a test's own, run once just after this host accepts a confirmation: after the
    /// daemon built what the owner confirmed, and before the change it confirms holds anything.
    after_accept: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The proofs an owner device answered challenges with and nothing has spent yet, as a host
    /// holds them beside its ledger.
    recorded: std::sync::Mutex<Vec<OwnerConfirmationProof>>,
}

impl Ceremony {
    fn new() -> Self {
        Self {
            owner: kr_crypto::keys::AuthorisationKeyPair::generate().expect("an owner key"),
            ledger: std::sync::Mutex::new(kr_pairing::confirm::ConfirmationLedger::new()),
            clock: Clock::default(),
            device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
            endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([7u8; 32]),
            after_accept: std::sync::Mutex::new(None),
            recorded: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Issues a challenge for one action and has the owner's device answer it, leaving the answer
    /// with this host to be spent by the request that repeats the action with no proof.
    fn record(&self, action: SensitiveAction, digest: Digest256) {
        let proof = self.approve(action, digest);
        self.recorded.lock().expect("the answers").push(proof);
    }

    /// Issues a challenge for one action and signs it, as the owner's device does.
    fn approve(&self, action: SensitiveAction, digest: Digest256) -> OwnerConfirmationProof {
        let request = kr_pairing::confirm::request_confirmation(
            &self.clock,
            action,
            digest,
            None,
            std::collections::BTreeSet::new(),
            self.device_id,
            self.endpoint_id,
        )
        .expect("a challenge");
        self.ledger
            .lock()
            .expect("the ledger")
            .issue(&request, &self.clock);
        kr_pairing::confirm::sign_confirmation(
            &self.owner,
            &request,
            ConfirmationChannel::OwnerDevicePresence,
        )
        .expect("a proof")
    }
}

impl OwnerConfirmations for Ceremony {
    fn accept(
        &self,
        what: &ExactAction<'_>,
        proof: &OwnerConfirmationProof,
    ) -> kr_controller::Result<ConfirmedAction> {
        let accepted = ConfirmedAction::verify(
            &kr_pairing::confirm::ConfirmationExpectation {
                action: what.action,
                action_digest: what.digest,
                host_device_id: self.device_id,
                host_endpoint_id: self.endpoint_id,
                destination_keys: what.destination,
                destination_rights: what.rights,
            },
            &mut self.ledger.lock().expect("the ledger"),
            &self.clock,
            &proof.request,
            proof,
            &kr_pairing::confirm::Verifier::Key(*self.owner.public()),
            kr_pairing::confirm::HostEnrolment::Enrolled,
        );
        let then = self.after_accept.lock().expect("the step").take();
        if let Some(then) = then {
            then();
        }
        accepted
    }

    fn accept_recorded(&self, what: &ExactAction<'_>) -> kr_controller::Result<ConfirmedAction> {
        let proof = {
            let mut recorded = self.recorded.lock().expect("the answers");
            let position = recorded.iter().position(|proof| {
                proof.request.action == what.action && proof.request.action_digest == what.digest
            });
            position.map(|position| recorded.remove(position))
        };
        match proof {
            Some(proof) => self.accept(what, &proof),
            None => Err(kr_controller::ControllerError::Refused {
                code: ErrorCode::OwnerConfirmationRequired,
                detail: "this action needs a fresh owner confirmation naming it".to_owned(),
            }),
        }
    }

    fn host_device_id(&self) -> kr_protocol::ids::DeviceId {
        self.device_id
    }

    fn clock(&self) -> &(dyn kr_pairing::platform::PairingClock + Sync) {
        &self.clock
    }
}

/// Opens a daemon-hosted catalogue over a copy of the published development generation.
///
/// The generation is copied onto the internal disk before anything opens it, so nothing this test
/// starts reads a path on the workspace volume.
fn host() -> Host {
    host_with_temp(kr_ipc::testing::TempHost::create())
}

fn legacy_temp() -> kr_ipc::testing::TempHost {
    let temp = kr_ipc::testing::TempHost::create();
    let directory = temp.environment().state_dir().join("catalogue");
    std::fs::create_dir_all(&directory).expect("catalogue directory");
    drop(
        kr_plugin_catalogue::db::Db::open_as_an_older_release(&directory, 2)
            .expect("legacy catalogue"),
    );
    temp
}

fn host_with_temp(temp: kr_ipc::testing::TempHost) -> Host {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let module = CatalogueModule::open(
        &environment,
        &kr_controller::config::Outbound::Direct,
        Arc::new(kr_plugin_catalogue::UnboundBroker),
        kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
        None,
        None,
    )
    .expect("an openable catalogue");
    let working_temp = tempfile::tempdir().expect("a temporary directory");
    let working = working_temp.path().join("development");
    copy_tree(&fixture(), &working);
    Host {
        _temp: temp,
        module,
        environment_id,
        working,
        _working_temp: working_temp,
        ceremony: Ceremony::new(),
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a destination");
    let mut stack = vec![from.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path).expect("readable").flatten() {
            let source = entry.path();
            if source.is_dir() {
                stack.push(source);
                continue;
            }
            let relative = source.strip_prefix(from).expect("inside the tree");
            let destination = to.join(relative);
            std::fs::create_dir_all(destination.parent().expect("a parent")).expect("writable");
            std::fs::copy(&source, &destination).expect("copyable");
        }
    }
}

fn directory_url(path: &Path) -> String {
    let absolute = std::fs::canonicalize(path).expect("an existing directory");
    url::Url::from_directory_path(absolute)
        .expect("an absolute path")
        .to_string()
}

fn request<T: serde::Serialize>(method: Method, params: &T) -> Request {
    Request {
        request_id: RequestId::new(1),
        method: MethodName::new(method.as_str()).expect("a registered method"),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(params).expect("serialisable"),
    }
}

fn mutation<T: serde::Serialize>(
    method: Method,
    environment_id: EnvironmentId,
    params: &T,
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(1),
        method: MethodName::new(method.as_str()).expect("a registered method"),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id,
            session_id: Nullable::null(),
            session_epoch: Nullable::null(),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::from_typed(&serde_json::json!({})).expect("serialisable"),
        action_window_id: ActionWindowId::new("test-window").expect("a window identifier"),
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::from_typed(params).expect("serialisable"),
    }
}

fn ok<T: kr_protocol::wire::WireMessage>(frame: ControlFrame) -> T {
    match frame {
        ControlFrame::Response(response) => match response.outcome {
            Outcome::Ok(value) => value.to_typed().expect("a readable result"),
            Outcome::Error(error) => panic!("refused: {error:?}"),
        },
        other => panic!("not a response: {other:?}"),
    }
}

fn refusal(frame: ControlFrame) -> kr_protocol::error::ProtocolError {
    match frame {
        ControlFrame::Response(response) => match response.outcome {
            Outcome::Error(error) => error,
            Outcome::Ok(value) => panic!("answered instead of refusing: {value:?}"),
        },
        other => panic!("not a response: {other:?}"),
    }
}

fn budgets() -> wire::CatalogueBudgets {
    let defaults = kr_plugin_sdk::limits::RepositoryBudgets::defaults();
    wire::CatalogueBudgets {
        metadata_bytes: defaults.metadata_bytes,
        metadata_entries: defaults.metadata_entries,
        retained_generations: defaults.retained_generations,
        retained_metadata_bytes: defaults.retained_metadata_bytes,
        payload_cache_bytes: defaults.payload_cache_bytes,
        full_offline_mirror: false,
    }
}

fn add_params(host: &Host) -> wire::CatalogueAddParams {
    add_params_for(host, "development", Vec::new())
}

/// The parameters that enrol the development generation as `catalogue_id`, permitting `ceiling`
/// beyond the default, with the owner's confirmation of that enrolment.
fn add_params_for(
    host: &Host,
    catalogue_id: &str,
    ceiling: Vec<String>,
) -> wire::CatalogueAddParams {
    use base64::Engine as _;
    let root = std::fs::read(host.working.join("root.json")).expect("a trust root");
    confirmed(
        host,
        wire::CatalogueAddParams {
            environment_id: host.environment_id,
            catalogue_id: catalogue_id.to_owned(),
            kind: wire::CatalogueKind::Local,
            metadata_url: directory_url(&host.working.join("metadata")),
            targets_url: directory_url(&host.working.join("targets")),
            root: base64::engine::general_purpose::STANDARD.encode(&root),
            budgets: budgets(),
            ceiling,
            owner_confirmation: Nullable::null(),
        },
    )
}

/// `params` with the owner's confirmation of exactly what they name: this repository, its kind
/// and locations, this root, its budgets and this ceiling. The client builds the plan the host
/// will build, which is what makes the digests agree, so a request changed after this is a
/// request nobody confirmed.
fn confirmed(host: &Host, mut params: wire::CatalogueAddParams) -> wire::CatalogueAddParams {
    let digest = wire_trust_plan(&params).action_digest().expect("a digest");
    params.owner_confirmation = Nullable::some(
        host.ceremony
            .approve(SensitiveAction::TrustRepositoryRoot, digest),
    );
    params
}

/// The parameters of a `plugin.grant`, with the owner's confirmation of that exact grant.
fn grant_params(host: &Host, package_digest: &str, grant: Vec<String>) -> wire::PluginGrantParams {
    let digest = PluginGrantPlan {
        environment_id: host.environment_id,
        plugin_id: plugin(),
        version: "0.1.0".to_owned(),
        package_digest: package_digest.to_owned(),
        grant: grant.iter().cloned().collect(),
    }
    .action_digest()
    .expect("a digest");
    wire::PluginGrantParams {
        environment_id: host.environment_id,
        plugin_id: plugin(),
        package_digest: package_digest.to_owned(),
        grant,
        owner_confirmation: host
            .ceremony
            .approve(SensitiveAction::GrantExecutableCapability, digest),
    }
}

fn plugin() -> PluginId {
    PluginId::new("kalareach/example-declarative").expect("a valid plugin identifier")
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-23.28: the catalogue group
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_23_28_the_catalogue_group_adds_syncs_pins_lists_and_removes() {
    let host = host();

    let added: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params(&host),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(added.catalogue.catalogue_id, "development");
    assert_eq!(
        added.catalogue.generation,
        Nullable(None),
        "nothing is synced yet"
    );
    assert_eq!(
        added.catalogue.ceiling.len(),
        3,
        "a new enrolment gets the default ceiling and no more"
    );

    let synced: wire::CatalogueSyncResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueSync,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(synced.generation.get(), 1);
    assert_eq!(synced.entries, U64::new(7));
    assert_eq!(synced.mirrored_payloads, U64::new(0));

    let listed: wire::CatalogueListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::CatalogueList,
                &wire::CatalogueListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    assert_eq!(listed.catalogues.len(), 1);
    let summary = &listed.catalogues[0];
    assert_eq!(
        summary.generation,
        Nullable(Some(RepositoryGeneration::new(1)))
    );
    assert_eq!(summary.entries, U64::new(7));
    assert_eq!(summary.budgets.metadata_bytes.get(), 64 * 1024 * 1024);
    assert_eq!(summary.budgets.metadata_entries.get(), 100_000);
    assert_eq!(summary.budgets.retained_generations.get(), 2);
    assert_eq!(
        summary.budgets.retained_metadata_bytes.get(),
        128 * 1024 * 1024
    );
    assert_eq!(
        summary.budgets.payload_cache_bytes.get(),
        1024 * 1024 * 1024
    );
    assert!(!summary.budgets.full_offline_mirror);
    assert_eq!(
        summary.root_digest.len(),
        64,
        "the adopted root is named by its digest"
    );

    let pinned: wire::CataloguePinResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CataloguePin,
                host.environment_id,
                &wire::CataloguePinParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                    generation: Nullable(Some(RepositoryGeneration::new(1))),
                },
            ),
            Method::CataloguePin,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(
        pinned.catalogue.pinned_generation,
        Nullable(Some(RepositoryGeneration::new(1)))
    );

    // A pin that names a generation this host is not on is refused.
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::CataloguePin,
                    host.environment_id,
                    &wire::CataloguePinParams {
                        environment_id: host.environment_id,
                        catalogue_id: "development".to_owned(),
                        generation: Nullable(Some(RepositoryGeneration::new(9))),
                    },
                ),
                Method::CataloguePin,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument);

    let removed: wire::CatalogueRemoveResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueRemove,
                host.environment_id,
                &wire::CatalogueRemoveParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueRemove,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(removed.catalogue_id, "development");
    assert!(removed.installed_packages.is_empty());
}

#[tokio::test]
async fn kr_req_23_28_a_second_enrolment_of_one_root_is_refused() {
    let host = host();
    let params = add_params(&host);
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(Method::CatalogueAdd, host.environment_id, &params),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let params2 = add_params(&host);
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, &params2),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(refused.message.contains("already enrolled"), "{refused:?}");
}

#[tokio::test]
async fn a_request_for_another_environment_is_refused_before_anything_is_read() {
    let host = host();
    let other = EnvironmentId::new(kr_ipc::new_uuid());
    let refused = refusal(
        host.module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::CatalogueList,
                    &wire::CatalogueListParams {
                        environment_id: other,
                    },
                ),
                None,
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(refused.message.contains("owns environment"), "{refused:?}");
}

#[tokio::test]
async fn a_location_that_is_a_version_control_branch_is_refused() {
    let host = host();
    let mut params = add_params(&host);
    params.metadata_url = "git+https://example.invalid/plugins.git".to_owned();
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, &params),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::RepositoryUntrusted);
    assert!(
        refused.message.contains("never update authority"),
        "{refused:?}"
    );
}

/// A catalogue whose budgets would keep no generation at all is refused at enrolment: a repository
/// keeps at least the generation it is on.
#[tokio::test]
async fn a_catalogue_that_would_keep_no_generation_is_refused() {
    let host = host();
    let mut params = add_params(&host);
    params.budgets.retained_generations = U64::new(0);
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, &params),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(
        refused.message.contains("at least one generation"),
        "{refused:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-23.29: the plugin group
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_23_29_the_plugin_group_installs_enables_pins_reads_and_removes() {
    let host = host();
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params(&host),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let _: wire::CatalogueSyncResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueSync,
            Some(host.confirmations()),
        )
        .await);

    let digest = {
        let catalogue = host.module.catalogue().lock().await;
        let id = kr_plugin_catalogue::RepositoryId::new("development").expect("a valid identifier");
        let index = catalogue.index(&id).expect("an activated index");
        index
            .find(
                &plugin(),
                &kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version"),
            )
            .expect("the example package")
            .manifest_digest
            .to_string()
    };

    // A hash the caller did not read is refused: pinning and rollback are on immutable hashes.
    let wrong = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &wire::PluginInstallParams {
                        environment_id: host.environment_id,
                        catalogue_id: "development".to_owned(),
                        plugin_id: plugin(),
                        version: "0.1.0".to_owned(),
                        package_digest: "0".repeat(64),
                        grant: Vec::new(),
                        owner_confirmation: Nullable::null(),
                    },
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(wrong.code, ErrorCode::AttachmentIntegrity);

    let unconfirmed = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &wire::PluginInstallParams {
                        environment_id: host.environment_id,
                        catalogue_id: "development".to_owned(),
                        plugin_id: plugin(),
                        version: "0.1.0".to_owned(),
                        package_digest: digest.clone(),
                        grant: vec!["native_bridge.install".to_owned()],
                        owner_confirmation: Nullable::null(),
                    },
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await,
    );
    // Installing carries no owner confirmation, so no installation grants a native bridge, and
    // this package does not ask for one either.
    assert_eq!(
        unconfirmed.code,
        ErrorCode::PluginGrantRequired,
        "{unconfirmed:?}"
    );

    let installed: wire::PluginInstallResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginInstall,
                host.environment_id,
                &wire::PluginInstallParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                    plugin_id: plugin(),
                    version: "0.1.0".to_owned(),
                    package_digest: digest.clone(),
                    grant: Vec::new(),
                    owner_confirmation: Nullable::null(),
                },
            ),
            Method::PluginInstall,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(installed.plugin.package_digest, digest);
    assert!(!installed.plugin.enabled, "installing does not enable");
    assert!(!installed.plugin.revoked);
    assert!(
        installed.capabilities.iter().all(|grant| grant.permitted),
        "the example package is inside the default ceiling"
    );

    let enabled: wire::PluginEnableResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginEnable,
                host.environment_id,
                &wire::PluginEnableParams {
                    environment_id: host.environment_id,
                    plugin_id: plugin(),
                },
            ),
            Method::PluginEnable,
            Some(host.confirmations()),
        )
        .await);
    assert!(enabled.plugin.enabled);

    let pinned: wire::PluginPinResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginPin,
                host.environment_id,
                &wire::PluginPinParams {
                    environment_id: host.environment_id,
                    plugin_id: plugin(),
                    package_digest: Nullable(Some(digest.clone())),
                },
            ),
            Method::PluginPin,
            Some(host.confirmations()),
        )
        .await);
    assert!(pinned.plugin.pinned);

    let listed: wire::PluginListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::PluginList,
                &wire::PluginListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    assert_eq!(listed.plugins.len(), 1);
    assert_eq!(listed.plugins[0].catalogue_id, "development");
    assert_eq!(listed.plugins[0].live_bindings, Nullable::null());

    let capabilities: wire::PluginCapabilitiesResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::PluginCapabilities,
                &wire::PluginCapabilitiesParams {
                    environment_id: host.environment_id,
                    plugin_id: plugin(),
                },
            ),
            None,
        )
        .await);
    assert_eq!(capabilities.plugin.package_digest, digest);
    assert!(!capabilities.capabilities.is_empty());
    assert_eq!(
        capabilities.capabilities.len(),
        capabilities.evidence.len(),
        "every requested capability has an answer"
    );
    for record in &capabilities.evidence {
        assert_eq!(
            record.package_digest, digest,
            "evidence names the exact package hash it is about"
        );
        assert_ne!(
            record.state,
            wire::PluginCapabilityState::QualifiedAvailable,
            "nothing on this host has probed anything"
        );
        assert!(
            record.disabled_reason.0.is_some(),
            "an unusable state carries a reason a person reads"
        );
        assert!(!record.invalidated_by.is_empty());
    }

    // A capability the repository's ceiling does not reach is refused, by name.
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::PluginGrant,
                    host.environment_id,
                    &grant_params(
                        &host,
                        &installed.plugin.package_digest,
                        vec!["filesystem.write".to_owned()],
                    ),
                ),
                Method::PluginGrant,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(refused.message.contains("filesystem.write"), "{refused:?}");

    let disabled: wire::PluginEnableResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginDisable,
                host.environment_id,
                &wire::PluginEnableParams {
                    environment_id: host.environment_id,
                    plugin_id: plugin(),
                },
            ),
            Method::PluginDisable,
            Some(host.confirmations()),
        )
        .await);
    assert!(!disabled.plugin.enabled);

    let removed: wire::PluginRemoveResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginRemove,
                host.environment_id,
                &wire::PluginRemoveParams {
                    environment_id: host.environment_id,
                    plugin_id: plugin(),
                },
            ),
            Method::PluginRemove,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(removed.plugin_id, plugin());
    assert_eq!(removed.affected_bindings, Nullable::null());
}

#[tokio::test]
async fn kr_req_23_29_removing_a_catalogue_does_not_uninstall_what_came_from_it() {
    let host = host();
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params(&host),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let _: wire::CatalogueSyncResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueSync,
            Some(host.confirmations()),
        )
        .await);
    let digest = {
        let catalogue = host.module.catalogue().lock().await;
        let id = kr_plugin_catalogue::RepositoryId::new("development").expect("a valid identifier");
        catalogue
            .index(&id)
            .expect("activated")
            .find(
                &plugin(),
                &kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version"),
            )
            .expect("the example package")
            .manifest_digest
            .to_string()
    };
    let _: wire::PluginInstallResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginInstall,
                host.environment_id,
                &wire::PluginInstallParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                    plugin_id: plugin(),
                    version: "0.1.0".to_owned(),
                    package_digest: digest,
                    grant: Vec::new(),
                    owner_confirmation: Nullable::null(),
                },
            ),
            Method::PluginInstall,
            Some(host.confirmations()),
        )
        .await);

    let removed: wire::CatalogueRemoveResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueRemove,
                host.environment_id,
                &wire::CatalogueRemoveParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueRemove,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(removed.installed_packages, vec![plugin()]);

    let listed: wire::PluginListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::PluginList,
                &wire::PluginListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    assert_eq!(
        listed.plugins.len(),
        1,
        "the package is still installed, on the hash it was installed at"
    );
}

// ---------------------------------------------------------------------------------------------
// Through the daemon's own endpoint
// ---------------------------------------------------------------------------------------------

/// A supervisor that starts nothing. No worker is needed to enrol a catalogue.
#[derive(Debug)]
struct NoWorkers;

impl kr_controller::supervision::WorkerSupervisor for NoWorkers {
    fn start(
        &self,
        _launch: &kr_controller::supervision::WorkerLaunch,
    ) -> kr_controller::supervision::LaunchOutcome {
        kr_controller::supervision::LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

/// Both groups reach the catalogue through the daemon's own admission, not only through the
/// module. A method the envelope check does not know about is refused before it is dispatched, and
/// nothing that drives the module directly would notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_groups_reach_the_catalogue_through_the_daemon() {
    use kr_crypto::store::{StoreSelection, open_store_in};
    use kr_protocol::local::LocalClientKind;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let secrets = environment.secrets_dir();
    let build = kr_protocol::ids::BuildId::new("kr-test/0").expect("a build identifier");
    let controller =
        kr_controller::service::Controller::start(kr_controller::service::ControllerSetup {
            paths: environment.clone(),
            environment_id,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
            identity: Box::new(move || {
                let store = open_store_in(&secrets).expect("a secret store");
                Ok(kr_ipc::verify::ControllerIdentity::open(
                    store.store.as_ref(),
                    environment_id,
                    false,
                )
                .expect("an identity"))
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(NoWorkers),
            worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
            build_id: build.clone(),
            release: "0".to_owned(),
            shell_packages: None,
        })
        .await
        .expect("the daemon starts");
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
    let _serving =
        kr_ipc::testing::Serving::spawn(std::sync::Arc::clone(&controller).serve_clients(listener));

    let mut client = kr_ipc::client::LocalClient::connect(&endpoint, LocalClientKind::Cli, build)
        .await
        .expect("connects");

    // A read reaches the module and answers.
    let listed: wire::CatalogueListResult = client
        .request(
            Method::CatalogueList,
            &wire::CatalogueListParams { environment_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("and is answered")
        .to_typed()
        .expect("a readable result");
    assert!(listed.catalogues.is_empty());

    // And so does a mutation: what this proves is that the envelope check admits it, which is the
    // one thing driving the module directly cannot show. The catalogue itself answers, naming the
    // repository nobody enrolled rather than the method nobody serves.
    let target = ActionTarget {
        environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let sync = client
        .compose(
            Method::CatalogueSync,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &wire::CatalogueSyncParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
        )
        .await
        .expect("a mutation this client can send");
    let submitted_at = kr_ipc::now_ms().get();
    let refused = client
        .repeat(&sync)
        .await
        .expect("the call reaches the daemon")
        .expect_err("nothing is enrolled yet");
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");

    // The receipt keeps the deadline the daemon accepted the action under: the earliest of the
    // window and the requested lifetime, and never nothing. A resubmission is answered from the
    // receipt and moves nothing in it.
    let first = read_receipt(&mut client, sync.action_id).await;
    let deadline = first
        .receipt
        .accepted_deadline_ms
        .0
        .expect("the deadline the action was accepted under")
        .get();
    assert!(
        deadline > submitted_at
            && deadline <= kr_ipc::now_ms().get() + kr_protocol::limits::DEFAULT_MUTATION_TTL.get(),
        "{deadline} is inside the lifetime asked for at {submitted_at}"
    );
    let again = client
        .repeat(&sync)
        .await
        .expect("the call reaches the daemon")
        .expect_err("answered from the receipt");
    assert_eq!(again, refused);
    assert_eq!(
        read_receipt(&mut client, sync.action_id).await.receipt,
        first.receipt,
        "a resubmission changes nothing in the receipt"
    );

    // `catalogue.add` reaches the module too, and stops at the owner's ceremony. This daemon has
    // no enrolled owner signer, and section 10 does not let the caller's operating-system identity
    // stand in for one.
    let working_temp = tempfile::tempdir().expect("a temporary directory");
    let working = working_temp.path().join("development");
    copy_tree(&fixture(), &working);
    let ceremony = Ceremony::new();
    let params = {
        use base64::Engine as _;
        let root = std::fs::read(working.join("root.json")).expect("a trust root");
        wire::CatalogueAddParams {
            environment_id,
            catalogue_id: "development".to_owned(),
            kind: wire::CatalogueKind::Local,
            metadata_url: directory_url(&working.join("metadata")),
            targets_url: directory_url(&working.join("targets")),
            root: base64::engine::general_purpose::STANDARD.encode(&root),
            budgets: budgets(),
            ceiling: Vec::new(),
            owner_confirmation: Nullable::some(ceremony.approve(
                SensitiveAction::TrustRepositoryRoot,
                Digest256::from_bytes([0u8; 32]),
            )),
        }
    };
    let refused = client
        .mutate(
            Method::CatalogueAdd,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("this host has no owner to confirm with");
    assert_eq!(refused.code, ErrorCode::HostNotConfigured, "{refused:?}");
    assert!(
        refused.message.contains("owner") && refused.message.contains("select a network"),
        "the refusal names the ceremony and the network selection: {refused:?}"
    );

    let listed: wire::PluginListResult = client
        .request(
            Method::PluginList,
            &wire::PluginListParams { environment_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("and is answered")
        .to_typed()
        .expect("a readable result");
    assert!(listed.plugins.is_empty());

    // What a restarted daemon opens reads the same receipt: the deadline is recorded with the
    // claim, not derived again from whatever admits the next request.
    let reopened = CatalogueModule::open(
        &environment,
        &kr_controller::config::Outbound::Direct,
        Arc::new(kr_plugin_catalogue::UnboundBroker),
        kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
        None,
        None,
    )
    .expect("the catalogue reopens");
    let restarted = reopened
        .action_read(&first.receipt.actor_id, sync.action_id)
        .await
        .expect("readable")
        .expect("the receipt survives");
    assert_eq!(restarted.receipt, first.receipt);
}

/// A daemon seeds its catalogue only when it is asked to: the control is a daemon started as the
/// binary starts a debug build with no `--seed`, which lists no catalogue; asked, it seeds the
/// generation compiled into this build on a build that trusts it, and tells its cadence the
/// admissions moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_seeds_its_catalogue_only_when_it_is_asked_to() {
    use kr_crypto::store::{StoreSelection, open_store_in};
    use kr_protocol::local::LocalClientKind;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let secrets = environment.secrets_dir();
    let build = kr_protocol::ids::BuildId::new("kr-test/0").expect("a build identifier");
    let controller =
        kr_controller::service::Controller::start(kr_controller::service::ControllerSetup {
            paths: environment.clone(),
            environment_id,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
            identity: Box::new(move || {
                let store = open_store_in(&secrets).expect("a secret store");
                Ok(kr_ipc::verify::ControllerIdentity::open(
                    store.store.as_ref(),
                    environment_id,
                    false,
                )
                .expect("an identity"))
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(NoWorkers),
            worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
            build_id: build.clone(),
            release: "0".to_owned(),
            shell_packages: None,
        })
        .await
        .expect("the daemon starts");
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
    let _serving =
        kr_ipc::testing::Serving::spawn(std::sync::Arc::clone(&controller).serve_clients(listener));
    let mut client = kr_ipc::client::LocalClient::connect(&endpoint, LocalClientKind::Cli, build)
        .await
        .expect("connects");
    async fn list(
        client: &mut kr_ipc::client::LocalClient,
        environment_id: EnvironmentId,
    ) -> Vec<wire::CatalogueSummary> {
        let listed: wire::CatalogueListResult = client
            .request(
                Method::CatalogueList,
                &wire::CatalogueListParams { environment_id },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("and is answered")
            .to_typed()
            .expect("a readable result");
        listed.catalogues
    }

    assert!(
        list(&mut client, environment_id).await.is_empty(),
        "a daemon that is not asked to seed lists no catalogue"
    );

    // A test build of this program has the tester feature only if its command line names it.
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("the bundle compiled in");
    let passes = controller.passes_asked();
    let outcome = controller.seed_catalogue(&bundle).await;

    if bundle.trust().permit(bundle.highest_root()).is_ok() {
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert_eq!(
            outcome.installed.len(),
            bundle.packages().len(),
            "{}",
            outcome.report()
        );
        let catalogues = list(&mut client, environment_id).await;
        assert_eq!(catalogues.len(), 1);
        assert_eq!(catalogues[0].catalogue_id, "official");
        assert!(
            controller.passes_asked() > passes,
            "the cadence was told the admissions moved"
        );
    } else {
        // The build refuses this root and writes nothing.
        assert!(outcome.installed.is_empty(), "{}", outcome.report());
        assert!(list(&mut client, environment_id).await.is_empty());
    }
}

/// Reads one action's receipt through `action.read`.
async fn read_receipt(
    client: &mut kr_ipc::client::LocalClient,
    action_id: ActionId,
) -> kr_protocol::receipt::ActionReadResult {
    client
        .request(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("and is answered")
        .to_typed()
        .expect("a readable receipt")
}

/// An admission refusal reaches the caller as the class the daemon decided.
///
/// A withdrawn registration and a storage failure are different answers, and the adapter between
/// the daemon's admission and the catalogue's own vocabulary must not flatten them: somebody told
/// to ask for authority when the disk is what failed will do the wrong thing about it.
#[tokio::test]
async fn an_admission_refusal_keeps_the_class_the_daemon_decided() {
    let host = host();
    let actor = ActorId::new("kr:actor:test").expect("a valid actor");

    // The catalogue has to be enrolled, so the refusal comes from the admission inside the
    // effect rather than from the repository being absent.
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params(&host),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);

    for code in [ErrorCode::StorageUnavailable, ErrorCode::PermissionDenied] {
        // Every early check admits the action. The refusal is the daemon's answer at the
        // commit, inside the runtime, after the catalogue's lock and the repository's, which is
        // where the adapter between the daemon's vocabulary and the catalogue's own sits.
        let admission = Arc::new(RefusedAtCommit::new(code));
        let mutation = mutation(
            Method::CatalogueSync,
            host.environment_id,
            &wire::CatalogueSyncParams {
                environment_id: host.environment_id,
                catalogue_id: "development".to_owned(),
            },
        );
        let refused = refusal(
            host.module
                .write_frame(
                    &actor,
                    &mutation,
                    Method::CatalogueSync,
                    Some(host.confirmations()),
                    admission.clone(),
                    None,
                )
                .await,
        );
        assert!(
            admission.commits.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "the refusal came from the commit inside the catalogue"
        );
        assert_eq!(refused.code, code, "{refused:?}");
        assert!(
            refused.message.contains("the daemon's own answer"),
            "the refusal carries what the daemon said: {refused:?}"
        );

        // The receipt says the same thing to a resubmission, and says it was refused rather than
        // unknown: nothing was committed.
        let retained = refusal(
            host.module
                .retained(&actor, &mutation, Method::CatalogueSync)
                .await
                .expect("a receipt")
                .into_answer_for_test(),
        );
        assert_eq!(retained, refused);
        let read = host
            .module
            .action_read(&actor, mutation.action_id)
            .await
            .expect("readable")
            .expect("a receipt");
        assert_eq!(
            read.receipt.state,
            kr_protocol::receipt::ReceiptState::Refused
        );
    }
}

/// An admission whose early checks pass and whose commit refuses, with the daemon's own code.
struct RefusedAtCommit {
    code: ErrorCode,
    commits: std::sync::atomic::AtomicUsize,
}

impl RefusedAtCommit {
    fn new(code: ErrorCode) -> Self {
        Self {
            code,
            commits: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl Authority for RefusedAtCommit {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        _effect: &Effect,
        _commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.commits
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(CatalogueError::Refused(
            kr_protocol::error::ProtocolError::new(self.code, "the daemon's own answer"),
        ))
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

impl Admission for RefusedAtCommit {
    fn accepted_deadline_ms(&self) -> Option<u64> {
        None
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        Authority::check(self)
    }
}

/// An admission whose first check already fails, as a lapsed window does.
struct Lapsed;

impl Admission for Lapsed {
    fn accepted_deadline_ms(&self) -> Option<u64> {
        None
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        Authority::check(self)
    }
}

impl Authority for Lapsed {
    fn check(&self) -> CatalogueResult<()> {
        Err(CatalogueError::Refused(
            kr_protocol::error::ProtocolError::new(ErrorCode::PermissionDenied, "window expired"),
        ))
    }

    fn commit(
        &self,
        _effect: &Effect,
        _commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.check()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

#[test]
fn a_catalogue_mutation_names_an_environment_and_never_a_session() {
    let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
    let params = wire::CatalogueSyncParams {
        environment_id,
        catalogue_id: "development".to_owned(),
    };
    let mut named = mutation(Method::CatalogueSync, environment_id, &params);
    assert!(CatalogueModule::check_subject(Method::CatalogueSync, &named).is_ok());

    // A target that names a session is a receipt against something the effect never touched.
    named.target.session_id = Nullable(Some(kr_protocol::ids::SessionId::new(kr_ipc::new_uuid())));
    assert!(CatalogueModule::check_subject(Method::CatalogueSync, &named).is_err());

    // And the envelope and the parameters have to name one environment.
    let elsewhere = mutation(
        Method::CatalogueSync,
        EnvironmentId::new(kr_ipc::new_uuid()),
        &params,
    );
    assert!(CatalogueModule::check_subject(Method::CatalogueSync, &elsewhere).is_err());
}

// ---------------------------------------------------------------------------------------------
// The generated authority table
// ---------------------------------------------------------------------------------------------

/// KR-REQ-23.28 and KR-REQ-23.29: each of the thirteen catalogue and plugin methods has one
/// authority entry that this daemon serves, names a resource selector, and requires `host.manage`
/// wherever the entry classes the method as a write; a new trust root is always confirmed by the
/// owner, and a catalogue sync only where it would enlarge trust.
///
/// For 23.28 the part shown is the `host.manage` requirement of the catalogue's writes, always
/// required and not conditional, and the owner's confirmation: always for a new root, and for
/// `catalogue.sync` only where it would enlarge authority (`WhenEnlargingAuthority`). The case
/// holds `catalogue.add`, `catalogue.sync`, `catalogue.pin` and `catalogue.remove` to be writes.
/// For 23.29 it is the `host.manage` requirement of the changing plugin methods, always required:
/// the case holds `plugin.install`, `plugin.remove`, `plugin.pin`, `plugin.enable`,
/// `plugin.disable` and `plugin.grant` to be writes. Not shown here: `host.manage` on a read such
/// as `catalogue.list`, what makes a sync enlarge authority, the repository's root, generation and
/// budget, the package hash, repository ceiling, environment and binding checks, or scoped read
/// authority for capability queries.
#[test]
fn kr_req_23_28_and_23_29_every_method_has_one_exhaustive_authority_entry() {
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::{
        AuthorityDecision, ConfirmationRequirement, EffectClass, RequiredAuthority, RequiredRight,
        RightCondition,
    };
    use kr_protocol::method::{MethodGroup, decide};
    use kr_protocol::rights::ActionRight;

    let mut seen = 0usize;
    for entry in kr_protocol::method::REGISTRY {
        if !matches!(
            entry.group,
            MethodGroup::PluginCatalogues | MethodGroup::Plugins
        ) {
            continue;
        }
        seen += 1;
        assert!(
            CatalogueModule::serves(entry.method),
            "{} is in the group and the daemon does not serve it",
            entry.name
        );
        let local = decide(entry.name, MethodVersion::V1, ActorIngress::LocalIpc);
        let listed = if entry.method == Method::PluginSetup {
            assert!(matches!(
                local,
                AuthorityDecision::Denied(kr_protocol::authority::DenialReason::ForbiddenIngress {
                    ingress: ActorIngress::LocalIpc
                })
            ));
            decide(entry.name, MethodVersion::V1, ActorIngress::PairedDevice)
        } else {
            local
        };
        let AuthorityDecision::Listed(listed) = listed else {
            panic!("{} is not listed", entry.name);
        };
        assert_eq!(listed.name, entry.name);
        assert!(
            !listed.resource_selectors.is_empty(),
            "{} names no resource selector",
            entry.name
        );
        if listed.effect == EffectClass::Write {
            assert!(
                listed.required_rights.iter().any(|required| matches!(
                    required,
                    RequiredRight {
                        authority: RequiredAuthority::Right {
                            right: ActionRight::HostManage
                        },
                        when: RightCondition::Always,
                    }
                )),
                "{} changes something without always requiring host.manage",
                entry.name
            );
        }
    }
    assert_eq!(seen, 14, "five catalogue methods and nine plugin methods");

    // The methods that change the host are writes, so the check above reaches them: the
    // catalogue's four and the plugins' six.
    for name in [
        "catalogue.add",
        "catalogue.sync",
        "catalogue.pin",
        "catalogue.remove",
        "plugin.install",
        "plugin.remove",
        "plugin.pin",
        "plugin.enable",
        "plugin.disable",
        "plugin.grant",
    ] {
        let AuthorityDecision::Listed(listed) =
            decide(name, MethodVersion::V1, ActorIngress::LocalIpc)
        else {
            panic!("{name} is not listed");
        };
        assert_eq!(listed.effect, EffectClass::Write, "{name} changes the host");
    }

    // A new trust root always needs the owner; a sync needs one only when it would enlarge.
    let add = kr_protocol::method::REGISTRY
        .iter()
        .find(|entry| entry.name == "catalogue.add")
        .expect("registered");
    assert_eq!(add.confirmation, ConfirmationRequirement::Always);
    let sync = kr_protocol::method::REGISTRY
        .iter()
        .find(|entry| entry.name == "catalogue.sync")
        .expect("registered");
    assert_eq!(
        sync.confirmation,
        ConfirmationRequirement::WhenEnlargingAuthority
    );
    let grant = kr_protocol::method::REGISTRY
        .iter()
        .find(|entry| entry.name == "plugin.grant")
        .expect("registered");
    assert_eq!(grant.confirmation, ConfirmationRequirement::Always);
}

#[tokio::test]
async fn catalogue_mutations_are_retained_and_prevent_duplicate_execution() {
    let host = host();
    let actor = ActorId::new("kr:actor:test").expect("valid actor");
    let action_id = ActionId::new(kr_ipc::new_uuid());

    let params = add_params(&host);
    let mut req = mutation(Method::CatalogueAdd, host.environment_id, &params);
    req.action_id = action_id;

    // First execution succeeds.
    let outcome1 = host
        .module
        .write_frame(
            &actor,
            &req,
            Method::CatalogueAdd,
            Some(host.confirmations()),
            Arc::new(Owner::acting()),
            None,
        )
        .await;
    let added1: wire::CatalogueAddResult = ok(outcome1);
    assert_eq!(added1.catalogue.catalogue_id, "development");

    // Repeating the same mutation with the same action_id returns the retained result.
    let outcome2 = host
        .module
        .write_frame(
            &actor,
            &req,
            Method::CatalogueAdd,
            Some(host.confirmations()),
            Arc::new(Owner::acting()),
            None,
        )
        .await;
    let added2: wire::CatalogueAddResult = ok(outcome2);
    assert_eq!(added2.catalogue.catalogue_id, "development");

    // The receipt belongs to the actor that submitted the action. Owning the identifier is not
    // authority: another actor asking about the same action is told nothing.
    let read = host
        .module
        .action_read(&actor, action_id)
        .await
        .expect("readable")
        .expect("the actor's own receipt");
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Applied
    );
    let other = ActorId::new("kr:actor:other").expect("valid actor");
    assert!(
        host.module
            .action_read(&other, action_id)
            .await
            .expect("readable")
            .is_none(),
        "another actor's action is not disclosed"
    );

    // Retained lookup via module.retained(...) returns the frame directly.
    let retained = host
        .module
        .retained(&actor, &req, Method::CatalogueAdd)
        .await
        .expect("retained frame exists")
        .into_answer_for_test();
    let added3: wire::CatalogueAddResult = ok(retained);
    assert_eq!(added3.catalogue.catalogue_id, "development");

    // Reusing the same action_id with different parameters produces IdConflict.
    let mut different_params = params.clone();
    different_params.catalogue_id = "other".to_owned();
    let mut conflicting_req =
        mutation(Method::CatalogueAdd, host.environment_id, &different_params);
    conflicting_req.action_id = action_id;

    let conflict = refusal(
        host.module
            .write_frame(
                &actor,
                &conflicting_req,
                Method::CatalogueAdd,
                Some(host.confirmations()),
                Arc::new(Owner::acting()),
                None,
            )
            .await,
    );
    assert_eq!(conflict.code, ErrorCode::IdConflict);

    // Admission failure refuses the mutation before any effect occurs.
    let fresh_action = ActionId::new(kr_ipc::new_uuid());
    let mut req_expired = mutation(
        Method::CataloguePin,
        host.environment_id,
        &wire::CataloguePinParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            generation: Nullable(Some(RepositoryGeneration::new(1))),
        },
    );
    req_expired.action_id = fresh_action;

    let expired = refusal(
        host.module
            .write_frame(
                &actor,
                &req_expired,
                Method::CataloguePin,
                None,
                Arc::new(Lapsed),
                None,
            )
            .await,
    );
    assert_eq!(expired.code, ErrorCode::PermissionDenied);
}

// ---------------------------------------------------------------------------------------------
// A terminal's confirmed methods: the recorded answer, and a host off the network
// ---------------------------------------------------------------------------------------------

/// KR-REQ-07.47: a `catalogue.add` that presents no proof spends, once, the answer an owner device
/// recorded for exactly this enrolment; without one it is refused as needing the owner, and an
/// answer recorded for another enrolment is not spent on it.
///
/// KR-REQ-02.09, the part about trusting a new repository root: `catalogue.add` enrols a root, and
/// without an answer for exactly that enrolment it is refused with `OwnerConfirmationRequired`.
#[tokio::test]
async fn a_catalogue_add_with_no_proof_spends_the_answer_recorded_for_exactly_it() {
    let host = host();
    let mut asked = add_params(&host);
    let confirmed_digest = {
        let with_proof = add_params(&host);
        let plan = wire_trust_plan(&with_proof);
        plan.action_digest().expect("a digest")
    };
    asked.owner_confirmation = Nullable::null();
    async fn send(host: &Host, params: &wire::CatalogueAddParams) -> ControlFrame {
        host.module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, params),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await
    }

    // Control: no answer recorded.
    let refused = refusal(send(&host, &asked).await);
    assert_eq!(
        refused.code,
        ErrorCode::OwnerConfirmationRequired,
        "{refused:?}"
    );

    // An answer for another enrolment is not this one's.
    host.ceremony.record(
        SensitiveAction::TrustRepositoryRoot,
        Digest256::from_bytes([9u8; 32]),
    );
    let refused = refusal(send(&host, &asked).await);
    assert_eq!(
        refused.code,
        ErrorCode::OwnerConfirmationRequired,
        "{refused:?}"
    );

    host.ceremony
        .record(SensitiveAction::TrustRepositoryRoot, confirmed_digest);
    let added: wire::CatalogueAddResult = ok(send(&host, &asked).await);
    assert_eq!(added.catalogue.catalogue_id, "development");
}

/// The plan an enrolment request's confirmation covers, as the daemon builds it.
fn wire_trust_plan(params: &wire::CatalogueAddParams) -> CatalogueTrustPlan {
    use base64::Engine as _;
    let root = base64::engine::general_purpose::STANDARD
        .decode(&params.root)
        .expect("a root");
    let enrolment = Enrolment::new(
        RepositoryId::new(&params.catalogue_id).expect("an identifier"),
        RepositoryKind::Local,
        url::Url::parse(&params.metadata_url).expect("a location"),
        url::Url::parse(&params.targets_url).expect("a location"),
        root,
        kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrolment");
    CatalogueTrustPlan::of_request(
        params,
        enrolment.root_digest().to_string(),
        enrolment
            .root_key_ids()
            .expect("a readable root")
            .into_iter()
            .collect(),
    )
}

/// KR-REQ-07.47, KR-REQ-10.52: on a host that is not on the network a confirmed catalogue method
/// answers `HOST_NOT_CONFIGURED`, naming the network selection, with a proof and without one: it
/// has no owner device to ask, and falling back to the caller's own identity is what section 10
/// forbids. The control is the same request on a host that has the ceremony.
#[tokio::test]
async fn a_confirmed_method_off_the_network_answers_host_not_configured() {
    let host = host();
    let with_proof = add_params(&host);
    let mut without_proof = add_params(&host);
    without_proof.owner_confirmation = Nullable::null();
    for params in [&with_proof, &without_proof] {
        let refused = refusal(
            host.module
                .write_frame_admitted(
                    &mutation(Method::CatalogueAdd, host.environment_id, params),
                    Method::CatalogueAdd,
                    None,
                )
                .await,
        );
        assert_eq!(refused.code, ErrorCode::HostNotConfigured, "{refused:?}");
        assert!(
            refused.message.contains("select a network"),
            "the answer names the setup: {refused:?}"
        );
    }
    assert!(
        host.module
            .catalogue()
            .lock()
            .await
            .repositories()
            .expect("readable")
            .is_empty(),
        "nothing was enrolled"
    );

    // Control: the host that has the ceremony adopts the root.
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(Method::CatalogueAdd, host.environment_id, &with_proof),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
}

// ---------------------------------------------------------------------------------------------
// The disable policy a host starts with
// ---------------------------------------------------------------------------------------------

/// KR-REQ-25.22: the disable policy a host's configuration decides is recorded when the catalogue
/// opens, in the commit that raises the admission revision with it, so the first snapshot computed
/// carries it. Opening without one leaves the policy recorded, the same policy raises nothing,
/// another one raises the revision, and a record that cannot be read is replaced by the one the
/// configuration decides.
#[tokio::test(flavor = "multi_thread")]
async fn the_startup_policy_is_recorded_before_the_first_snapshot_is_computed() {
    use kr_protocol::admission::RevocationPolicy::{
        DisableAtNextAdmission, DisableAtOnce, WarnOnly,
    };
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let open = |policy| {
        CatalogueModule::open(
            &environment,
            &kr_controller::config::Outbound::Direct,
            Arc::new(kr_plugin_catalogue::UnboundBroker),
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            policy,
            None,
        )
        .expect("an openable catalogue")
    };
    let deadline = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);

    let module = open(None);
    let before = module
        .admission_revision_within(deadline())
        .await
        .expect("a revision");
    module
        .snapshot_within(&[], deadline())
        .await
        .expect("computed");
    assert_eq!(module.policies_carried(), [WarnOnly]);
    drop(module);

    let module = open(Some(DisableAtOnce));
    let named = module
        .admission_revision_within(deadline())
        .await
        .expect("a revision");
    assert!(
        named > before,
        "the policy moved the revision: {named} {before}"
    );
    assert_eq!(module.disable_policy_in_force().await, Ok(DisableAtOnce));
    let first = module
        .snapshot_within(&[], deadline())
        .await
        .expect("computed");
    assert_eq!(first.policy, DisableAtOnce);
    assert_eq!(
        module.policies_carried(),
        [DisableAtOnce],
        "no snapshot was computed before the policy was in force"
    );
    drop(module);

    // The same policy, and no policy at all, leave what is recorded and the revision as they are.
    for policy in [Some(DisableAtOnce), None] {
        let module = open(policy);
        assert_eq!(module.disable_policy_in_force().await, Ok(DisableAtOnce));
        assert_eq!(
            module.admission_revision_within(deadline()).await,
            Ok(named),
            "{policy:?}"
        );
    }

    // Another policy replaces it and moves the revision.
    let module = open(Some(WarnOnly));
    assert_eq!(module.disable_policy_in_force().await, Ok(WarnOnly));
    assert!(
        module
            .admission_revision_within(deadline())
            .await
            .expect("a revision")
            > named
    );
    drop(module);

    // A record that cannot be read is what the configuration's policy replaces.
    let database = environment
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    rusqlite::Connection::open(database)
        .expect("the catalogue's records")
        .execute(
            "INSERT INTO settings (name, value) VALUES ('disable_policy', 'not a policy')
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            [],
        )
        .expect("the damaged record");
    let module = open(None);
    assert!(module.disable_policy_in_force().await.is_err());
    drop(module);
    let module = open(Some(DisableAtNextAdmission));
    assert_eq!(
        module.disable_policy_in_force().await,
        Ok(DisableAtNextAdmission)
    );
}

/// KR-REQ-25.22: recording the policy when the catalogue opens forgets no release a worker that
/// outlived the last daemon may still hold. A commit forgets the releases an installation left
/// once no worker holds them, and a daemon that has not counted its workers yet cannot say that,
/// so its bridge says a worker is pending until it has. The control is the same commit once the
/// workers are counted, which forgets what none of them holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_recorded_at_open_forgets_no_release_a_surviving_worker_may_hold() {
    use kr_controller::catalogue::bridge::WorkerBridge;
    use kr_protocol::admission::RevocationPolicy::{DisableAtOnce, WarnOnly};
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let open = |broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>, policy| {
        CatalogueModule::open(
            &environment,
            &kr_controller::config::Outbound::Direct,
            broker,
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            policy,
            None,
        )
        .expect("an openable catalogue")
    };
    // The records exist, and hold a release an upgrade left while a worker may still bind it.
    drop(open(Arc::new(kr_plugin_catalogue::UnboundBroker), None));
    let database = environment
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    let retired = || -> i64 {
        rusqlite::Connection::open(&database)
            .expect("the catalogue's records")
            .query_row("SELECT COUNT(*) FROM retired_releases", [], |row| {
                row.get(0)
            })
            .expect("a count")
    };
    rusqlite::Connection::open(&database)
        .expect("the catalogue's records")
        .execute(
            "INSERT INTO retired_releases
                 (environment_id, plugin_id, package_digest, enrolment_key, repository_id, cap)
             VALUES (?1, 'kalareach/claude-code', ?2, ?3, 'development', '[]')",
            rusqlite::params![
                temp.environment_id().to_string(),
                kr_plugin_sdk::digest::PayloadDigest::of(b"a release").to_string(),
                kr_plugin_catalogue::EnrolmentKey::generate()
                    .expect("a key")
                    .as_str(),
            ],
        )
        .expect("a retired release");
    assert_eq!(retired(), 1);

    let bridge = Arc::new(WorkerBridge::new(
        kr_protocol::ids::ControllerGeneration::new(1),
    ));
    let module = open(bridge.clone(), Some(DisableAtOnce));
    assert_eq!(module.disable_policy_in_force().await, Ok(DisableAtOnce));
    assert_eq!(
        retired(),
        1,
        "a daemon that has not counted its workers forgets nothing"
    );

    bridge.members_known();
    assert_eq!(module.put_disable_policy_in_force(WarnOnly).await, Ok(true));
    assert_eq!(
        retired(),
        0,
        "with the workers counted, what none holds is forgotten"
    );
}

// ---------------------------------------------------------------------------------------------
// A disk error is a disk error in every answer
// ---------------------------------------------------------------------------------------------

/// A package check that stalls holds its snapshot to the bound and nothing else: the snapshot is
/// refused as busy by then, and the catalogue answers other work while the check is still held.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_package_check_holds_its_snapshot_and_not_the_catalogue() {
    let host = host();
    let _ = installed(&host).await;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    host.module.at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks {
            let _ = released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(std::time::Duration::from_secs(60));
        }
    });
    let bound = std::time::Duration::from_millis(300);
    let started = tokio::time::Instant::now();
    let stalled = host.module.snapshot_within(&[], started + bound).await;
    let waited = started.elapsed();
    assert_eq!(
        stalled.map(|_| ()).map_err(|error| error.code),
        Err(ErrorCode::ResourceUnavailable)
    );
    assert!(waited < bound * 4, "{waited:?}");
    let revision = host
        .module
        .admission_revision_within(tokio::time::Instant::now() + bound)
        .await;
    assert!(revision.is_ok(), "the catalogue answers: {revision:?}");
    let listed: wire::PluginListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::PluginList,
                &wire::PluginListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    assert_eq!(listed.plugins.len(), 1);
    drop(release);
}

/// A read of the records that stalls once the catalogue is held holds the cadence and a refresh
/// no longer than their bound: each is refused as busy by then, while the read is still held.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_records_read_holds_the_cadence_no_longer_than_its_bound() {
    let host = host();
    let _ = installed(&host).await;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    host.module.at_testing_point(move |point| {
        if point == TestingPoint::Records {
            let _ = released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(std::time::Duration::from_secs(60));
        }
    });
    let bound = std::time::Duration::from_millis(300);
    let started = tokio::time::Instant::now();
    let installed = host.module.installed_within(started + bound).await;
    let waited = started.elapsed();
    assert_eq!(
        installed.map(|_| ()).map_err(|error| error.code),
        Err(ErrorCode::ResourceUnavailable)
    );
    assert!(waited < bound * 4, "{waited:?}");
    drop(release);
    let later = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    assert!(host.module.installed_within(later).await.is_ok());
    assert!(host.module.admission_revision_within(later).await.is_ok());
}

/// The doctor's evidence names each enrolled repository with the generation it activated, its
/// entries and what its metadata costs.
#[tokio::test]
async fn the_doctor_evidence_names_each_enrolled_repository() {
    let host = host();
    let before = host
        .module
        .evidence_within(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
        .await
        .expect("readable");
    assert!(before.is_empty(), "nothing enrolled: {before:?}");
    let _ = synchronised(&host).await;
    let evidence = host
        .module
        .evidence_within(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
        .await
        .expect("readable");
    assert_eq!(evidence.len(), 1, "{evidence:?}");
    let repository = &evidence[0];
    assert_eq!(repository.name, "development");
    assert!(repository.generation >= 1, "{repository:?}");
    assert!(repository.metadata_entries >= 1, "{repository:?}");
    assert!(repository.metadata_bytes > 0, "{repository:?}");
    assert!(!repository.degraded, "{repository:?}");
}

/// The configured enrolment budgets bound what `catalogue.add` may ask for: a request above one is
/// refused by name and enrols nothing, and an allowance configured above an SDK default (metadata
/// above 64 MiB, a full mirror) admits a request within it.
#[tokio::test]
async fn the_configured_budgets_bound_what_an_enrolment_may_ask_for() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    const MIB: u64 = 1024 * 1024;
    let host = host();
    let defaults = EnrolmentBudgets::default();
    let add = |params: wire::CatalogueAddParams| {
        let host = &host;
        async move {
            host.module
                .write_frame_admitted(
                    &mutation(Method::CatalogueAdd, host.environment_id, &params),
                    Method::CatalogueAdd,
                    Some(host.confirmations()),
                )
                .await
        }
    };
    let listed = || async {
        let listed: wire::CatalogueListResult = ok(host
            .module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::CatalogueList,
                    &wire::CatalogueListParams {
                        environment_id: host.environment_id,
                    },
                ),
                None,
            )
            .await);
        listed.catalogues.len()
    };

    host.module
        .put_budgets_in_force(EnrolmentBudgets {
            metadata_bytes: MIB,
            ..defaults
        })
        .await
        .expect("in force");
    let refused = refusal(add(add_params(&host)).await);
    assert_eq!(refused.code, ErrorCode::QuotaExceeded, "{refused:?}");
    assert!(refused.message.contains("metadata_bytes"), "{refused:?}");
    assert_eq!(listed().await, 0, "nothing enrolled");

    host.module
        .put_budgets_in_force(EnrolmentBudgets {
            full_offline_mirror: false,
            ..defaults
        })
        .await
        .expect("in force");
    let mut mirror = add_params(&host);
    mirror.budgets.full_offline_mirror = true;
    let refused = refusal(add(confirmed(&host, mirror)).await);
    assert!(
        refused.message.contains("full_offline_mirror"),
        "{refused:?}"
    );
    assert_eq!(listed().await, 0, "nothing enrolled");

    host.module
        .put_budgets_in_force(EnrolmentBudgets {
            metadata_bytes: 128 * MIB,
            retained_metadata_bytes: 256 * MIB,
            full_offline_mirror: true,
            ..defaults
        })
        .await
        .expect("in force");
    let mut wide = add_params(&host);
    wide.budgets.metadata_bytes = U64::new(100 * MIB);
    wide.budgets.retained_metadata_bytes = U64::new(200 * MIB);
    wide.budgets.full_offline_mirror = true;
    let _: wire::CatalogueAddResult = ok(add(confirmed(&host, wide)).await);
    assert_eq!(listed().await, 1);
}

/// KR-REQ-07.47: `catalogue.list` reports the budgets a repository enrolled now may ask for: what
/// this host's configuration allows, which is what it holds when it has accepted a document and
/// goes on holding when a later one cannot be used. A client that adds a repository asks for what
/// this says, so its request is not refused for a number the host never offered.
#[tokio::test]
async fn catalogue_list_reports_the_budgets_a_new_enrolment_may_ask_for() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    let host = host();
    let listed = || async {
        let listed: wire::CatalogueListResult = ok(host
            .module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::CatalogueList,
                    &wire::CatalogueListParams {
                        environment_id: host.environment_id,
                    },
                ),
                None,
            )
            .await);
        listed.enrolment_budgets
    };
    let wire_of = |budgets: EnrolmentBudgets| wire::CatalogueBudgets {
        metadata_bytes: U64::new(budgets.metadata_bytes),
        metadata_entries: U64::new(budgets.metadata_entries),
        retained_generations: U64::new(budgets.retained_generations),
        retained_metadata_bytes: U64::new(budgets.retained_metadata_bytes),
        payload_cache_bytes: U64::new(budgets.cached_payload_bytes),
        full_offline_mirror: budgets.full_offline_mirror,
    };
    assert_eq!(listed().await, wire_of(EnrolmentBudgets::default()));

    let narrowed = EnrolmentBudgets {
        metadata_bytes: 32 * 1024 * 1024,
        metadata_entries: 50_000,
        retained_generations: 1,
        retained_metadata_bytes: 32 * 1024 * 1024,
        cached_payload_bytes: 512 * 1024 * 1024,
        full_offline_mirror: false,
        ..EnrolmentBudgets::default()
    };
    host.module
        .put_budgets_in_force(narrowed)
        .await
        .expect("in force");
    assert_eq!(
        listed().await,
        wire_of(narrowed),
        "what this host allows now"
    );
}

/// The configured package limits hold each package, each no larger than the format's own: a
/// package past `package_bytes`, `object_count` or `expanded_pack_bytes` is refused by that name
/// and not installed, and within the limits it installs.
#[tokio::test]
async fn a_package_past_a_configured_package_limit_is_refused_by_name() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    let host = host();
    let digest = synchronised(&host).await;
    let install = || {
        let host = &host;
        let digest = digest.clone();
        async move {
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::PluginInstall,
                        host.environment_id,
                        &install_params(host, &digest),
                    ),
                    Method::PluginInstall,
                    Some(host.confirmations()),
                )
                .await
        }
    };
    let defaults = EnrolmentBudgets::default();
    for (name, budgets) in [
        (
            "package_bytes",
            EnrolmentBudgets {
                package_bytes: 1,
                ..defaults
            },
        ),
        (
            "object_count",
            EnrolmentBudgets {
                object_count: 1,
                ..defaults
            },
        ),
        (
            "expanded_pack_bytes",
            EnrolmentBudgets {
                expanded_pack_bytes: 1,
                ..defaults
            },
        ),
    ] {
        host.module
            .put_budgets_in_force(budgets)
            .await
            .expect("in force");
        let refused = refusal(install().await);
        assert!(
            matches!(
                refused.code,
                ErrorCode::QuotaExceeded | ErrorCode::OutcomeUnknown
            ),
            "{name}: {refused:?}"
        );
        assert!(refused.message.contains(name), "{name}: {refused:?}");
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            catalogue
                .installation(host.environment_id, &plugin())
                .expect("readable")
                .is_none(),
            "{name}: nothing installed"
        );
    }
    host.module
        .put_budgets_in_force(defaults)
        .await
        .expect("in force");
    let _: wire::PluginInstallResult = ok(install().await);
}

/// A package already in the store is held to the limits in force as a fetched one is: installed,
/// removed, a limit lowered and installed again, it is refused by the limit's name.
#[tokio::test]
async fn a_package_kept_in_the_store_is_held_to_the_limits_in_force() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    let defaults = EnrolmentBudgets::default();
    for (name, budgets) in [
        (
            "package_bytes",
            EnrolmentBudgets {
                package_bytes: 1,
                ..defaults
            },
        ),
        (
            "object_count",
            EnrolmentBudgets {
                object_count: 1,
                ..defaults
            },
        ),
        (
            "expanded_pack_bytes",
            EnrolmentBudgets {
                expanded_pack_bytes: 1,
                ..defaults
            },
        ),
    ] {
        let host = host();
        let digest = installed(&host).await;
        let _: wire::PluginRemoveResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(
                    Method::PluginRemove,
                    host.environment_id,
                    &wire::PluginRemoveParams {
                        environment_id: host.environment_id,
                        plugin_id: plugin(),
                    },
                ),
                Method::PluginRemove,
                Some(host.confirmations()),
            )
            .await);
        host.module
            .put_budgets_in_force(budgets)
            .await
            .expect("in force");
        let refused = refusal(
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::PluginInstall,
                        host.environment_id,
                        &install_params(&host, &digest),
                    ),
                    Method::PluginInstall,
                    Some(host.confirmations()),
                )
                .await,
        );
        assert!(refused.message.contains(name), "{name}: {refused:?}");
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            catalogue
                .installation(host.environment_id, &plugin())
                .expect("readable")
                .is_none(),
            "{name}: nothing installed"
        );
    }
}

/// A synchronisation holds each entry's declared size to `expanded_pack_bytes` as well as to
/// `package_bytes`, for an ordinary enrolment and for a full mirror: the generation is refused by
/// the limit's name and none is activated.
#[tokio::test]
async fn a_synchronisation_holds_each_entry_to_the_extracted_limit() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    for mirror in [false, true] {
        let host = host();
        host.module
            .put_budgets_in_force(EnrolmentBudgets {
                expanded_pack_bytes: 1,
                full_offline_mirror: mirror,
                ..EnrolmentBudgets::default()
            })
            .await
            .expect("in force");
        let mut params = add_params(&host);
        params.budgets.full_offline_mirror = mirror;
        let params = confirmed(&host, params);
        let _: wire::CatalogueAddResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, &params),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await);
        let refused = refusal(
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::CatalogueSync,
                        host.environment_id,
                        &wire::CatalogueSyncParams {
                            environment_id: host.environment_id,
                            catalogue_id: "development".to_owned(),
                        },
                    ),
                    Method::CatalogueSync,
                    Some(host.confirmations()),
                )
                .await,
        );
        assert!(
            refused.message.contains("expanded_pack_bytes"),
            "mirror {mirror}: {refused:?}"
        );
        let listed: wire::CatalogueListResult = ok(host
            .module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::CatalogueList,
                    &wire::CatalogueListParams {
                        environment_id: host.environment_id,
                    },
                ),
                None,
            )
            .await);
        assert_eq!(
            listed.catalogues[0].generation,
            Nullable::null(),
            "mirror {mirror}: no generation activated"
        );
    }
}

/// The configured `transfer_bytes` holds every synchronisation: one that transfers more is refused
/// by that name and activates no generation, and within it the same synchronisation activates one.
#[tokio::test]
async fn a_synchronisation_is_held_to_the_configured_transfer_limit() {
    use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
    let host = host();
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params(&host),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let sync = || {
        let host = &host;
        async move {
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::CatalogueSync,
                        host.environment_id,
                        &wire::CatalogueSyncParams {
                            environment_id: host.environment_id,
                            catalogue_id: "development".to_owned(),
                        },
                    ),
                    Method::CatalogueSync,
                    Some(host.confirmations()),
                )
                .await
        }
    };
    let generation = || {
        let host = &host;
        async move {
            let listed: wire::CatalogueListResult = ok(host
                .module
                .read_frame(
                    ActorIngress::LocalIpc,
                    &request(
                        Method::CatalogueList,
                        &wire::CatalogueListParams {
                            environment_id: host.environment_id,
                        },
                    ),
                    None,
                )
                .await);
            listed.catalogues[0].generation
        }
    };

    host.module
        .put_budgets_in_force(EnrolmentBudgets {
            transfer_bytes: 1,
            ..EnrolmentBudgets::default()
        })
        .await
        .expect("in force");
    let refused = refusal(sync().await);
    assert_eq!(refused.code, ErrorCode::QuotaExceeded, "{refused:?}");
    assert!(refused.message.contains("transfer_bytes"), "{refused:?}");
    assert_eq!(
        generation().await,
        Nullable::null(),
        "no generation activated"
    );

    host.module
        .put_budgets_in_force(EnrolmentBudgets::default())
        .await
        .expect("in force");
    let _: wire::CatalogueSyncResult = ok(sync().await);
    assert_ne!(
        generation().await,
        Nullable::null(),
        "a generation activated"
    );
}

/// KR-REQ-23.29: a binding count is shown only at the admission revision it was read at.
///
/// Counts the workers gave at one admission revision are shown only while that is the revision
/// the answer renders: a change committed after the workers answered leaves them unknown.
#[tokio::test]
async fn counts_read_at_an_earlier_revision_are_not_shown() {
    let host = host();
    let _ = installed(&host).await;
    let current = host.module.admission_revision().await.expect("readable");
    let listed = |revision: u64| {
        let view = kr_controller::catalogue::bridge::LiveView {
            revision,
            live: std::collections::BTreeMap::new(),
            counts: Some(std::collections::BTreeMap::new()),
            admissions: None,
        };
        let host = &host;
        async move {
            let listed: wire::PluginListResult = ok(host
                .module
                .read_frame(
                    ActorIngress::LocalIpc,
                    &request(
                        Method::PluginList,
                        &wire::PluginListParams {
                            environment_id: host.environment_id,
                        },
                    ),
                    Some(&view),
                )
                .await);
            listed.plugins[0].live_bindings
        }
    };
    assert_eq!(listed(current).await, Nullable::some(U64::new(0)));
    assert_eq!(
        listed(current.saturating_sub(1)).await,
        Nullable::null(),
        "counts from before the last change are unknown"
    );
}

/// Enrols and synchronises the development catalogue, installs its example package, and returns
/// the package hash.
async fn installed(host: &Host) -> String {
    let digest = synchronised(host).await;
    let _: wire::PluginInstallResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginInstall,
                host.environment_id,
                &install_params(host, &digest),
            ),
            Method::PluginInstall,
            Some(host.confirmations()),
        )
        .await);
    digest
}

#[tokio::test]
async fn a_refused_repository_change_does_not_consume_first_setup() {
    let host = host();
    let actor = kr_protocol::sharing::local_actor(501);
    let request = mutation(
        Method::CatalogueRemove,
        host.environment_id,
        &wire::CatalogueRemoveParams {
            environment_id: host.environment_id,
            catalogue_id: "absent".to_owned(),
        },
    );
    let refused = refusal(
        host.module
            .write_frame(
                &actor,
                &request,
                Method::CatalogueRemove,
                Some(host.confirmations()),
                Arc::new(Owner::acting()),
                None,
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable);
    let receipt = host
        .module
        .action_read(&actor, request.action_id)
        .await
        .expect("read")
        .expect("receipt");
    assert_eq!(
        receipt.receipt.state,
        kr_protocol::receipt::ReceiptState::Refused
    );
    let directory = tempfile::tempdir().expect("generation");
    let generation =
        generations::Generation::build(directory.path(), generations::GenerationSpec::default())
            .await;
    let trust = generations::tester_trust_of(&generation);
    let bundle = generations::seed_bundle_trusting(&generation, trust.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.module.catalogue().lock(),
    )
    .await
    .expect("catalogue")
    .trust_as(trust);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        host.module.seed(&bundle),
    )
    .await
    .expect("bounded seed");
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let catalogue = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.module.catalogue().lock(),
    )
    .await
    .expect("catalogue");
    let seed = catalogue
        .installations()
        .expect("installations")
        .pop()
        .expect("seed");
    assert_eq!(
        catalogue
            .setup_history(
                host.environment_id,
                &seed.plugin_id,
                &seed.enrolment,
                seed.package_digest
            )
            .expect("history"),
        Some(kr_plugin_catalogue::db::SetupHistory::UntouchedSeed)
    );
    drop(catalogue);
    assert_eq!(
        host.module
            .action_read(&actor, request.action_id)
            .await
            .expect("read")
            .expect("kept")
            .receipt,
        receipt.receipt
    );
}

/// A release that collected the retired package kept the controller's applied receipt.
/// Only a recognised principal and an unambiguous result can establish a removal.
#[tokio::test]
async fn the_first_seed_recovers_a_collected_removal_from_an_applied_receipt() {
    let generation_home = tempfile::tempdir().expect("a directory");
    let generation = generations::Generation::build(
        generation_home.path(),
        generations::GenerationSpec::default(),
    )
    .await;
    let trust = generations::tester_trust_of(&generation);
    let bundle = generations::seed_bundle_trusting(&generation, trust.clone());
    for mode in [
        "local",
        "device",
        "uncertain",
        "reinstalled",
        "fault",
        "setup",
    ] {
        let mut host = if mode == "setup" {
            host()
        } else {
            host_with_temp(legacy_temp())
        };
        let digest = installed(&host).await;
        let actor = if mode == "device" {
            kr_transport::listener::device_principal(&host.ceremony.device_id)
        } else {
            kr_protocol::sharing::local_actor(501)
        };
        let request = mutation(
            Method::PluginRemove,
            host.environment_id,
            &wire::PluginRemoveParams {
                environment_id: host.environment_id,
                plugin_id: plugin(),
            },
        );
        let removed: wire::PluginRemoveResult = ok(host
            .module
            .write_frame(
                &actor,
                &request,
                Method::PluginRemove,
                Some(host.confirmations()),
                Arc::new(Owner::acting()),
                None,
            )
            .await);
        assert_eq!(removed.plugin_id, plugin());
        let database = database_of(&host).await;
        let db = rusqlite::Connection::open(&database).expect("opens");
        let name = format!("seed_installed:{}", plugin());
        let setting = || {
            db.query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [&name],
                |row| row.get::<_, String>(0),
            )
            .expect("the removal decision")
        };
        assert_eq!(setting(), "left", "the controller records the removal");
        assert_eq!(
            db.query_row("SELECT count(*) FROM retired_releases", [], |row| row
                .get::<_, i64>(0))
                .expect("count"),
            0
        );
        let root = database.parent().expect("a directory");
        if mode == "setup" {
            let refusal = kr_plugin_catalogue::db::Db::open_as_an_older_release(root, 3);
            assert!(
                matches!(refusal, Err(ref error) if error.to_string().contains("records format 4")),
                "a format 3 reader must refuse setup history: {refusal:?}"
            );
            drop(
                kr_plugin_catalogue::Catalogue::open_environment(
                    root,
                    Arc::new(kr_plugin_catalogue::UnboundBroker),
                    Arc::new(
                        kr_plugin_catalogue::transport::RepositoryTransport::local_only("offline"),
                    ),
                    host.environment_id,
                    host._temp.paths().state_root(),
                )
                .expect("environment-aware reopen"),
            );
        } else {
            drop(
                kr_plugin_catalogue::db::Db::open_as_an_older_release(root, 2)
                    .expect("the old writer understands the decision"),
            );
        }
        assert_eq!(setting(), "left");
        assert_eq!(
            db.execute("DELETE FROM settings WHERE name = ?1", [&name])
                .expect("the earlier store"),
            1
        );
        if mode == "uncertain" {
            // Keep each other field of a real receipt intact while varying just one.
            for field in [
                "state = 'unknown'",
                "method = 'plugin.pin'",
                "method_version = 2",
                "actor = 'other:501'",
                "result = x'ff'",
                "revision = 1",
                "error = 'unknown'",
                "digest = x'01'",
            ] {
                let action = kr_ipc::new_uuid().to_string();
                let copied = db
                    .execute(
                        "INSERT INTO receipts SELECT actor, ?1, digest, method, method_version,
                         deadline_ms, state, revision, result, error, updated_at_ms
                     FROM receipts WHERE action = ?2",
                        rusqlite::params![action, request.action_id.to_string()],
                    )
                    .expect("copy");
                assert_eq!(copied, 1);
                db.execute(
                    &format!("UPDATE receipts SET {field} WHERE action = ?1"),
                    [&action],
                )
                .expect("an uncertain receipt");
            }
            db.execute(
                "DELETE FROM receipts WHERE action = ?1",
                [request.action_id.to_string()],
            )
            .expect("only uncertain evidence");
        }
        if mode == "reinstalled" {
            let _: wire::PluginInstallResult = ok(host
                .module
                .write_frame_admitted(
                    &mutation(
                        Method::PluginInstall,
                        host.environment_id,
                        &install_params(&host, &digest),
                    ),
                    Method::PluginInstall,
                    Some(host.confirmations()),
                )
                .await);
        }
        drop(host.module);
        host.module = CatalogueModule::open(
            &host._temp.environment(),
            &kr_controller::config::Outbound::Direct,
            Arc::new(kr_plugin_catalogue::UnboundBroker),
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            None,
            None,
        )
        .expect("the controller restarts");
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue lock")
        .trust_as(trust.clone());
        let format = || {
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .expect("format")
        };
        if mode == "fault" {
            db.execute_batch(
                "CREATE TRIGGER refuse_recovery AFTER INSERT ON settings
                 WHEN NEW.name GLOB 'seed_installed:*' AND NEW.value = 'left'
                 BEGIN SELECT RAISE(ABORT, 'decision refused'); END;",
            )
            .expect("a failed recovery write");
            let failed = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                host.module.seed(&bundle),
            )
            .await
            .expect("seed finishes");
            assert!(
                matches!(
                    failed.failure,
                    Some(CatalogueError::StorageUnavailable { .. })
                ),
                "the receipt write failure stops enrolment"
            );
            assert!(!failed.enrolled && failed.installed.is_empty());
            assert_eq!(format(), 2);
            let changed: i64 = db
                .query_row(
                    "SELECT (SELECT count(*) FROM enrolments WHERE repository_id = 'official')
                      + (SELECT count(*) FROM settings WHERE name GLOB 'seeded:*' OR name = ?1)
                      + (SELECT count(*) FROM installations)",
                    [&name],
                    |row| row.get(0),
                )
                .expect("the state after the failure");
            assert_eq!(
                changed, 0,
                "the failed recovery leaves no enrolment or decision"
            );
            db.execute_batch("DROP TRIGGER refuse_recovery")
                .expect("writes work again");
        }
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            host.module.seed(&bundle),
        )
        .await
        .expect("seed finishes");
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(outcome.enrolled);
        if mode == "setup" {
            assert_eq!(
                format(),
                4,
                "the tester enrolment preserves package history"
            );
            assert_eq!(
                db.query_row("SELECT count(*) FROM setup_history", [], |row| row
                    .get::<_, i64>(0))
                    .expect("the setup history"),
                0,
                "a prior owner installation rules out a setup offer"
            );
        } else {
            assert_eq!(format(), 3, "the tester enrolment raises the format");
        }
        let mark: String = db.query_row(
            "SELECT s.value FROM enrolments e JOIN settings s ON s.name = 'seeded:' || e.enrolment_key
             WHERE e.repository_id = 'official' AND e.active_generation IS NOT NULL",
            [], |row| row.get(0),
        ).expect("the active enrolment's mark");
        assert_eq!(mark, "tester");
        assert_eq!(outcome.activated, Some(bundle.generation()));
        assert!(outcome.skipped.is_empty(), "{}", outcome.report());
        if mode == "uncertain" {
            assert_eq!(
                outcome.installed.len(),
                1,
                "uncertain receipts cannot block the seed"
            );
        } else {
            assert!(
                outcome.installed.is_empty(),
                "the applied removal survives collection"
            );
            assert_eq!(
                outcome.left.len(),
                usize::from(mode == "reinstalled"),
                "a current installation takes precedence"
            );
            assert_eq!(setting(), "left");
        }
    }
}

/// The parameters that install the example package at `digest`, with no grant.
fn install_params(host: &Host, digest: &str) -> wire::PluginInstallParams {
    wire::PluginInstallParams {
        environment_id: host.environment_id,
        catalogue_id: "development".to_owned(),
        plugin_id: plugin(),
        version: "0.1.0".to_owned(),
        package_digest: digest.to_owned(),
        grant: Vec::new(),
        owner_confirmation: Nullable::null(),
    }
}

/// The installation of the example package at `digest` from `catalogue_id` that a client asks the
/// owner to confirm, with the repository's ceiling as `catalogue.list` reports it.
fn install_plan(
    host: &Host,
    catalogue_id: &str,
    ceiling: &[String],
    digest: &str,
    grant: &[&str],
) -> PluginInstallPlan {
    PluginInstallPlan {
        environment_id: host.environment_id,
        catalogue_id: catalogue_id.to_owned(),
        ceiling: ceiling.iter().cloned().collect(),
        plugin_id: plugin(),
        version: "0.1.0".to_owned(),
        package_digest: digest.to_owned(),
        grant: grant.iter().map(|name| (*name).to_owned()).collect(),
        grant_statement: None,
    }
}

/// The parameters that install the example package at `digest` from `catalogue_id`, granting
/// nothing, with the owner's confirmation of the installation `plan` describes, which is what the
/// owner was shown and need not be this request.
fn confirmed_install(
    host: &Host,
    catalogue_id: &str,
    digest: &str,
    plan: &PluginInstallPlan,
) -> wire::PluginInstallParams {
    wire::PluginInstallParams {
        catalogue_id: catalogue_id.to_owned(),
        owner_confirmation: Nullable::some(host.ceremony.approve(
            SensitiveAction::GrantExecutableCapability,
            plan.action_digest().expect("a digest"),
        )),
        ..install_params(host, digest)
    }
}

/// The ceiling `catalogue.list` reports for `catalogue_id`.
async fn listed_ceiling(host: &Host, catalogue_id: &str) -> Vec<String> {
    let listed: wire::CatalogueListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::CatalogueList,
                &wire::CatalogueListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    listed
        .catalogues
        .into_iter()
        .find(|catalogue| catalogue.catalogue_id == catalogue_id)
        .expect("listed")
        .ceiling
}

/// Rewrites the installed record so the release it names asked only to match metadata, as an
/// installed release that asked for less would have. No package the development generation
/// publishes asks for more than the three passive capabilities, so this is how an installation of
/// one of them comes to widen what it may do.
async fn narrow_installed_request(host: &Host) {
    let connection =
        rusqlite::Connection::open(database_of(host).await).expect("the catalogue's database");
    let requested: String = connection
        .query_row("SELECT requested FROM installations", [], |row| row.get(0))
        .expect("one installation");
    let mut requests: Vec<serde_json::Value> =
        serde_json::from_str(&requested).expect("a list of requests");
    requests.retain(|request| request["capability"] == "metadata.match");
    assert_eq!(requests.len(), 1, "{requested}");
    connection
        .execute(
            "UPDATE installations SET requested = ?1",
            [serde_json::Value::Array(requests).to_string()],
        )
        .expect("rewritten");
}

/// How many capabilities the installed record says its release asked for.
async fn installed_requests(host: &Host) -> usize {
    host.module
        .catalogue()
        .lock()
        .await
        .installation(host.environment_id, &plugin())
        .expect("readable")
        .expect("installed")
        .requested
        .len()
}

/// An installation that may do more than the installation it replaces carries the owner's
/// confirmation of that exact installation, accepted through the ceremony `plugin.grant` uses and
/// consumed once: without one it is refused, one for another package hash or another grant is
/// refused, its own installs, and spending it a second time is refused. None of the refusals
/// changes the installation.
///
/// KR-REQ-02.09, the part about enlarging what an installation may do: the installation that
/// widens is refused with `OwnerConfirmationRequired` until the owner has confirmed exactly it, and
/// a confirmation for another package or another grant does not stand in.
///
/// KR-REQ-20.25, the adapter update: an update that would increase what the adapter's installation
/// may do is not applied silently; it waits for the owner's confirmation of that exact update.
#[tokio::test]
async fn kr_req_10_05_and_11_11_an_installation_that_widens_is_the_owners_confirmed_decision() {
    let host = host();
    let digest = installed(&host).await;
    narrow_installed_request(&host).await;
    let ceiling = listed_ceiling(&host, "development").await;
    let install = |params: wire::PluginInstallParams| {
        let host = &host;
        async move {
            host.module
                .write_frame_admitted(
                    &mutation(Method::PluginInstall, host.environment_id, &params),
                    Method::PluginInstall,
                    Some(host.confirmations()),
                )
                .await
        }
    };

    let refused = refusal(install(install_params(&host, &digest)).await);
    assert_eq!(
        refused.code,
        ErrorCode::OwnerConfirmationRequired,
        "{refused:?}"
    );
    for (what, plan) in [
        (
            "another package hash",
            install_plan(&host, "development", &ceiling, &"0".repeat(64), &[]),
        ),
        (
            "another grant",
            install_plan(
                &host,
                "development",
                &ceiling,
                &digest,
                &["broker.semantic_events"],
            ),
        ),
    ] {
        let refused =
            refusal(install(confirmed_install(&host, "development", &digest, &plan)).await);
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{what}: {refused:?}"
        );
    }
    assert_eq!(installed_requests(&host).await, 1, "nothing was installed");

    let confirmed = confirmed_install(
        &host,
        "development",
        &digest,
        &install_plan(&host, "development", &ceiling, &digest, &[]),
    );
    let installed: wire::PluginInstallResult = ok(install(confirmed.clone()).await);
    assert_eq!(installed.plugin.package_digest, digest);
    assert_eq!(installed_requests(&host).await, 3, "the release as it asks");

    narrow_installed_request(&host).await;
    let refused = refusal(install(confirmed).await);
    assert_eq!(
        refused.code,
        ErrorCode::PermissionDenied,
        "a confirmation spent once: {refused:?}"
    );
    assert_eq!(installed_requests(&host).await, 1, "nothing was installed");
}

/// A confirmation shown for an installation from one repository does not install the same package
/// from another whose ceiling permits more: the repository and its ceiling are part of what the
/// owner confirmed. Shown for the wider repository, it installs from that one.
#[tokio::test]
async fn kr_req_10_05_and_11_11_a_confirmation_for_a_narrow_repository_is_not_one_for_a_wider() {
    let host = host();
    let digest = synchronised(&host).await;
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueAdd,
                host.environment_id,
                &add_params_for(&host, "wide", vec!["terminal.transcript_tail".to_owned()]),
            ),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let _: wire::CatalogueSyncResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "wide".to_owned(),
                },
            ),
            Method::CatalogueSync,
            Some(host.confirmations()),
        )
        .await);
    let (narrow, wide) = (
        listed_ceiling(&host, "development").await,
        listed_ceiling(&host, "wide").await,
    );
    assert_ne!(narrow, wide);

    let shown = install_plan(&host, "development", &narrow, &digest, &[]);
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &confirmed_install(&host, "wide", &digest, &shown),
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        host.module
            .catalogue()
            .lock()
            .await
            .installation(host.environment_id, &plugin())
            .expect("readable")
            .is_none(),
        "nothing was installed"
    );

    let shown = install_plan(&host, "wide", &wide, &digest, &[]);
    let installed: wire::PluginInstallResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::PluginInstall,
                host.environment_id,
                &confirmed_install(&host, "wide", &digest, &shown),
            ),
            Method::PluginInstall,
            Some(host.confirmations()),
        )
        .await);
    assert_eq!(installed.plugin.catalogue_id, "wide");
}

/// A confirmation spent on an installation holds it to the ceiling the owner was shown. A ceiling
/// widened by another catalogue on the same directory after the confirmation was accepted, and
/// before the installation holds the repository, refuses the installation and installs nothing.
#[tokio::test]
async fn kr_req_10_05_and_11_11_a_ceiling_widened_after_the_confirmation_refuses_the_installation()
{
    let host = host();
    let digest = synchronised(&host).await;
    let ceiling = listed_ceiling(&host, "development").await;
    let root = host.module.catalogue().lock().await.root().to_path_buf();
    let environment = host._temp.environment();
    *host.ceremony.after_accept.lock().expect("the step") = Some(Box::new(move || {
        let mut other = kr_plugin_catalogue::Catalogue::open_environment(
            &root,
            std::sync::Arc::new(kr_plugin_catalogue::UnboundBroker),
            std::sync::Arc::new(
                kr_plugin_catalogue::transport::RepositoryTransport::local_only(
                    "a test reads its repositories from disk",
                ),
            ),
            environment.environment_id(),
            environment.state_root(),
        )
        .expect("a second catalogue");
        let id = RepositoryId::new("development").expect("a valid identifier");
        let mut enrolment = other.repository(&id).expect("readable").expect("enrolled");
        enrolment.ceiling =
            CapabilityCeiling::with([kr_plugin_sdk::capability::PluginCapability::TranscriptTail]);
        other
            .update_enrolment(enrolment, true)
            .expect("the owner widened it");
    }));

    let shown = install_plan(&host, "development", &ceiling, &digest, &[]);
    let refused = refusal(
        host.module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &confirmed_install(&host, "development", &digest, &shown),
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await,
    );
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(refused.message.contains("ceiling"), "{refused:?}");
    assert!(
        host.module
            .catalogue()
            .lock()
            .await
            .installation(host.environment_id, &plugin())
            .expect("readable")
            .is_none(),
        "nothing was installed"
    );
}

/// Enrols and synchronises the development catalogue as the owner, and returns the example
/// package's hash.
async fn synchronised(host: &Host) -> String {
    let _: wire::CatalogueAddResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(Method::CatalogueAdd, host.environment_id, &add_params(host)),
            Method::CatalogueAdd,
            Some(host.confirmations()),
        )
        .await);
    let _: wire::CatalogueSyncResult = ok(host
        .module
        .write_frame_admitted(
            &mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            ),
            Method::CatalogueSync,
            Some(host.confirmations()),
        )
        .await);
    let catalogue = host.module.catalogue().lock().await;
    let id = RepositoryId::new("development").expect("a valid identifier");
    catalogue
        .index(&id)
        .expect("an activated index")
        .find(
            &plugin(),
            &kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version"),
        )
        .expect("the example package")
        .manifest_digest
        .to_string()
}

/// An answer that reads the catalogue's own records reports a record it cannot read as the
/// storage failure it is.
///
/// A capability answer and a plugin list read the repository's current index to say whether a
/// release is revoked, and a catalogue list reads the enrolments. An index document or a record
/// this host cannot read used to read as "no generation", which turned a disk fault into a
/// confident answer built from fallbacks. It is refused instead, under the code that sends
/// somebody to the disk. The one exception is the plugin list's answer for an index document that
/// cannot be read: it lists the installation as not whole and says why, since every other
/// installation is still known. A record that cannot be read is refused in the list as in every
/// other answer.
#[tokio::test]
async fn a_record_this_host_cannot_read_is_a_storage_failure_in_every_answer() {
    let host = host();
    installed(&host).await;
    {
        let catalogue = host.module.catalogue().lock().await;
        let id = RepositoryId::new("development").expect("a valid identifier");
        let active = catalogue
            .active(&id)
            .expect("enrolled")
            .expect("a generation");
        let document = catalogue
            .store(&id)
            .expect("enrolled")
            .index_path(active.index_digest);
        std::fs::remove_file(document).expect("removable");
    }

    let capabilities = refusal(
        host.module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::PluginCapabilities,
                    &wire::PluginCapabilitiesParams {
                        environment_id: host.environment_id,
                        plugin_id: plugin(),
                    },
                ),
                None,
            )
            .await,
    );
    assert_eq!(
        capabilities.code,
        ErrorCode::StorageUnavailable,
        "{capabilities:?}"
    );

    // The list answers where only an index cannot be read: the installation is listed as not
    // whole, in words that name the cause, and the answer does not fail.
    let listed: wire::PluginListResult = ok(host
        .module
        .read_frame(
            ActorIngress::LocalIpc,
            &request(
                Method::PluginList,
                &wire::PluginListParams {
                    environment_id: host.environment_id,
                },
            ),
            None,
        )
        .await);
    assert!(
        matches!(
            &listed.plugins[0].admission,
            Nullable(Some(wire::PluginAdmission::LeftOut {
                reason: wire::PluginLeftOutReason::Incomplete,
                detail,
            })) if detail.contains("cannot be read")
        ),
        "{:?}",
        listed.plugins[0].admission
    );

    // An enrolment record this build cannot read is refused, and the list is refused with it: a
    // record that cannot be read is no index that cannot be read.
    let database = host
        ._temp
        .environment()
        .state_dir()
        .join("catalogue")
        .join("catalogue.sqlite3");
    rusqlite::Connection::open(database)
        .expect("the catalogue's records")
        .execute(
            "UPDATE enrolments SET budgets = 'not the budgets this host wrote'",
            [],
        )
        .expect("written");
    let catalogues = refusal(
        host.module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::CatalogueList,
                    &wire::CatalogueListParams {
                        environment_id: host.environment_id,
                    },
                ),
                None,
            )
            .await,
    );
    assert_eq!(
        catalogues.code,
        ErrorCode::StorageUnavailable,
        "{catalogues:?}"
    );
    let plugins = refusal(
        host.module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::PluginList,
                    &wire::PluginListParams {
                        environment_id: host.environment_id,
                    },
                ),
                None,
            )
            .await,
    );
    assert_eq!(plugins.code, ErrorCode::StorageUnavailable, "{plugins:?}");
}

// ---------------------------------------------------------------------------------------------
// What an action that stops part way, or waits for the database, leaves in its receipt
// ---------------------------------------------------------------------------------------------

/// An admission that stands for every commit but the one that records the action's change, as
/// one withdrawn while an installation fetched its payloads and moved its package into place.
#[derive(Default)]
struct WithdrawnAtRecords {
    records: std::sync::atomic::AtomicUsize,
    others: std::sync::atomic::AtomicUsize,
}

impl Authority for WithdrawnAtRecords {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if *effect == Effect::Records {
            self.records
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(CatalogueError::Refused(
                kr_protocol::error::ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "withdrawn before the installation was recorded",
                ),
            ));
        }
        self.others
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        commit()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

impl Admission for WithdrawnAtRecords {
    fn accepted_deadline_ms(&self) -> Option<u64> {
        None
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        Authority::check(self)
    }
}

/// An installation withdrawn after its package was in place is unknown, says what it left, and
/// is not performed again.
///
/// Its payloads were cached and its package moved into place under the admission, each in a
/// commit of its own, before the commit that records the installation was refused. Section 9
/// reserves refused for an action proved to have had no effect, so the receipt is unknown and the
/// answer names what the action left behind; a resubmission is told the same thing and performs
/// nothing.
#[tokio::test]
async fn an_installation_withdrawn_after_its_package_was_placed_is_unknown_and_not_repeated() {
    let host = host();
    let digest = synchronised(&host).await;
    let actor = ActorId::new("kr:actor:test").expect("a valid actor");
    let install = mutation(
        Method::PluginInstall,
        host.environment_id,
        &install_params(&host, &digest),
    );
    let admission = Arc::new(WithdrawnAtRecords::default());

    let answer = refusal(
        host.module
            .write_frame(
                &actor,
                &install,
                Method::PluginInstall,
                Some(host.confirmations()),
                admission.clone(),
                None,
            )
            .await,
    );
    assert_eq!(answer.code, ErrorCode::OutcomeUnknown, "{answer:?}");
    for said in [
        format!("the package {digest}"),
        "payloads written into the cache".to_owned(),
        "PERMISSION_DENIED: withdrawn before the installation was recorded".to_owned(),
    ] {
        assert!(answer.message.contains(&said), "{said} in {answer:?}");
    }
    let others = admission.others.load(std::sync::atomic::Ordering::SeqCst);
    assert!(others >= 2, "payloads and the package committed first");
    // The second is the bridge follow-up's rise of the admission revision, which the withdrawn
    // admission refuses too: nothing is written, and no bridge moves.
    assert_eq!(
        admission.records.load(std::sync::atomic::Ordering::SeqCst),
        2
    );

    let read = host
        .module
        .action_read(&actor, install.action_id)
        .await
        .expect("readable")
        .expect("a receipt");
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Unknown
    );
    assert_eq!(read.receipt.error.0.as_ref(), Some(&answer));

    let again = refusal(
        host.module
            .write_frame(
                &actor,
                &install,
                Method::PluginInstall,
                Some(host.confirmations()),
                admission.clone(),
                None,
            )
            .await,
    );
    assert_eq!(
        again, answer,
        "a resubmission is told what the first was told"
    );
    assert_eq!(
        admission.others.load(std::sync::atomic::Ordering::SeqCst),
        others,
        "and nothing is performed again"
    );
    assert_eq!(
        admission.records.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    let catalogue = host.module.catalogue().lock().await;
    assert!(
        catalogue
            .installation(host.environment_id, &plugin())
            .expect("readable")
            .is_none(),
        "the installation was never recorded"
    );
}

/// An admission whose second check, the catalogue's own after the claim, lets another writer take
/// the catalogue's database and hold it for a while.
///
/// The admission has a deadline, asked at every check and at the commit. Whatever `at_release`
/// does happens just before the other writer lets go.
struct WaitsForTheDatabase {
    database: std::path::PathBuf,
    deadline: std::time::Instant,
    hold: std::time::Duration,
    at_release: Arc<dyn Fn() + Send + Sync>,
    checks: std::sync::atomic::AtomicUsize,
    committed_at: std::sync::Mutex<Vec<std::time::Instant>>,
    holder: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl WaitsForTheDatabase {
    fn new(
        database: std::path::PathBuf,
        deadline: std::time::Duration,
        hold: std::time::Duration,
        at_release: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            database,
            deadline: std::time::Instant::now() + deadline,
            hold,
            at_release,
            checks: std::sync::atomic::AtomicUsize::new(0),
            committed_at: std::sync::Mutex::new(Vec::new()),
            holder: std::sync::Mutex::new(None),
        }
    }

    fn standing(&self) -> CatalogueResult<()> {
        if std::time::Instant::now() >= self.deadline {
            return Err(CatalogueError::Refused(
                kr_protocol::error::ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "the accepted deadline passed",
                ),
            ));
        }
        Ok(())
    }

    /// Waits for the other writer to finish, and returns when each commit was asked.
    fn finish(&self) -> Vec<std::time::Instant> {
        if let Some(holder) = self.holder.lock().expect("the holder").take() {
            holder.join().expect("the other writer let go");
        }
        self.committed_at.lock().expect("the commits").clone()
    }
}

impl Authority for WaitsForTheDatabase {
    fn check(&self) -> CatalogueResult<()> {
        self.standing()?;
        if self
            .checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            let (taken, held) = std::sync::mpsc::channel();
            let database = self.database.clone();
            let hold = self.hold;
            let at_release = Arc::clone(&self.at_release);
            let holder = std::thread::spawn(move || {
                let connection =
                    rusqlite::Connection::open(&database).expect("the catalogue's database");
                connection
                    .execute_batch("BEGIN IMMEDIATE")
                    .expect("the write lock");
                taken.send(()).expect("the admission is waiting");
                std::thread::sleep(hold);
                at_release();
                connection.execute_batch("ROLLBACK").expect("let go");
            });
            held.recv().expect("the other writer holds the lock");
            *self.holder.lock().expect("the holder") = Some(holder);
        }
        Ok(())
    }

    fn commit(
        &self,
        _effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.committed_at
            .lock()
            .expect("the commits")
            .push(std::time::Instant::now());
        self.standing()?;
        commit()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

impl Admission for WaitsForTheDatabase {
    fn accepted_deadline_ms(&self) -> Option<u64> {
        None
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        Authority::check(self)
    }
}

/// Where a host's catalogue keeps its records.
async fn database_of(host: &Host) -> std::path::PathBuf {
    host.module
        .catalogue()
        .lock()
        .await
        .root()
        .join(kr_plugin_catalogue::db::DATABASE_FILE)
}

/// A deadline that passes while a change waits for another writer's lock changes nothing.
///
/// The change takes the database's write lock before the admission is asked for the last time,
/// so the wait comes first and the deadline is asked after it, and a change that waited past its
/// deadline is refused rather than made late.
#[tokio::test]
async fn a_deadline_that_passes_while_the_change_waits_for_the_database_changes_nothing() {
    let host = host();
    synchronised(&host).await;
    let admission = Arc::new(WaitsForTheDatabase::new(
        database_of(&host).await,
        std::time::Duration::from_millis(800),
        std::time::Duration::from_millis(1_200),
        Arc::new(|| {}),
    ));
    let actor = ActorId::new("kr:actor:test").expect("a valid actor");
    let pin = mutation(
        Method::CataloguePin,
        host.environment_id,
        &wire::CataloguePinParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            generation: Nullable(Some(RepositoryGeneration::new(1))),
        },
    );

    let refused = refusal(
        host.module
            .write_frame(
                &actor,
                &pin,
                Method::CataloguePin,
                None,
                admission.clone(),
                None,
            )
            .await,
    );
    let committed_at = admission.finish();
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("deadline"), "{refused:?}");
    assert_eq!(committed_at.len(), 1, "the commit was asked once");
    assert!(
        committed_at[0] >= admission.deadline,
        "the commit was asked after the wait, when the deadline had passed"
    );

    let read = host
        .module
        .action_read(&actor, pin.action_id)
        .await
        .expect("readable")
        .expect("a receipt");
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Refused
    );
    let catalogue = host.module.catalogue().lock().await;
    let id = RepositoryId::new("development").expect("a valid identifier");
    assert_eq!(
        catalogue
            .repository(&id)
            .expect("readable")
            .expect("enrolled")
            .pinned_generation,
        None,
        "nothing was pinned"
    );
}

/// An owner's confirmation that expires while its change waits for another writer's lock changes
/// nothing.
///
/// The confirmation is asked again inside the same commit, after the wait, so a root the owner
/// confirmed two minutes ago is not adopted now.
#[tokio::test]
async fn a_confirmation_that_expires_while_the_change_waits_for_the_database_changes_nothing() {
    let host = host();
    let ahead = Arc::clone(&host.ceremony.clock.ahead_ms);
    let admission = Arc::new(WaitsForTheDatabase::new(
        database_of(&host).await,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_millis(300),
        Arc::new(move || {
            ahead.fetch_add(
                kr_pairing::confirm::CONFIRMATION_LIFETIME_MS + 1_000,
                std::sync::atomic::Ordering::SeqCst,
            );
        }),
    ));
    let actor = ActorId::new("kr:actor:test").expect("a valid actor");
    let add = mutation(
        Method::CatalogueAdd,
        host.environment_id,
        &add_params(&host),
    );

    let refused = refusal(
        host.module
            .write_frame(
                &actor,
                &add,
                Method::CatalogueAdd,
                Some(host.confirmations()),
                admission.clone(),
                None,
            )
            .await,
    );
    let committed_at = admission.finish();
    assert!(refused.message.contains("expired"), "{refused:?}");
    assert_eq!(
        committed_at.len(),
        1,
        "the commit was asked once, after the wait"
    );

    let read = host
        .module
        .action_read(&actor, add.action_id)
        .await
        .expect("readable")
        .expect("a receipt");
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Refused
    );
    let catalogue = host.module.catalogue().lock().await;
    assert!(
        catalogue.repositories().expect("readable").is_empty(),
        "no root was adopted"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.42: a release's native bridge recipe, applied by the catalogue's own methods
// ---------------------------------------------------------------------------------------------

/// The catalogue's own builder of signed generations, for a release signed again with the build
/// records a test needs. This suite uses a few of its helpers.
#[allow(dead_code)]
#[path = "../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

/// The catalogue's plugin methods and a release that carries a native bridge recipe: the Claude
/// Code package 0.3.0 from the plugins repository's signed development generation, copied whole
/// into `tests/fixtures/bridge-generation/`, whose recipe installs three registration files and
/// one settings key in Claude Code's own directory.
mod native_bridges {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[cfg(unix)]
    use super::generations;
    #[cfg(unix)]
    use kr_controller::catalogue::admissions::Recipient;

    use kr_controller::catalogue::native_bridge::{BridgeHost, BridgeSurface, QualifiedExecutable};

    use super::*;

    /// Somebody's own settings, which the recipe adds one key to.
    const SETTINGS: &str = "{\n  \"model\": \"opus\"\n}\n";

    /// A stand-in for Claude Code's executable, hashed for its version and never run.
    const EXECUTABLE: &[u8] = b"\x7fELF a stand-in for Claude Code, hashed and never run";

    /// The capabilities release 0.3.0 asks for beyond a new enrolment's ceiling.
    const GRANT: [&str; 4] = [
        "approval.decode",
        "approval.respond",
        "native_bridge.install",
        "upstream.action",
    ];

    /// What release 0.3.0's own manifest says its native bridge does, which the owner confirms
    /// with the installation.
    fn release_statement() -> String {
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                generation().join("targets/packages/kalareach/claude-code/0.3.0/plugin.json"),
            )
            .expect("a manifest"),
        )
        .expect("a readable manifest");
        manifest["native_bridge"]["grant_statement"]
            .as_str()
            .expect("a statement")
            .to_owned()
    }

    fn claude_code() -> PluginId {
        PluginId::new("kalareach/claude-code").expect("a plugin identifier")
    }

    fn generation() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bridge-generation")
    }

    /// Claude Code's directory, a search path with its executable, and the forwarder.
    struct Site {
        _temp: tempfile::TempDir,
        root: PathBuf,
        /// The signed qualification record the release would carry for the stand-in executable,
        /// at a version inside the recipe's range.
        signed_records: Vec<QualifiedExecutable>,
    }

    impl Site {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("a temporary directory");
            let root = temp.path().to_path_buf();
            let site = Self {
                _temp: temp,
                root,
                signed_records: vec![QualifiedExecutable {
                    digest: Digest256::from_bytes(kr_cbor::sha256(EXECUTABLE)),
                    version: "2.1.278".to_owned(),
                }],
            };
            std::fs::create_dir_all(site.application()).expect("Claude Code's directory");
            std::fs::write(site.application().join("settings.json"), SETTINGS).expect("settings");
            std::fs::create_dir_all(site.root.join("bin")).expect("a search path");
            std::fs::write(site.root.join("bin/claude"), EXECUTABLE).expect("an executable");
            std::fs::write(site.root.join("bin/kr-hook"), b"a stand-in forwarder")
                .expect("a forwarder");
            site
        }

        fn application(&self) -> PathBuf {
            self.root.join("home/.claude")
        }

        fn bridges(&self, environment: &kr_ipc::paths::EnvironmentPaths) -> BridgeHost {
            BridgeHost {
                journals: environment.state_dir().join("native-bridges"),
                home: Some(self.root.join("home")),
                search_path: kr_controller::search_path::SearchPath::of(vec![
                    self.root.join("bin"),
                ]),
                forwarder: Some(self.root.join("bin/kr-hook")),
                signed_records: self.signed_records.clone(),
            }
        }

        /// Every file under Claude Code's directory, with its bytes, and every directory.
        fn tree(&self) -> BTreeMap<String, Option<Vec<u8>>> {
            let mut found = BTreeMap::new();
            let mut pending = vec![self.application()];
            while let Some(directory) = pending.pop() {
                for entry in std::fs::read_dir(&directory).expect("readable") {
                    let path = entry.expect("an entry").path();
                    let name = path
                        .strip_prefix(self.application())
                        .expect("inside")
                        .to_string_lossy()
                        .into_owned();
                    if path.is_dir() {
                        found.insert(name, None);
                        pending.push(path);
                    } else {
                        found.insert(name, Some(std::fs::read(&path).expect("a file")));
                    }
                }
            }
            found
        }
    }

    /// A daemon-hosted catalogue over a copy of the bridge generation, applying bridges in the
    /// site.
    fn host(site: &Site) -> Host {
        host_with(site, kr_ipc::testing::TempHost::create())
    }

    #[cfg(unix)]
    fn legacy_host(site: &Site) -> Host {
        host_with(site, super::legacy_temp())
    }

    fn host_with(site: &Site, temp: kr_ipc::testing::TempHost) -> Host {
        host_with_broker(site, temp, Arc::new(kr_plugin_catalogue::UnboundBroker))
    }

    /// A broker that reports the releases a case names as held by a live binding, and no worker as
    /// still to answer. A daemon's bridge reports what its workers hold; this host has no worker,
    /// and a release that no broker reports is forgotten when an installation leaves it.
    #[cfg(unix)]
    #[derive(Debug, Default)]
    struct HoldingBroker {
        held: std::sync::Mutex<Vec<kr_plugin_catalogue::LiveRelease>>,
    }

    #[cfg(unix)]
    impl HoldingBroker {
        /// Reports exactly these releases as live from now on.
        fn hold(&self, releases: Vec<kr_plugin_catalogue::LiveRelease>) {
            *self.held.lock().expect("the held releases") = releases;
        }
    }

    #[cfg(unix)]
    impl kr_plugin_catalogue::BrokerBridge for HoldingBroker {
        fn live_evidence(
            &self,
            _request: &kr_plugin_catalogue::broker::EvidenceRequest,
        ) -> Option<kr_plugin_sdk::capability::CapabilityEvidence> {
            None
        }

        fn admit_proxy(
            &self,
            request: &kr_plugin_catalogue::broker::ProxyRequest,
        ) -> kr_plugin_catalogue::CatalogueResult<kr_plugin_catalogue::broker::ProxyAdmission>
        {
            kr_plugin_catalogue::BrokerBridge::admit_proxy(
                &kr_plugin_catalogue::UnboundBroker,
                request,
            )
        }

        fn live_packages(&self, _revision: u64) -> kr_plugin_catalogue::LivePackages {
            kr_plugin_catalogue::LivePackages {
                releases: self.held.lock().expect("the held releases").clone(),
                pending: Vec::new(),
            }
        }
    }

    /// [`host`], over the broker given.
    fn host_with_broker(
        site: &Site,
        temp: kr_ipc::testing::TempHost,
        broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>,
    ) -> Host {
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let module = CatalogueModule::open_with(
            &environment,
            &kr_controller::config::Outbound::Direct,
            site.bridges(&environment),
            broker,
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            None,
            None,
        )
        .expect("an openable catalogue");
        let working_temp = tempfile::tempdir().expect("a temporary directory");
        let working = working_temp.path().join("development");
        copy_tree(&generation(), &working);
        Host {
            _temp: temp,
            module,
            environment_id,
            working,
            _working_temp: working_temp,
            ceremony: Ceremony::new(),
        }
    }

    /// What the daemon's start over the same environment and site answers.
    fn reopened(host: &Host, site: &Site) -> kr_controller::Result<CatalogueModule> {
        reopened_with_broker(host, site, Arc::new(kr_plugin_catalogue::UnboundBroker))
    }

    fn reopened_with_broker(
        host: &Host,
        site: &Site,
        broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>,
    ) -> kr_controller::Result<CatalogueModule> {
        let environment = host._temp.environment();
        CatalogueModule::open_with(
            &environment,
            &kr_controller::config::Outbound::Direct,
            site.bridges(&environment),
            broker,
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            None,
            None,
        )
    }

    /// The daemon started again over the same environment and site.
    fn restarted(host: &mut Host, site: &Site) {
        host.module = reopened(host, site).expect("an openable catalogue");
    }

    /// The controller keeps the applied removal receipt after collection. A resumed seed
    /// can recover the missing decision without changing the other agent or applying a bridge.
    #[tokio::test]
    async fn a_resumed_seed_honours_the_receipt_when_the_removal_decision_is_missing() {
        use kr_plugin_catalogue::SeedBundle;
        use std::time::Duration;
        use tokio::time::timeout;

        let site = Site::new();
        let before = site.tree();
        let mut host = host(&site);
        let agents = ["kalareach/claude-code", "kalareach/codex"];
        let (lock, files) = super::generations::committed_bundle_cut_to(&agents[..1]);
        let trust = super::generations::tester_trust_of_files(&files, &agents);
        let original = SeedBundle::from_files(lock.as_bytes(), files, trust.clone())
            .expect("the first bundle");
        let (lock, files) = super::generations::committed_bundle_cut_to(&agents[1..]);
        let other = SeedBundle::from_files(lock.as_bytes(), files, trust.clone())
            .expect("the second bundle");
        let limit = Duration::from_secs(60);
        timeout(limit, host.module.catalogue().lock())
            .await
            .expect("lock")
            .trust_as(trust.clone());
        let first = timeout(limit, host.module.seed(&original))
            .await
            .expect("first seed");
        assert!(
            first.enrolled && first.failure.is_none(),
            "{}",
            first.report()
        );
        assert_eq!(first.installed, [original.packages()[0].plugin_id.clone()]);
        let request = mutation(
            Method::PluginRemove,
            host.environment_id,
            &wire::PluginRemoveParams {
                environment_id: host.environment_id,
                plugin_id: claude_code(),
            },
        );
        let actor = kr_protocol::sharing::local_actor(501);
        let removed: wire::PluginRemoveResult = ok(timeout(
            limit,
            host.module.write_frame(
                &actor,
                &request,
                Method::PluginRemove,
                Some(host.confirmations()),
                Arc::new(Owner::acting()),
                None,
            ),
        )
        .await
        .expect("the removal finishes"));
        assert_eq!(removed.plugin_id, claude_code());
        let database = database_of(&host).await;
        drop(host.module);
        let db = rusqlite::Connection::open(database).expect("opens");
        let name = format!("seed_installed:{}", claude_code());
        assert_eq!(
            db.execute(
                "DELETE FROM settings WHERE name = ?1 AND value = 'left'",
                [&name]
            )
            .expect("remove only the decision"),
            1
        );
        let decisions = || {
            db.query_row(
                "SELECT count(*) FROM settings WHERE name = ?1 AND value = 'left'",
                [&name],
                |row| row.get::<_, i64>(0),
            )
            .expect("decisions")
        };
        let retired: i64 = db
            .query_row("SELECT count(*) FROM retired_releases", [], |row| {
                row.get(0)
            })
            .expect("retirements");
        assert_eq!(retired, 0);
        host.module = CatalogueModule::open_with(
            &host._temp.environment(),
            &kr_controller::config::Outbound::Direct,
            site.bridges(&host._temp.environment()),
            Arc::new(kr_plugin_catalogue::UnboundBroker),
            kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
            None,
            None,
        )
        .expect("the controller restarts");
        timeout(limit, host.module.catalogue().lock())
            .await
            .expect("lock")
            .trust_as(trust);
        let control = timeout(limit, host.module.seed(&other))
            .await
            .expect("second seed");
        assert!(
            !control.enrolled && control.failure.is_none(),
            "{}",
            control.report()
        );
        assert_eq!(
            control.installed,
            [other.packages()[0].plugin_id.clone()],
            "another agent still installs"
        );
        assert_eq!(decisions(), 0, "only the candidate is checked");

        let resumed = timeout(limit, host.module.seed(&original))
            .await
            .expect("resumed seed");
        assert!(
            !resumed.enrolled && resumed.failure.is_none() && resumed.skipped.is_empty(),
            "{}",
            resumed.report()
        );
        assert!(
            resumed.installed.is_empty(),
            "the applied receipt prevents reinstallation on resume"
        );
        assert!(resumed.committed);
        assert_eq!(decisions(), 1, "the resumed seed records the removal");
        let installed = timeout(limit, host.module.catalogue().lock())
            .await
            .expect("lock")
            .installations()
            .expect("installations");
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].plugin_id, other.packages()[0].plugin_id);
        assert!(installed[0].enabled && installed[0].grant.capabilities().is_empty());
        assert_eq!(site.tree(), before);
    }

    /// Enrols and synchronises the bridge generation, and returns release 0.3.0's hash.
    async fn synchronised(host: &Host) -> String {
        enrolled_and_synchronised(host).await;
        let catalogue = host.module.catalogue().lock().await;
        catalogue
            .index(&RepositoryId::new("development").expect("a valid identifier"))
            .expect("an activated index")
            .find(
                &claude_code(),
                &kr_plugin_sdk::version::PackageVersion::parse("0.3.0").expect("a version"),
            )
            .expect("release 0.3.0")
            .manifest_digest
            .to_string()
    }

    /// Enrols the repository the host's working copy holds and synchronises it.
    async fn enrolled_and_synchronised(host: &Host) {
        let _: wire::CatalogueAddResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(Method::CatalogueAdd, host.environment_id, &add_params(host)),
                Method::CatalogueAdd,
                Some(host.confirmations()),
            )
            .await);
        let _: wire::CatalogueSyncResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(
                    Method::CatalogueSync,
                    host.environment_id,
                    &wire::CatalogueSyncParams {
                        environment_id: host.environment_id,
                        catalogue_id: "development".to_owned(),
                    },
                ),
                Method::CatalogueSync,
                Some(host.confirmations()),
            )
            .await);
    }

    /// The installation of release 0.3.0 with the grant it needs, carrying the owner's
    /// confirmation of exactly that installation when `confirmed`.
    async fn install(host: &Host, digest: &str, confirmed: bool) -> ControlFrame {
        install_from(host, "development", digest, confirmed).await
    }

    /// The same installation from the repository `catalogue_id`.
    async fn install_from(
        host: &Host,
        catalogue_id: &str,
        digest: &str,
        confirmed: bool,
    ) -> ControlFrame {
        install_release(
            host,
            catalogue_id,
            &claude_code(),
            &release_statement(),
            digest,
            confirmed,
        )
        .await
    }

    /// The installation of release 0.3.0 of `plugin` from the repository `catalogue_id`, with the
    /// grant it needs and the statement its manifest makes of its bridge.
    async fn install_release(
        host: &Host,
        catalogue_id: &str,
        plugin: &PluginId,
        statement: &str,
        digest: &str,
        confirmed: bool,
    ) -> ControlFrame {
        let grant: Vec<String> = GRANT.iter().map(|name| (*name).to_owned()).collect();
        let owner_confirmation = if confirmed {
            let ceiling = listed_ceiling(host, catalogue_id).await;
            let plan = PluginInstallPlan {
                environment_id: host.environment_id,
                catalogue_id: catalogue_id.to_owned(),
                ceiling: ceiling.into_iter().collect(),
                plugin_id: plugin.clone(),
                version: "0.3.0".to_owned(),
                package_digest: digest.to_owned(),
                grant: grant.iter().cloned().collect(),
                grant_statement: Some(statement.to_owned()),
            };
            Nullable::some(host.ceremony.approve(
                SensitiveAction::GrantExecutableCapability,
                plan.action_digest().expect("a digest"),
            ))
        } else {
            Nullable::null()
        };
        let params = wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: catalogue_id.to_owned(),
            plugin_id: plugin.clone(),
            version: "0.3.0".to_owned(),
            package_digest: digest.to_owned(),
            grant,
            owner_confirmation,
        };
        host.module
            .write_frame_admitted(
                &mutation(Method::PluginInstall, host.environment_id, &params),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await
    }

    /// Installs release 0.3.0 with the owner's confirmation and enables it, which is when its
    /// recipe is wanted.
    async fn installed_and_enabled(host: &Host, digest: &str) -> wire::PluginInstallResult {
        let installed = ok(install(host, digest, true).await);
        let _: wire::PluginEnableResult = ok(plugin_change(host, Method::PluginEnable).await);
        installed
    }

    /// Serves one plugin mutation that needs no confirmation.
    async fn plugin_change(host: &Host, method: Method) -> ControlFrame {
        plugin_change_of(host, &claude_code(), method).await
    }

    /// Serves one mutation of `plugin` that needs no confirmation.
    async fn plugin_change_of(host: &Host, plugin: &PluginId, method: Method) -> ControlFrame {
        let params = match method {
            Method::PluginRemove => ParamsValue::from_typed(&wire::PluginRemoveParams {
                environment_id: host.environment_id,
                plugin_id: plugin.clone(),
            }),
            _ => ParamsValue::from_typed(&wire::PluginEnableParams {
                environment_id: host.environment_id,
                plugin_id: plugin.clone(),
            }),
        }
        .expect("serialisable");
        let mut change = mutation(method, host.environment_id, &serde_json::json!({}));
        change.params = params;
        host.module
            .write_frame_admitted(&change, method, Some(host.confirmations()))
            .await
    }

    fn bridge_facts(
        host: &Host,
        digest: &str,
    ) -> Option<kr_controller::catalogue::native_bridge::BridgeFacts> {
        host.module
            .native_bridges()
            .facts(
                &claude_code(),
                kr_plugin_sdk::digest::PayloadDigest::parse(digest).expect("a package hash"),
            )
            .expect("readable")
    }

    /// What the daemon records for release 0.3.0 on Windows, where this host applies no native
    /// bridge: the recipe is refused before anything is written, nothing is applied, and the
    /// refusal is on record with its reason.
    fn refused_on_windows(host: &Host, digest: &str) {
        assert!(bridge_facts(host, digest).is_none(), "nothing is applied");
        let reports = host.module.native_bridges().reports().expect("reads");
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].state, "refused", "{reports:?}");
        assert!(
            reports[0]
                .notes
                .iter()
                .any(|note| note.contains("does not apply or remove a native bridge on Windows")),
            "{reports:?}"
        );
    }

    /// The directory as the recipe leaves it, from what it held before.
    fn applied(
        before: &BTreeMap<String, Option<Vec<u8>>>,
        generation: &Path,
    ) -> BTreeMap<String, Option<Vec<u8>>> {
        let bridge = generation.join("targets/packages/kalareach/claude-code/0.3.0/bridge");
        let mut expected = before.clone();
        for directory in [
            "skills",
            "skills/kalareach-channels",
            "skills/kalareach-channels/.claude-plugin",
            "skills/kalareach-channels/hooks",
        ] {
            expected.insert(directory.to_owned(), None);
        }
        for (path, source) in [
            (
                "skills/kalareach-channels/.claude-plugin/plugin.json",
                "plugin-manifest.json",
            ),
            ("skills/kalareach-channels/.mcp.json", "mcp-servers.json"),
            ("skills/kalareach-channels/hooks/hooks.json", "hooks.json"),
        ] {
            expected.insert(
                path.to_owned(),
                Some(std::fs::read(bridge.join(source)).expect("a release file")),
            );
        }
        expected.insert(
            "settings.json".to_owned(),
            Some(
                "{\n  \"model\": \"opus\",\n  \"enabledPlugins\": {\"kalareach-channels@skills-dir\": true}\n}\n"
                    .as_bytes()
                    .to_vec(),
            ),
        );
        expected
    }

    /// KR-REQ-11.42: an installation the owner confirmed applies its release's recipe once it is
    /// enabled and committed, and not while it is only installed; a refused confirmation installs
    /// nothing and writes nothing; a disable takes the registration out and an enable puts it back;
    /// a removal restores Claude Code's directory. On Windows the recipe is refused and recorded
    /// when it is wanted, and nothing is written in Claude Code's directory at any step.
    #[tokio::test]
    async fn kr_req_11_42_a_confirmed_installation_applies_the_recipe_once_enabled_and_its_removal_undoes_it()
     {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();

        let refused = refusal(install(&host, &digest, false).await);
        assert_eq!(
            refused.code,
            ErrorCode::OwnerConfirmationRequired,
            "{refused:?}"
        );
        assert_eq!(site.tree(), before, "a refused confirmation writes nothing");
        assert!(
            host.module
                .native_bridges()
                .reports()
                .expect("reads")
                .is_empty()
        );

        // Installed and not enabled: the owner has confirmed the grant and has not turned the
        // package on, so nothing runs in the application's name.
        let installed: wire::PluginInstallResult = ok(install(&host, &digest, true).await);
        assert_eq!(installed.plugin.package_digest, digest);
        assert_eq!(
            site.tree(),
            before,
            "an installation that is not enabled places nothing"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        assert!(
            host.module
                .native_bridges()
                .reports()
                .expect("reads")
                .is_empty()
        );

        // Control: enabling it applies the recipe.
        let _: wire::PluginEnableResult = ok(plugin_change(&host, Method::PluginEnable).await);
        let placed = if cfg!(windows) {
            before.clone()
        } else {
            applied(&before, &host.working)
        };
        assert_eq!(
            site.tree(),
            placed,
            "the recipe's files and key, and nothing else"
        );
        if cfg!(windows) {
            refused_on_windows(&host, &digest);
        } else {
            let facts = bridge_facts(&host, &digest).expect("applied");
            assert_eq!(facts.application, "claude-code");
            assert_eq!(
                facts.surfaces,
                [BridgeSurface::Hook, BridgeSurface::Channel]
                    .into_iter()
                    .collect()
            );
            assert_eq!(facts.forwarder, site.root.join("bin/kr-hook"));
        }

        let _: wire::PluginEnableResult = ok(plugin_change(&host, Method::PluginDisable).await);
        assert_eq!(
            site.tree(),
            before,
            "a disabled package's registration is taken out"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        let _: wire::PluginEnableResult = ok(plugin_change(&host, Method::PluginEnable).await);
        assert_eq!(site.tree(), placed, "enabling it again puts it back");

        let _: wire::PluginRemoveResult = ok(plugin_change(&host, Method::PluginRemove).await);
        assert_eq!(
            site.tree(),
            before,
            "Claude Code's directory is what it was"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        assert!(
            host.module
                .native_bridges()
                .reports()
                .expect("reads")
                .is_empty()
        );
    }

    /// KR-REQ-11.42: a grant that withdraws the bridge's capability takes the registration out,
    /// and the installation stays. On Windows there is no registration to take out: the recipe
    /// was refused and recorded when the installation committed.
    #[tokio::test]
    async fn kr_req_11_42_withdrawing_the_bridge_grant_takes_the_registration_out() {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        if cfg!(windows) {
            assert_eq!(site.tree(), before);
            refused_on_windows(&host, &digest);
        } else {
            assert_ne!(site.tree(), before);
        }

        let db = host
            ._temp
            .environment()
            .state_dir()
            .join("catalogue")
            .join(kr_plugin_catalogue::db::DATABASE_FILE);
        let saved = host._temp.root().join("granted.sqlite");
        let witness =
            kr_ipc::paths::allocation_path(host._temp.paths().state_root(), host.environment_id);
        let checkpoint = std::fs::read(&witness).expect("checkpoint before withdrawal");
        drop(host.module);
        std::fs::copy(&db, &saved).expect("closed catalogue snapshot");
        let host = host_with(&site, host._temp);

        let narrower: Vec<String> = GRANT
            .iter()
            .filter(|name| **name != "native_bridge.install")
            .map(|name| (*name).to_owned())
            .collect();
        let plan = PluginGrantPlan {
            environment_id: host.environment_id,
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: narrower.iter().cloned().collect(),
        };
        let params = wire::PluginGrantParams {
            environment_id: host.environment_id,
            plugin_id: claude_code(),
            package_digest: digest.clone(),
            grant: narrower,
            owner_confirmation: host.ceremony.approve(
                SensitiveAction::GrantExecutableCapability,
                plan.action_digest().expect("a digest"),
            ),
        };
        let _: wire::PluginGrantResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(Method::PluginGrant, host.environment_id, &params),
                Method::PluginGrant,
                Some(host.confirmations()),
            )
            .await);

        assert_eq!(site.tree(), before, "the registration is taken out");
        assert!(bridge_facts(&host, &digest).is_none());
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .is_some(),
            "the installation stays"
        );

        drop(catalogue);
        drop(host.module);
        assert_ne!(
            std::fs::read(&witness).expect("withdrawal checkpoint"),
            checkpoint
        );
        // Direct file replacement can restore grants and bridges. The independent
        // checkpoint protects only automatic setup.
        std::fs::copy(saved, db).expect("replace just the closed catalogue");
        let restored = host_with(&site, host._temp);
        assert!(!witness.exists(), "retire the mismatched checkpoint");
        let grants = restored
            .module
            .catalogue()
            .lock()
            .await
            .effective_capabilities(restored.environment_id, &plan.plugin_id)
            .expect("restored grant");
        assert!(grants.contains(&kr_plugin_sdk::capability::PluginCapability::NativeBridgeInstall));
        if cfg!(windows) {
            refused_on_windows(&restored, &digest);
        } else {
            assert_ne!(site.tree(), before);
            assert!(bridge_facts(&restored, &digest).is_some());
        }
        #[cfg(unix)]
        assert!(bridged(
            &restored
                .module
                .snapshot_within(
                    &[],
                    tokio::time::Instant::now() + std::time::Duration::from_secs(30)
                )
                .await
                .expect("admission after file replacement")
        ));
    }

    /// KR-REQ-11.42: a restarted daemon reads the record back, and changes nothing that is already
    /// in place. On Windows the record it reads back is the refusal.
    #[tokio::test]
    async fn kr_req_11_42_a_restart_reads_the_record_back() {
        let site = Site::new();
        let mut host = host(&site);
        let digest = synchronised(&host).await;
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let after = site.tree();
        let before_restart = bridge_facts(&host, &digest);
        if cfg!(windows) {
            refused_on_windows(&host, &digest);
        } else {
            assert!(before_restart.is_some(), "applied");
        }

        restarted(&mut host, &site);

        assert_eq!(bridge_facts(&host, &digest), before_restart);
        if cfg!(windows) {
            refused_on_windows(&host, &digest);
        }
        assert_eq!(site.tree(), after, "nothing was written again");
    }

    /// Installs Claude Code's package and enables it with its bridge stopped part way, and returns
    /// the package hash: the bridge is not applied.
    #[cfg(unix)]
    async fn stopped_part_way(host: &Host) -> String {
        let digest = synchronised(host).await;
        let _: wire::PluginInstallResult = ok(install(host, &digest, true).await);
        host.module.native_bridges().stop_before(20);
        let _: wire::PluginEnableResult = ok(plugin_change(host, Method::PluginEnable).await);
        assert!(bridge_facts(host, &digest).is_none(), "stopped part way");
        host.module.native_bridges().stop_before(0);
        digest
    }

    /// A pin the catalogue refuses, whose bridge follow-up finishes what was stopped.
    #[cfg(unix)]
    async fn refused_pin(host: &Host, digest: &str) {
        let mut wrong = digest.to_owned();
        let last = wrong.pop().expect("a hash");
        wrong.push(if last == '0' { '1' } else { '0' });
        let _ = refusal(
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::PluginPin,
                        host.environment_id,
                        &wire::PluginPinParams {
                            environment_id: host.environment_id,
                            plugin_id: claude_code(),
                            package_digest: Nullable(Some(wrong)),
                        },
                    ),
                    Method::PluginPin,
                    Some(host.confirmations()),
                )
                .await,
        );
        assert!(
            bridge_facts(host, digest).is_some(),
            "the follow-up finished it"
        );
    }

    #[cfg(unix)]
    fn bridged(snapshot: &kr_controller::catalogue::admissions::Snapshot) -> bool {
        snapshot
            .packages
            .iter()
            .any(|package| package.bridge.is_present())
    }

    /// A change that follows a bridge raises the admission revision even when the change itself
    /// is refused: the bridge it moved is handed over at a revision above every snapshot computed
    /// before it, and every worker is sent a round for it.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_bridge_followed_by_a_refused_change_raises_the_admission_revision() {
        let site = Site::new();
        let host = host(&site);
        let digest = stopped_part_way(&host).await;
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(!before.packages.is_empty() && !bridged(&before));

        refused_pin(&host, &digest).await;

        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(
            after.revision > before.revision,
            "{} {}",
            after.revision,
            before.revision
        );
        assert!(bridged(&after));
    }

    /// A snapshot whose package checks were still running when a change moved a bridge carries a
    /// lower revision than the snapshot computed after the change, so a round that hands it over
    /// later is still below the one that handed over the newer one.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_snapshot_computed_across_a_bridge_move_is_below_the_one_after_it() {
        let site = Site::new();
        let host = host(&site);
        let digest = stopped_part_way(&host).await;
        let (entered, entering) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let entered = std::sync::Mutex::new(entered);
        let released = std::sync::Mutex::new(released);
        let first = std::sync::atomic::AtomicBool::new(true);
        host.module.at_testing_point(move |point| {
            if point == TestingPoint::PackageChecks
                && first.swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                let _ = entered
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(());
                let _ = released
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(std::time::Duration::from_secs(60));
            }
        });
        let later = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let moving = async {
            tokio::task::spawn_blocking(move || {
                entering.recv_timeout(std::time::Duration::from_secs(60))
            })
            .await
            .expect("the wait ended")
            .expect("the first snapshot is checking its packages");
            refused_pin(&host, &digest).await;
            let newer = host
                .module
                .snapshot_within(&[], later)
                .await
                .expect("computed");
            drop(release);
            newer
        };
        let (older, newer) = tokio::join!(host.module.snapshot_within(&[], later), moving);
        let older = older.expect("computed");
        assert!(!bridged(&older) && bridged(&newer));
        assert!(
            older.revision < newer.revision,
            "{} {}",
            older.revision,
            newer.revision
        );
    }

    /// A change that holds the catalogue (here, one whose bridge is being placed) holds a round's
    /// snapshot and revision no longer than the bound the round gives them: both are refused as
    /// busy while the change still holds it, and both are answered once the change is done.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_catalogue_holds_a_round_no_longer_than_its_bound() {
        let site = Site::new();
        let host = Arc::new(host(&site));
        let digest = synchronised(&host).await;
        let _: wire::PluginInstallResult = ok(install(&host, &digest, true).await);
        let (entered, entering) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let entered = std::sync::Mutex::new(entered);
        let released = std::sync::Mutex::new(released);
        host.module.native_bridges().before_publishing(move |_| {
            let _ = entered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(());
            let _ = released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(std::time::Duration::from_secs(60));
        });
        let bound = std::time::Duration::from_millis(300);
        let asking = async {
            let entering = tokio::task::spawn_blocking(move || {
                entering.recv_timeout(std::time::Duration::from_secs(60))
            });
            entering
                .await
                .expect("the wait ended")
                .expect("the change is placing its bridge");
            let snapshot = host
                .module
                .snapshot_within(&[], tokio::time::Instant::now() + bound)
                .await;
            let revision = host
                .module
                .admission_revision_within(tokio::time::Instant::now() + bound)
                .await;
            drop(release);
            (snapshot.map(|_| ()), revision)
        };
        // The change runs in a task of its own, as the daemon runs one: it holds its thread for as
        // long as it runs, and a round beside it in one task could not ask until it was done.
        let enabling = tokio::spawn({
            let host = Arc::clone(&host);
            async move { plugin_change(&host, Method::PluginEnable).await }
        });
        let (snapshot, revision) = asking.await;
        let enabled = enabling.await.expect("the change ran to its end");
        let _: wire::PluginEnableResult = ok(enabled);
        assert_eq!(
            snapshot.map_err(|error| error.code),
            Err(ErrorCode::ResourceUnavailable)
        );
        assert_eq!(
            revision.map_err(|error| error.code),
            Err(ErrorCode::ResourceUnavailable)
        );
        let later = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        assert!(host.module.snapshot_within(&[], later).await.is_ok());
        assert!(host.module.admission_revision_within(later).await.is_ok());
    }

    /// An application that stops part way is not reported as applied, and the daemon's next start
    /// finishes it. On Windows the next start refuses the recipe again and writes nothing.
    #[tokio::test]
    async fn an_application_stopped_part_way_is_finished_when_the_daemon_starts_again() {
        let site = Site::new();
        let mut host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let installed: wire::PluginInstallResult = ok(install(&host, &digest, true).await);
        host.module.native_bridges().stop_before(20);
        let _: wire::PluginEnableResult = ok(plugin_change(&host, Method::PluginEnable).await);

        assert_eq!(
            installed.plugin.package_digest, digest,
            "the installation's answer stands"
        );
        assert!(
            bridge_facts(&host, &digest).is_none(),
            "not reported as applied"
        );
        restarted(&mut host, &site);
        if cfg!(windows) {
            assert_eq!(
                site.tree(),
                before,
                "nothing is written at the start either"
            );
            refused_on_windows(&host, &digest);
        } else {
            assert_eq!(
                site.tree(),
                applied(&before, &host.working),
                "finished at the start"
            );
            assert!(bridge_facts(&host, &digest).is_some());
        }
    }

    /// With no signed record establishing the executable's version, as in the committed
    /// generation, which names no builds, a confirmed installation commits and its recipe places
    /// nothing, and says why. On Windows the reason is the platform's, which is checked first.
    #[tokio::test]
    async fn a_release_without_signed_version_evidence_places_nothing() {
        let site = Site {
            signed_records: Vec::new(),
            ..Site::new()
        };
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();

        let installed: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;

        assert_eq!(installed.plugin.package_digest, digest);
        assert_eq!(site.tree(), before, "nothing was placed");
        if cfg!(windows) {
            refused_on_windows(&host, &digest);
            return;
        }
        let reports = host.module.native_bridges().reports().expect("reads");
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].state, "refused");
        assert!(
            reports[0]
                .notes
                .iter()
                .any(|note| note.contains("no signed qualification record")),
            "{reports:?}"
        );
    }

    /// The platform a build of the stand-in executable runs on: this host's, or one release
    /// 0.3.0 also lists.
    #[cfg(unix)]
    fn stand_in_on(
        os: kr_plugin_sdk::matching::OperatingSystem,
        architecture: kr_plugin_sdk::matching::Architecture,
    ) -> kr_plugin_sdk::catalogue::QualifiedBuild {
        kr_plugin_sdk::catalogue::QualifiedBuild {
            application: kr_plugin_sdk::text::Label::new("claude-code").expect("a label"),
            distribution: kr_plugin_sdk::text::Label::new("npm @anthropic-ai/claude-code")
                .expect("a label"),
            version: kr_plugin_sdk::version::PackageVersion::parse("2.1.278").expect("a version"),
            os,
            architecture,
            executable_digest: kr_plugin_sdk::digest::PayloadDigest::of(EXECUTABLE),
        }
    }

    /// Names the stand-in executable at 2.1.278, built for this host.
    #[cfg(unix)]
    fn built_here(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
        let here = kr_plugin_catalogue::this_host();
        entry.builds = vec![stand_in_on(
            here.os.expect("a named platform"),
            here.architecture.expect("a named platform"),
        )];
    }

    /// Names the stand-in executable at 2.1.278, built only for a platform other than this host's.
    #[cfg(unix)]
    fn built_elsewhere(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
        use kr_plugin_sdk::matching::{Architecture, OperatingSystem};
        let here = kr_plugin_catalogue::this_host();
        entry.builds = vec![if here.os == Some(OperatingSystem::MacOs) {
            stand_in_on(OperatingSystem::Linux, Architecture::X86_64)
        } else {
            stand_in_on(OperatingSystem::MacOs, Architecture::Aarch64)
        }];
    }

    /// The bridge generation's release 0.3.0 signed again as generation `number` of a repository
    /// of this test's own, its entry edited by `edit`, and put where the host reads its
    /// repository from.
    #[cfg(unix)]
    async fn signed_again(
        host: &Host,
        home: &Path,
        keys: Option<generations::KeySet>,
        number: u64,
        edit: Option<fn(&mut kr_plugin_sdk::catalogue::IndexEntry)>,
    ) -> generations::KeySet {
        built_again(host, home, keys, number, edit).await.keys()
    }

    /// What [`signed_again`] publishes, as the generation it built.
    #[cfg(unix)]
    async fn built_again(
        host: &Host,
        home: &Path,
        keys: Option<generations::KeySet>,
        number: u64,
        edit: Option<fn(&mut kr_plugin_sdk::catalogue::IndexEntry)>,
    ) -> generations::Generation {
        let package = home.join("claude-code-0.3.0");
        if !package.exists() {
            copy_tree(
                &generation().join("targets/packages/kalareach/claude-code/0.3.0"),
                &package,
            );
        }
        let built = generations::Generation::build(
            &home.join(format!("generation-{number}")),
            generations::GenerationSpec {
                generation: number,
                package: Some(package),
                keys,
                edit_entry: edit,
                ..generations::GenerationSpec::default()
            },
        )
        .await;
        let _ = std::fs::remove_dir_all(&host.working);
        copy_tree(&built.directory(), &host.working);
        built
    }

    /// Synchronises the repository this test enrolled.
    #[cfg(unix)]
    async fn sync(host: &Host) {
        let _: wire::CatalogueSyncResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(
                    Method::CatalogueSync,
                    host.environment_id,
                    &wire::CatalogueSyncParams {
                        environment_id: host.environment_id,
                        catalogue_id: "development".to_owned(),
                    },
                ),
                Method::CatalogueSync,
                Some(host.confirmations()),
            )
            .await);
    }

    /// The recipe's version is read from the signed builds the installed release's current entry
    /// names: with none for this host, and with one only for another platform, the recipe places
    /// nothing; a synchronisation that adds the build for this host applies it, with no change to
    /// the plugin, and the facts then name the release.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_recipe_applies_once_a_synchronised_record_names_this_hosts_build() {
        let site = Site {
            signed_records: Vec::new(),
            ..Site::new()
        };
        let host = host(&site);
        let home = tempfile::tempdir().expect("a temporary directory");
        let keys = signed_again(&host, home.path(), None, 1, None).await;
        let digest = synchronised(&host).await;
        let before = site.tree();

        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        assert_eq!(site.tree(), before, "no record: nothing was placed");

        signed_again(
            &host,
            home.path(),
            Some(keys.clone()),
            2,
            Some(built_elsewhere),
        )
        .await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            before,
            "a record for another platform places nothing"
        );
        assert!(bridge_facts(&host, &digest).is_none());

        signed_again(&host, home.path(), Some(keys), 3, Some(built_here)).await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            applied(&before, &generation()),
            "the synchronised record applies the recipe"
        );
        assert!(bridge_facts(&host, &digest).is_some());
    }

    /// Marks release 0.3.0's entry revoked, as a later generation publishes it.
    #[cfg(unix)]
    fn revoked(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
        entry.revocation = Nullable(Some(kr_plugin_sdk::catalogue::RevocationRecord {
            reason: kr_plugin_sdk::catalogue::RevocationReason::Vulnerable,
            revoked_at: kr_plugin_sdk::scalars::TimestampMs::new(1_760_000_100_000),
            statement: kr_plugin_sdk::text::Summary::new("Replaced by 0.3.1")
                .expect("a valid statement"),
        }));
    }

    /// KR-REQ-11.42, KR-REQ-25.22: a release its repository revokes keeps no registration in the
    /// application's directory. A synchronisation that publishes the revocation takes the recipe
    /// out and the installation stays; the control is a generation that revokes nothing, which
    /// leaves the registration where it is.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_revoked_release_keeps_no_registration() {
        let site = Site::new();
        let host = host(&site);
        let home = tempfile::tempdir().expect("a temporary directory");
        let keys = signed_again(&host, home.path(), None, 1, None).await;
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &generation());
        assert_eq!(site.tree(), placed, "applied");

        signed_again(&host, home.path(), Some(keys.clone()), 2, None).await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            placed,
            "a generation that revokes nothing leaves the registration"
        );
        assert!(bridge_facts(&host, &digest).is_some());

        signed_again(&host, home.path(), Some(keys), 3, Some(revoked)).await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            before,
            "the revoked release's registration is out"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .is_some(),
            "the installation stays"
        );
    }

    /// KR-REQ-11.42, KR-REQ-18.06: a package the organisation's adapter allowlist does not name
    /// keeps no registration, and lifting the list, or naming the package, puts it back. The
    /// controls are a list that names the package and no list at all.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_package_the_allowlist_does_not_name_keeps_no_registration() {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &host.working);
        assert_eq!(site.tree(), placed, "applied");

        let naming = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };
        let put = |set| put_allowed(&host.module, set);

        assert!(put(naming("kalareach/claude-code")).await);
        assert_eq!(site.tree(), placed, "a list that names it leaves it");
        assert!(bridge_facts(&host, &digest).is_some());

        assert!(put(naming("kalareach/codex")).await);
        assert_eq!(
            site.tree(),
            before,
            "a list that does not name it takes it out"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        {
            let catalogue = host.module.catalogue().lock().await;
            assert!(
                catalogue
                    .installation(host.environment_id, &claude_code())
                    .expect("readable")
                    .is_some(),
                "the installation stays"
            );
        }

        assert!(
            !put(naming("kalareach/codex")).await,
            "the same list moves nothing"
        );
        assert_eq!(site.tree(), before);
        assert!(put(None).await);
        assert_eq!(site.tree(), placed, "with no list it is back");
        assert!(bridge_facts(&host, &digest).is_some());
    }

    /// KR-REQ-18.06: a list that is already in force is not waited for, and a list that a change
    /// restored while an older put was under way is the one left in force. The put reads the list
    /// again once it has set it: a change made meanwhile found the older list in force and was
    /// answered, so the list it left is the one the host must hold. The control is a list that
    /// names the package, which is kept, and the catalogue held by another change, which a put that
    /// has something to change reports as busy.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_18_06_the_list_the_policy_states_last_is_the_one_left_in_force() {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &host.working);
        assert_eq!(site.tree(), placed, "applied");
        let naming = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };
        let soon = || tokio::time::Instant::now() + std::time::Duration::from_millis(200);

        // The policy states a list that leaves the package out when the put first reads it, and
        // no list from then on, as it does when a newer change restores the list in force.
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let moved = host
            .module
            .put_allowed_adapters(
                || {
                    if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                        naming("kalareach/codex")
                    } else {
                        None
                    }
                },
                tokio::time::Instant::now() + std::time::Duration::from_secs(60),
            )
            .await
            .expect("put");
        assert!(moved, "the put changed the list on its way");
        assert_eq!(host.module.adapters_in_force(), None);
        assert_eq!(
            site.tree(),
            placed,
            "the list the policy states last is in force, so the package keeps its registration"
        );
        assert!(bridge_facts(&host, &digest).is_some());

        // A list that is in force is not waited for, though the catalogue is held; one that has to
        // change is told that the catalogue is busy, and changes nothing.
        let held = host.module.catalogue().lock().await;
        assert!(
            !host
                .module
                .put_allowed_adapters(|| None, soon())
                .await
                .expect("a list in force needs no catalogue"),
        );
        let busy = host
            .module
            .put_allowed_adapters(|| naming("kalareach/codex"), soon())
            .await
            .expect_err("the catalogue is held");
        assert_eq!(busy.code, ErrorCode::ResourceUnavailable, "{busy:?}");
        drop(held);
        assert_eq!(host.module.adapters_in_force(), None);
        assert_eq!(site.tree(), placed);
    }

    /// KR-REQ-18.06: a list the catalogue could not be moved to after it had been moved once stays
    /// as it was left, and the bridges follow it: the refusal is told, the package the list leaves
    /// out loses its registration, and the next put brings the catalogue to the list the policy
    /// states.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_18_06_a_refusal_after_the_list_moved_leaves_the_bridges_following_it() {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &host.working);
        let naming = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };

        // The policy states a list that leaves the package out when the put reads it, and no list
        // when the put reads it again; the revision cannot be raised for that second list.
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let refused = host
            .module
            .put_allowed_adapters(
                || match reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 | 1 => naming("kalareach/codex"),
                    3 => {
                        host.module.fail_next_revision_raise();
                        None
                    }
                    _ => None,
                },
                tokio::time::Instant::now() + std::time::Duration::from_secs(60),
            )
            .await
            .expect_err("the second list could not be put in force");
        assert_eq!(refused.code, ErrorCode::StorageUnavailable, "{refused:?}");
        assert_eq!(
            host.module.adapters_in_force(),
            naming("kalareach/codex"),
            "the list that was put in force is the one in force"
        );
        assert_eq!(
            site.tree(),
            before,
            "and the bridges follow it: the package it leaves out has no registration"
        );

        assert!(
            put_allowed(&host.module, None).await,
            "the next put brings the catalogue to the list the policy states"
        );
        assert_eq!(site.tree(), placed);
    }

    /// KR-REQ-18.06: a change that is made while another holds the catalogue to set a list is not
    /// answered from the list in force, which that other change may replace: it waits for the
    /// catalogue.
    #[tokio::test]
    async fn kr_req_18_06_a_list_in_force_is_not_answered_from_while_another_change_sets_one() {
        let site = Site::new();
        let host = host(&site);
        let naming = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };
        let far = tokio::time::Instant::now() + std::time::Duration::from_secs(60);

        // A change reads a list once it holds the catalogue, and a newer change, which restores
        // the list in force, is made then.
        let asked_while_setting = std::cell::RefCell::new(None);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let moved = host
            .module
            .put_allowed_adapters(
                || match reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 | 1 => {
                        if reads.load(std::sync::atomic::Ordering::SeqCst) == 2 {
                            // The older change holds the catalogue now.
                            let mut newer =
                                std::pin::pin!(host.module.put_allowed_adapters(|| None, far));
                            let mut context =
                                std::task::Context::from_waker(std::task::Waker::noop());
                            *asked_while_setting.borrow_mut() =
                                Some(std::future::Future::poll(newer.as_mut(), &mut context));
                        }
                        naming("kalareach/codex")
                    }
                    _ => None,
                },
                tokio::time::Instant::now() + std::time::Duration::from_secs(60),
            )
            .await
            .expect("put");
        assert!(moved);
        assert_eq!(host.module.adapters_in_force(), None);
        let answered = asked_while_setting
            .into_inner()
            .expect("the newer change was made while the older one held the catalogue");
        assert!(
            answered.is_pending(),
            "the newer change was answered from the list in force: {answered:?}"
        );
    }

    /// KR-REQ-11.42: the index that says whether a release is revoked is read once, after what
    /// needs no index and before the package. Where it cannot be read nothing is known to stand
    /// and the registration is not kept on its account, and a package the organisation's list
    /// excludes loses its registration whatever state the index is in. The control is the index
    /// repaired: the registration comes back with the next change that follows bridges.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_an_unreadable_index_keeps_no_registration_and_a_repaired_one_restores_it()
    {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &host.working);
        assert_eq!(site.tree(), placed, "applied");

        let index = {
            let catalogue = host.module.catalogue().lock().await;
            let id = RepositoryId::new("development").expect("a valid identifier");
            let active = catalogue
                .repository_views()
                .expect("readable")
                .into_iter()
                .find(|view| view.enrolment.id == id)
                .and_then(|view| view.active)
                .expect("an activated generation");
            catalogue
                .store(&id)
                .expect("enrolled")
                .index_path(active.index_digest)
        };
        let intact = std::fs::read(&index).expect("the index");
        let name = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };

        // A change that follows the bridge while the index cannot be read: nothing says the
        // release is not revoked, so the registration is not kept on its account.
        std::fs::write(&index, b"not an index").expect("damaged");
        assert!(put_allowed(&host.module, name("kalareach/claude-code")).await);
        assert_eq!(
            site.tree(),
            before,
            "an unreadable index keeps no registration, though the list names the package"
        );

        // Control: repaired, the next change that follows bridges puts it back.
        std::fs::write(&index, &intact).expect("repaired");
        assert!(put_allowed(&host.module, None).await);
        assert_eq!(site.tree(), placed, "the repaired index restores it");

        // A package the list excludes loses its registration whatever state the index is in.
        std::fs::write(&index, b"not an index").expect("damaged");
        assert!(put_allowed(&host.module, name("kalareach/codex")).await);
        assert_eq!(
            site.tree(),
            before,
            "a package the list excludes loses its registration with the index unreadable"
        );
    }

    /// The extracted package of the installed release, where a test can damage it.
    #[cfg(unix)]
    async fn package_directory(host: &Host, digest: &str) -> std::path::PathBuf {
        let catalogue = host.module.catalogue().lock().await;
        let installation = catalogue
            .installation(host.environment_id, &claude_code())
            .expect("readable")
            .expect("installed");
        assert_eq!(installation.package_digest.to_string(), digest);
        catalogue
            .store_of(&installation)
            .package_dir(installation.package_digest)
    }

    /// The path of the active generation's index in the catalogue's store.
    #[cfg(unix)]
    async fn index_file(host: &Host) -> std::path::PathBuf {
        let catalogue = host.module.catalogue().lock().await;
        let id = RepositoryId::new("development").expect("a valid identifier");
        let active = catalogue
            .repository_views()
            .expect("readable")
            .into_iter()
            .find(|view| view.enrolment.id == id)
            .and_then(|view| view.active)
            .expect("an activated generation");
        catalogue
            .store(&id)
            .expect("enrolled")
            .index_path(active.index_digest)
    }

    /// KR-REQ-11.42, KR-REQ-25.22: what the signed index says about a release decides its
    /// registration whatever state the extracted package is in. A package that is not whole here
    /// is not read, and its registration is left as it is, but a release its repository revokes,
    /// or one whose revocation cannot be read, keeps no registration on that account. The
    /// controls are the same damaged package under a generation that revokes nothing, which keeps
    /// the registration, and the package restored, which brings it back.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_damaged_package_keeps_a_registration_only_while_nothing_says_it_must_go()
     {
        let site = Site::new();
        let host = host(&site);
        let home = tempfile::tempdir().expect("a temporary directory");
        let keys = signed_again(&host, home.path(), None, 1, None).await;
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &generation());
        assert_eq!(site.tree(), placed, "applied");

        // The extracted package loses a payload: it is not whole, so what it wants is not read.
        let package = package_directory(&host, &digest).await;
        let payload = package.join("README.md");
        let kept = std::fs::read(&payload).expect("a payload of the package");
        std::fs::remove_file(&payload).expect("a damaged package");
        let name = |name: &str| {
            Some(std::collections::BTreeSet::from([
                PluginId::new(name).expect("a plugin identifier")
            ]))
        };

        // Control: a generation that revokes nothing leaves the registration of a package that is
        // not whole where it is.
        signed_again(&host, home.path(), Some(keys.clone()), 2, None).await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            placed,
            "a damaged package with nothing against it keeps its registration"
        );
        assert!(bridge_facts(&host, &digest).is_some());

        // The index that says whether the release is revoked cannot be read: nothing says it
        // stands, so the registration goes although the package cannot be read either.
        let index = index_file(&host).await;
        let intact = std::fs::read(&index).expect("the index");
        std::fs::write(&index, b"not an index").expect("damaged");
        assert!(put_allowed(&host.module, name("kalareach/claude-code")).await);
        assert_eq!(
            site.tree(),
            before,
            "an unreadable index keeps no registration, whatever state the package is in"
        );

        // Control: the index repaired, the registration of the damaged package stays as it was
        // found, which is out; restoring the package puts it back.
        std::fs::write(&index, &intact).expect("repaired");
        std::fs::write(&payload, &kept).expect("restored");
        assert!(put_allowed(&host.module, None).await);
        assert_eq!(site.tree(), placed, "the package restored, it is back");

        // A release its repository revokes keeps no registration with the package damaged.
        std::fs::remove_file(&payload).expect("a damaged package");
        signed_again(&host, home.path(), Some(keys), 3, Some(revoked)).await;
        sync(&host).await;
        assert_eq!(
            site.tree(),
            before,
            "a revoked release's registration is out with the package damaged"
        );
        assert!(bridge_facts(&host, &digest).is_none());
    }

    /// KR-REQ-11.42: the statement an owner is asked to confirm for an installation of a release
    /// that is installed already is read from the installed package, which the host holds whole
    /// and verified, so a host that cannot reach its repository and has dropped the cached copy
    /// still describes the confirmation it asks for. The control is the same host with the
    /// installed package gone too: the manifest is then neither held nor reachable, and nothing
    /// is described for a statement that cannot be read.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_the_statement_of_an_installed_release_is_read_where_it_is_installed() {
        use kr_protocol::confirmation::{ConfirmationDisplay, ConfirmationSubject};
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let params = wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: GRANT.iter().map(|name| (*name).to_owned()).collect(),
            owner_confirmation: Nullable::null(),
        };
        let subject = ConfirmationSubject::PluginInstall(Box::new(params));

        // The cached copy is dropped and the repository no longer serves the manifest.
        let cached = {
            let catalogue = host.module.catalogue().lock().await;
            let installation = catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .expect("installed");
            catalogue
                .store_of(&installation)
                .payload_path(installation.package_digest)
        };
        let _ = std::fs::remove_file(&cached);
        std::fs::remove_file(
            host.working
                .join("targets/packages/kalareach/claude-code/0.3.0/plugin.json"),
        )
        .expect("the repository's copy");

        let resolved = host
            .module
            .resolve_confirmation(&subject)
            .await
            .expect("the installed package says what its bridge does");
        match resolved.display {
            ConfirmationDisplay::PluginInstall {
                grant_statement, ..
            } => assert_eq!(grant_statement.0, Some(release_statement())),
            other => panic!("an installation is shown as one, not {other:?}"),
        }

        // Control: with the installed package gone as well, the statement can be read from
        // nowhere.
        std::fs::remove_dir_all(package_directory(&host, &digest).await).expect("a package");
        assert!(
            host.module.resolve_confirmation(&subject).await.is_err(),
            "nothing is described for a statement that cannot be read"
        );
    }

    /// KR-REQ-12.25: the consent a person gives to Claude Code's Channels bridge is a
    /// confirmation of the words its own manifest makes of it, and it is asked for before anything
    /// is installed. The host describes the installation from the repository: the statement is the
    /// one the release's manifest makes of its bridge, the host's notice of a native bridge goes
    /// with it, and the digest the owner's device builds from what it is shown is the digest the
    /// host asks to be confirmed. The control is the same plan with one word of the statement
    /// changed, which has another digest, so a confirmation of other words cannot stand for these.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_12_25_the_owner_confirms_the_words_the_channels_bridge_makes_of_itself() {
        use kr_protocol::confirmation::{
            ConfirmationDisplay, ConfirmationSubject, NATIVE_BRIDGE_NOTICE, install_notices,
        };
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let subject = ConfirmationSubject::PluginInstall(Box::new(wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest,
            grant: GRANT.iter().map(|name| (*name).to_owned()).collect(),
            owner_confirmation: Nullable::null(),
        }));

        let resolved = host
            .module
            .resolve_confirmation(&subject)
            .await
            .expect("the repository says what the release's bridge does");
        let ConfirmationDisplay::PluginInstall {
            grant,
            grant_statement,
            ..
        } = &resolved.display
        else {
            panic!("an installation is shown as one: {:?}", resolved.display);
        };
        assert_eq!(
            grant_statement.0,
            Some(release_statement()),
            "the owner is shown the words the manifest makes of the bridge, whole"
        );
        assert_eq!(
            install_notices(grant),
            [NATIVE_BRIDGE_NOTICE],
            "and the host's own notice of a native bridge goes with them"
        );

        // The owner's device builds the digest from what it is shown.
        let shown = PluginInstallPlan::of_display(&resolved.display).expect("a display of a plan");
        assert_eq!(shown.action_digest().expect("a digest"), resolved.digest);

        // Control: other words are another confirmation.
        let other_words = release_statement().replacen("three registration files", "no files", 1);
        assert_ne!(other_words, release_statement(), "the words did change");
        let other = PluginInstallPlan {
            grant_statement: Some(other_words),
            ..shown
        };
        assert_ne!(
            other.action_digest().expect("a digest"),
            resolved.digest,
            "a confirmation of other words is not this one"
        );
    }

    /// KR-REQ-12.25: a confirmation the owner gave to other words installs nothing. The
    /// confirmation of what the host shows for the installation, which is the digest it resolved
    /// from the repository, installs the release: the result names the bridge capability as one
    /// the owner's confirmation permits, and the installation record holds it. The same
    /// confirmation spent again installs nothing. Nothing is written in Claude Code's directory by
    /// either: the recipe applies when the installation is enabled.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_12_25_a_confirmation_of_other_words_installs_nothing_and_the_manifests_words_install_it()
     {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let other_words = release_statement().replacen("three registration files", "no files", 1);
        assert_ne!(other_words, release_statement(), "the words did change");

        let refused = refusal(
            install_release(
                &host,
                "development",
                &claude_code(),
                &other_words,
                &digest,
                true,
            )
            .await,
        );
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "a confirmation of other words does not authorise this installation: {refused:?}"
        );
        assert!(
            host.module
                .catalogue()
                .lock()
                .await
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .is_none(),
            "no installation was recorded"
        );
        assert_eq!(site.tree(), before, "nothing was written");

        // Control: the owner confirms what the host shows for this installation, which is the
        // digest the host resolved from the repository, and that confirmation installs it.
        let params = wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: GRANT.iter().map(|name| (*name).to_owned()).collect(),
            owner_confirmation: Nullable::null(),
        };
        let resolved = host
            .module
            .resolve_confirmation(
                &kr_protocol::confirmation::ConfirmationSubject::PluginInstall(Box::new(
                    params.clone(),
                )),
            )
            .await
            .expect("the host describes the installation");
        let confirmed = wire::PluginInstallParams {
            owner_confirmation: Nullable::some(
                host.ceremony
                    .approve(SensitiveAction::GrantExecutableCapability, resolved.digest),
            ),
            ..params
        };
        let attempt = |params: wire::PluginInstallParams| {
            let host = &host;
            async move {
                host.module
                    .write_frame_admitted(
                        &mutation(Method::PluginInstall, host.environment_id, &params),
                        Method::PluginInstall,
                        Some(host.confirmations()),
                    )
                    .await
            }
        };
        let installed: wire::PluginInstallResult = ok(attempt(confirmed.clone()).await);
        assert_eq!(installed.plugin.package_digest, digest);
        let bridge = installed
            .capabilities
            .iter()
            .find(|grant| grant.capability.as_str() == "plugin.native_bridge.install/1")
            .expect("the bridge capability is among those asked for");
        assert_eq!(
            bridge.requirement,
            wire::PluginGrantRequirement::ConfirmedInstallationGrant
        );
        assert!(bridge.permitted, "the owner's confirmation permits it");
        {
            let catalogue = host.module.catalogue().lock().await;
            let installation = catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .expect("installed");
            assert!(
                installation
                    .grant
                    .holds(kr_plugin_sdk::capability::PluginCapability::NativeBridgeInstall),
                "the installation record holds what the owner confirmed"
            );
        }
        assert_eq!(
            site.tree(),
            before,
            "installing places nothing until enabled"
        );

        // The same confirmation, spent again once the installation is removed, installs nothing.
        let _: wire::PluginRemoveResult = ok(plugin_change(&host, Method::PluginRemove).await);
        let refused = refusal(attempt(confirmed).await);
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "a confirmation spent once is not spent again: {refused:?}"
        );
        assert!(
            host.module
                .catalogue()
                .lock()
                .await
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .is_none(),
            "nothing was installed by the spent confirmation"
        );
    }

    /// KR-REQ-11.42: the organisation's list is in force when the catalogue opens, before any
    /// bridge is brought to what its installation wants, so a restart puts back no registration
    /// the list excludes. The control is a restart with no list, which puts it back.
    ///
    /// Windows applies no native bridge (`refused_on_windows`), so this runs on the other
    /// platforms.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_restart_under_the_allowlist_puts_back_no_excluded_registration() {
        let site = Site::new();
        let mut host = host(&site);
        let digest = synchronised(&host).await;
        let before = site.tree();
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let placed = applied(&before, &host.working);
        let list = Some(std::collections::BTreeSet::from([PluginId::new(
            "kalareach/codex",
        )
        .expect("a plugin identifier")]));
        assert!(put_allowed(&host.module, list.clone()).await);
        assert_eq!(site.tree(), before, "excluded");

        let environment = host._temp.environment();
        let open = |allowed| {
            CatalogueModule::open_with(
                &environment,
                &kr_controller::config::Outbound::Direct,
                site.bridges(&environment),
                Arc::new(kr_plugin_catalogue::UnboundBroker),
                kr_protocol::hostinfo::configuration::EnrolmentBudgets::default(),
                None,
                allowed,
            )
            .expect("an openable catalogue")
        };
        host.module = open(list);
        assert_eq!(
            site.tree(),
            before,
            "the restarted daemon leaves an excluded package's registration out"
        );
        assert!(bridge_facts(&host, &digest).is_none());

        host.module = open(None);
        assert_eq!(site.tree(), placed, "with no list the start puts it back");
    }
    /// KR-REQ-07.47: an installation that needs the owner's confirmation, on a host that is not on
    /// the network, answers `HOST_NOT_CONFIGURED`, with or without a proof; the control is the same
    /// installation on a host that has the ceremony.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_07_47_a_confirmed_installation_off_the_network_answers_host_not_configured() {
        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let grant: Vec<String> = GRANT.iter().map(|name| (*name).to_owned()).collect();
        let ceiling = listed_ceiling(&host, "development").await;
        let plan = PluginInstallPlan {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            ceiling: ceiling.into_iter().collect(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: grant.iter().cloned().collect(),
            grant_statement: Some(release_statement()),
        };
        let params = |owner_confirmation| wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: "development".to_owned(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: grant.clone(),
            owner_confirmation,
        };
        let proof = host.ceremony.approve(
            SensitiveAction::GrantExecutableCapability,
            plan.action_digest().expect("a digest"),
        );
        for given in [Nullable::some(proof), Nullable::null()] {
            let refused = refusal(
                host.module
                    .write_frame_admitted(
                        &mutation(Method::PluginInstall, host.environment_id, &params(given)),
                        Method::PluginInstall,
                        None,
                    )
                    .await,
            );
            assert_eq!(refused.code, ErrorCode::HostNotConfigured, "{refused:?}");
            assert!(refused.message.contains("select a network"), "{refused:?}");
        }
        assert!(
            host.module
                .catalogue()
                .lock()
                .await
                .installations()
                .expect("readable")
                .is_empty(),
            "nothing was installed"
        );

        // Control: the host that has the ceremony, and an answer recorded for this installation.
        host.ceremony.record(
            SensitiveAction::GrantExecutableCapability,
            plan.action_digest().expect("a digest"),
        );
        let _: wire::PluginInstallResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &params(Nullable::null()),
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await);
    }

    /// The bundle of the bridge generation, trusting its own root as a development lineage: every
    /// package the generation publishes, with its Claude Code release 0.3.0.
    #[cfg(unix)]
    fn seed_bundle() -> kr_plugin_catalogue::SeedBundle {
        let root = std::fs::read(generation().join("root.json")).expect("a root");
        kr_plugin_catalogue::SeedBundle::from_directory(
            &generation(),
            kr_plugin_catalogue::SeedTrust::trusting_root_of(&root)
                .expect("a root this test trusts"),
        )
        .expect("a bundle of the generation")
    }

    #[cfg(unix)]
    async fn use_fixture_trust(host: &Host, bundle: &kr_plugin_catalogue::SeedBundle) {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue lock")
        .trust_as(bundle.trust().clone());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_compiled_trust_decides_whether_to_honour_a_development_seed() {
        let site = Site::new();
        let host = host(&site);
        let bundle = seed_bundle();
        let trust = kr_plugin_catalogue::SeedTrust::compiled();
        assert!(trust.permit(bundle.highest_root()).is_err());
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            host.module.seed(&bundle),
        )
        .await
        .expect("the seed ends");
        assert!(outcome.enrolled, "{}", outcome.report());
        let evidence = host
            .module
            .evidence_within(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
            .await
            .expect("readable");
        assert_eq!(evidence.len(), 1);
        let refused = trust.tester().is_some();
        assert_eq!(evidence[0].tester_not_trusted, refused);
        assert_eq!(
            evidence[0]
                .detail
                .contains(kr_plugin_catalogue::tester::NOT_TRUSTED),
            refused
        );
        assert_eq!(
            evidence[0]
                .detail
                .contains("its root is not one this build trusts, so the seed leaves it"),
            !refused
        );
    }

    /// Release 0.3.0's hash in the repository the seed made.
    #[cfg(unix)]
    async fn seeded_digest(host: &Host) -> String {
        // The wait for the catalogue's lock is bounded: a holder that never lets go fails the case.
        let catalogue = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound");
        catalogue
            .index(&RepositoryId::new("official").expect("a valid identifier"))
            .expect("an activated index")
            .find(
                &claude_code(),
                &kr_plugin_sdk::version::PackageVersion::parse("0.3.0").expect("a version"),
            )
            .expect("release 0.3.0")
            .manifest_digest
            .to_string()
    }

    /// KR-REQ-11.42 for a seeded package: the seed installs the bridge's package enabled with an
    /// empty grant and applies nothing; `plugin.grant` adding a capability to it is refused,
    /// naming `plugin.install`, without spending the owner's proof; and the install of the same
    /// release with the owner's confirmation of the publisher's statement grants it and applies the
    /// recipe. The control is the same install with no confirmation, which changes nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_seeded_bridge_is_granted_by_installing_it_and_by_nothing_else() {
        let site = Site::new();
        let host = host(&site);
        let before = site.tree();

        let bundle = seed_bundle();
        use_fixture_trust(&host, &bundle).await;
        let outcome = host.module.seed(&bundle).await;

        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(
            outcome.installed.contains(&claude_code()),
            "{}",
            outcome.report()
        );
        assert_eq!(site.tree(), before, "seeding applies no bridge");
        // The test's own root is not one this build trusts, so the doctor says that this build
        // does not move the repository it seeded.
        let evidence = host
            .module
            .evidence_within(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
            .await
            .expect("readable");
        assert!(
            evidence[0]
                .detail
                .contains("its root is not one this build trusts, so the seed leaves it"),
            "{evidence:?}"
        );
        assert!(
            host.module
                .native_bridges()
                .reports()
                .expect("reads")
                .is_empty(),
            "and keeps no record of one"
        );
        let digest = seeded_digest(&host).await;
        {
            let catalogue = host.module.catalogue().lock().await;
            let installation = catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .expect("installed by the seed");
            assert!(installation.enabled);
            assert!(installation.grant.capabilities().is_empty());
            assert_eq!(installation.repository.as_str(), "official");
        }

        // `plugin.grant` adds nothing to a package that asks for a bridge, whatever it adds, and
        // spends no proof for the refusal.
        for added in ["native_bridge.install", "upstream.action"] {
            let grant = vec![added.to_owned()];
            let plan = PluginGrantPlan {
                environment_id: host.environment_id,
                plugin_id: claude_code(),
                version: "0.3.0".to_owned(),
                package_digest: digest.clone(),
                grant: grant.iter().cloned().collect(),
            };
            let digest_of_plan = plan.action_digest().expect("a digest");
            let proof = host
                .ceremony
                .approve(SensitiveAction::GrantExecutableCapability, digest_of_plan);
            let params = wire::PluginGrantParams {
                environment_id: host.environment_id,
                plugin_id: claude_code(),
                package_digest: digest.clone(),
                grant,
                owner_confirmation: proof.clone(),
            };
            let refused = refusal(
                host.module
                    .write_frame_admitted(
                        &mutation(Method::PluginGrant, host.environment_id, &params),
                        Method::PluginGrant,
                        Some(host.confirmations()),
                    )
                    .await,
            );
            assert_eq!(
                refused.code,
                ErrorCode::PluginGrantRequired,
                "{added}: {refused:?}"
            );
            assert!(refused.message.contains("plugin.install"), "{refused:?}");
            host.confirmations()
                .accept(
                    &ExactAction {
                        action: SensitiveAction::GrantExecutableCapability,
                        digest: digest_of_plan,
                        destination: None,
                        rights: &kr_protocol::scalars::CanonicalSet::new(),
                    },
                    &proof,
                )
                .expect("the refusal did not spend the owner's proof");
        }
        assert_eq!(site.tree(), before, "nothing was applied");

        // The install of the same release, with its whole grant.
        let grant: Vec<String> = GRANT.iter().map(|name| (*name).to_owned()).collect();
        let ceiling = listed_ceiling(&host, "official").await;
        let plan = PluginInstallPlan {
            environment_id: host.environment_id,
            catalogue_id: "official".to_owned(),
            ceiling: ceiling.into_iter().collect(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: grant.iter().cloned().collect(),
            grant_statement: Some(release_statement()),
        };
        let params = |owner_confirmation| wire::PluginInstallParams {
            environment_id: host.environment_id,
            catalogue_id: "official".to_owned(),
            plugin_id: claude_code(),
            version: "0.3.0".to_owned(),
            package_digest: digest.clone(),
            grant: grant.clone(),
            owner_confirmation,
        };
        let refused = refusal(
            host.module
                .write_frame_admitted(
                    &mutation(
                        Method::PluginInstall,
                        host.environment_id,
                        &params(Nullable::null()),
                    ),
                    Method::PluginInstall,
                    Some(host.confirmations()),
                )
                .await,
        );
        assert_eq!(
            refused.code,
            ErrorCode::OwnerConfirmationRequired,
            "{refused:?}"
        );
        assert_eq!(
            site.tree(),
            before,
            "an unconfirmed install changes nothing"
        );

        let confirmation = host.ceremony.approve(
            SensitiveAction::GrantExecutableCapability,
            plan.action_digest().expect("a digest"),
        );
        let _: wire::PluginInstallResult = ok(host
            .module
            .write_frame_admitted(
                &mutation(
                    Method::PluginInstall,
                    host.environment_id,
                    &params(Nullable::some(confirmation)),
                ),
                Method::PluginInstall,
                Some(host.confirmations()),
            )
            .await);
        assert_eq!(
            site.tree(),
            applied(&before, &host.working),
            "the confirmed install applies the recipe"
        );
        assert!(bridge_facts(&host, &digest).is_some());
    }

    /// A host over a store that a build with the tester set seeded: the generation's root is the
    /// tester root, its pin names the one package the generation publishes, and the host's
    /// catalogue reads the trust the seed was given. A host started again over the same
    /// environment is a build with no tester set.
    #[cfg(unix)]
    async fn tester_seeded(site: &Site, home: &Path) -> Host {
        tester_seeded_signed_by(site, home, Arc::new(kr_plugin_catalogue::UnboundBroker))
            .await
            .0
    }

    /// What [`tester_seeded`] makes, over the broker given, with the keys that signed the
    /// generation's root: a later root that those keys signed over is the same lineage, which
    /// another repository may hold the package's publisher under.
    #[cfg(unix)]
    async fn tester_seeded_signed_by(
        site: &Site,
        home: &Path,
        broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>,
    ) -> (Host, generations::KeySet, kr_plugin_catalogue::SeedTrust) {
        let host = host_with_broker(site, kr_ipc::testing::TempHost::create(), broker);
        let generation = built_again(&host, home, None, 1, None).await;
        let trust = generations::tester_trust_pinning_the_published(&generation);
        // The wait for the catalogue's lock is bounded: a holder that never lets go fails the case.
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .trust_as(trust.clone());
        // The seed waits for the catalogue's lock inside the module, so its whole run is bounded.
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            host.module.seed(&generations::seed_bundle_trusting(
                &generation,
                trust.clone(),
            )),
        )
        .await
        .expect("the seed ends within the bound");
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(
            outcome.installed.contains(&claude_code()),
            "{}",
            outcome.report()
        );
        (host, generation.keys(), trust)
    }

    /// The doctor says, once, that a build does not trust the tester catalogue it reads: in the
    /// repository's own record, and not again for each package that admission leaves out. The
    /// control: the build that knows the tester set says nothing of the kind.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_doctor_says_once_that_this_build_does_not_trust_the_tester_catalogue() {
        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let mut host = tester_seeded(&site, home.path()).await;
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let said = kr_plugin_catalogue::tester::NOT_TRUSTED;

        let honoured = host
            .module
            .evidence_within(later())
            .await
            .expect("readable");
        assert_eq!(honoured.len(), 1, "{honoured:?}");
        assert!(!honoured[0].tester_not_trusted, "{honoured:?}");
        assert!(!honoured[0].detail.contains(said), "{honoured:?}");
        assert!(
            honoured[0].tester && !honoured[0].index_unread,
            "the repository the seed made under the tester root is the tester catalogue: {honoured:?}"
        );

        restarted(&mut host, &site);
        let evidence = host
            .module
            .evidence_within(later())
            .await
            .expect("readable");
        assert_eq!(evidence.len(), 1, "{evidence:?}");
        assert!(evidence[0].tester_not_trusted, "{evidence:?}");
        assert!(evidence[0].tester, "{evidence:?}");
        assert!(evidence[0].degraded, "it is a warning: {evidence:?}");
        assert_eq!(evidence[0].detail.matches(said).count(), 1, "{evidence:?}");
        // The package's own line says it too, for `plugin.list`; the doctor leaves that one out.
        let snapshot = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let left_out: Vec<_> = snapshot
            .left_out
            .iter()
            .filter(|left| left.plugin_id == claude_code())
            .collect();
        assert_eq!(left_out.len(), 1, "{left_out:?}");
        assert_eq!(
            left_out[0].denial,
            Some(kr_controller::catalogue::admissions::Denial::Untrusted)
        );
        assert!(left_out[0].detail.contains(said));
    }

    /// What the doctor advises for the catalogue's state now: the repositories' evidence as the
    /// controller reads it from the catalogue, with the repositories whose index the computation
    /// could not read named as its round names them, put through the check that makes the advice.
    #[cfg(unix)]
    async fn the_doctors_remedy(host: &Host) -> String {
        use kr_protocol::hostinfo::configuration::EnrolmentBudgets;

        let later = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut repositories = host.module.evidence_within(later).await.expect("readable");
        let snapshot = host
            .module
            .snapshot_within(&[], later)
            .await
            .expect("computed");
        for unread in &snapshot.unread {
            let name = unread.repository.to_string();
            for repository in repositories
                .iter_mut()
                .filter(|repository| repository.name == name)
            {
                repository.index_unread = true;
            }
        }
        assert!(
            repositories
                .iter()
                .any(|repository| repository.index_unread),
            "the computation could not read an index: {repositories:?}"
        );
        let evidence = kr_controller::catalogue::evidence::Evidence {
            repositories,
            warnings: vec!["a catalogue whose index cannot be read".to_owned()],
            exclusions: Default::default(),
        };
        kr_controller::config::catalogue::check(Some(&evidence), EnrolmentBudgets::default())
            .remedy()
            .expect("a degraded check advises")
            .to_owned()
    }

    /// The doctor promises an update of the host only for an unreadable index that an update
    /// repairs: the tester catalogue the seed made, which nothing pins, is repaired by a newer build
    /// that carries a newer catalogue; once the owner pins it to the generation in use, a newer
    /// build leaves it as it is, and the advice says that neither this build nor an update repairs
    /// it. The case builds the evidence by its own hand, in the form the rounds give it, from
    /// the real catalogue's repositories; it does not go through the controller's own reader of
    /// that evidence.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_doctor_promises_no_update_for_the_unreadable_index_of_a_pinned_tester_catalogue() {
        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let host = tester_seeded(&site, home.path()).await;
        let official = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
        let kept = kept_indexes(&host);
        assert!(!kept.is_empty(), "the catalogue's store holds an index");
        let promise = "an update of this host to a newer build";

        // The control: nothing pins the catalogue, so an update repairs it and the advice says so.
        spoil_documents(&kept);
        let advice = the_doctors_remedy(&host).await;
        assert!(
            advice.contains(promise),
            "the control: an update repairs an unpinned tester catalogue: {advice}"
        );

        // The owner pins the generation in use, and the same index cannot be read.
        put_indexes_back(&kept);
        {
            let mut catalogue = host.module.catalogue().lock().await;
            let in_use = catalogue
                .repository_views()
                .expect("readable")
                .into_iter()
                .find(|view| view.enrolment.id == official)
                .and_then(|view| view.active)
                .expect("the seed activated a generation");
            catalogue
                .pin(
                    &official,
                    Some(kr_protocol::ids::RepositoryGeneration::new(
                        in_use.generation,
                    )),
                )
                .expect("the owner pinned it");
        }
        spoil_documents(&kept);
        let advice = the_doctors_remedy(&host).await;
        assert!(
            !advice.contains(promise),
            "a newer build leaves a pinned catalogue as it is, so no update is promised: {advice}"
        );
        assert!(
            advice.contains("neither this build nor an update of this host repairs it"),
            "{advice}"
        );
    }

    /// A daemon that starts again as a build with no tester set raises the admission revision
    /// before it serves anything, and the admissions it then computes give the release that a
    /// worker's binding would hold an empty cap and an end at the next boundary, and no new
    /// binding finds the package. This case shows what the daemon computes and starts no worker;
    /// the case below applies the same admissions in a worker. The control: before the start the
    /// same release holds the grant the owner confirmed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restarted_daemon_computes_an_empty_cap_and_an_end_for_an_untrusted_catalogue() {
        check_restart_standing(None).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_restart_refuses_a_tester_release_even_if_its_mark_is_lost_or_damaged() {
        for damage in [
            "DELETE FROM settings WHERE name GLOB 'seeded:*'",
            "UPDATE settings SET value='1' WHERE name GLOB 'seeded:*'",
            "UPDATE settings SET value='unknown' WHERE name GLOB 'seeded:*'",
            "UPDATE settings SET value=X'ff' WHERE name GLOB 'seeded:*'",
        ] {
            check_restart_standing(Some(damage)).await;
        }
    }

    #[cfg(unix)]
    async fn check_restart_standing(damage: Option<&str>) {
        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let mut host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let held = |snapshot: &kr_controller::catalogue::admissions::Snapshot| {
            snapshot
                .releases
                .iter()
                .find(|state| state.plugin_id == claude_code())
                .cloned()
                .expect("the release the binding holds")
        };

        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let release = held(&before);
        assert!(!release.grant_cap.is_empty(), "{release:?}");
        assert!(!release.ends_at_next_boundary, "{release:?}");
        assert!(
            before
                .packages
                .iter()
                .any(|package| package.plugin_id == claude_code()),
            "new bindings find the package"
        );

        if let Some(sql) = damage {
            let file = host
                ._temp
                .environment()
                .state_dir()
                .join("catalogue")
                .join(kr_plugin_catalogue::db::DATABASE_FILE);
            let writer = rusqlite::Connection::open(file).expect("catalogue");
            writer
                .execute_batch("DROP TABLE setup_history")
                .expect("lose optional history");
            assert_eq!(writer.execute(sql, []).expect("damage mark"), 1);
        }
        restarted(&mut host, &site);
        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(
            after.revision > before.revision,
            "the revision rose at the start: {} {}",
            after.revision,
            before.revision
        );
        let release = held(&after);
        assert!(release.grant_cap.is_empty(), "{release:?}");
        assert!(release.ends_at_next_boundary, "{release:?}");
        assert!(
            after
                .packages
                .iter()
                .all(|package| package.plugin_id != claude_code()),
            "no new binding finds the package"
        );
    }

    /// A daemon with no tester set that starts over a store holding no tester mark (format 2) goes
    /// on where a `seeded:` setting does not name a key: such a store holds no mark and no kept
    /// origin, so the build leaves nothing out of it, and the start did not depend on that setting
    /// before the mark. The control: the same start before the setting is damaged, on the same
    /// store at format 2.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_over_a_store_with_no_tester_mark_goes_on_where_a_seed_setting_does_not_parse()
    {
        let site = Site::new();
        let host = legacy_host(&site);
        let store = host
            ._temp
            .environment()
            .state_dir()
            .join("catalogue")
            .join(kr_plugin_catalogue::db::DATABASE_FILE);
        let connection = rusqlite::Connection::open(&store).expect("the records open");
        connection
            .busy_timeout(std::time::Duration::from_secs(30))
            .expect("a bound on the wait for the records");
        let format: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("the format");
        assert_eq!(format, 2, "a store that holds no tester mark");
        assert!(
            reopened(&host, &site).is_ok(),
            "control: the start over the store as it is"
        );

        connection
            .execute(
                "INSERT INTO settings (name, value) VALUES ('seeded:not a key', 'development')",
                [],
            )
            .expect("a setting this build cannot parse");
        drop(connection);
        let started = reopened(&host, &site);
        assert_eq!(
            started.is_ok(),
            kr_plugin_catalogue::SeedTrust::compiled()
                .tester()
                .is_none(),
            "only a build without tester trust can ignore the damaged legacy setting: {:?}",
            started.as_ref().err().map(ToString::to_string)
        );
    }

    /// The start goes on after a failed settle only over a store that holds no tester mark. Over a
    /// store at the marked format, in a build with no tester set, the same setting that does not
    /// parse stops the start with the catalogue's own words, so that no daemon serves with the
    /// standing of its releases unsettled. The control is the case above, on a store at the
    /// format before the mark.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_over_a_marked_store_stops_where_a_seed_setting_does_not_parse() {
        let site = Site::new();
        let host = legacy_host(&site);
        let store = host
            ._temp
            .environment()
            .state_dir()
            .join("catalogue")
            .join(kr_plugin_catalogue::db::DATABASE_FILE);
        let connection = rusqlite::Connection::open(&store).expect("the records open");
        connection
            .busy_timeout(std::time::Duration::from_secs(30))
            .expect("a bound on the wait for the records");
        connection
            .execute(
                "INSERT INTO settings (name, value) VALUES ('seeded:not a key', 'development')",
                [],
            )
            .expect("a setting this build cannot parse");
        connection
            .pragma_update(
                None,
                "user_version",
                kr_plugin_catalogue::db::MARKED_SCHEMA_VERSION,
            )
            .expect("the marked format");
        drop(connection);

        let started = reopened(&host, &site);
        assert!(
            started.is_err(),
            "the start stops over a marked store whose seed setting does not parse"
        );
        let words = started
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            words.contains("is not an enrolment key this host records"),
            "the catalogue's own words: {words}"
        );
    }

    /// Overwrites every index document of every repository the host's catalogue holds, as a store
    /// whose documents were damaged, and returns how many it changed.
    #[cfg(unix)]
    fn spoil_every_index(host: &Host) -> usize {
        let repositories = host
            ._temp
            .environment()
            .state_dir()
            .join("catalogue")
            .join("repositories");
        let mut spoiled = 0;
        for repository in std::fs::read_dir(&repositories).expect("the repositories directory") {
            let index = repository.expect("an entry").path().join("index");
            let Ok(documents) = std::fs::read_dir(&index) else {
                continue;
            };
            for document in documents {
                let path = document.expect("an entry").path();
                // A document may be kept read-only: it is replaced, not written through.
                std::fs::remove_file(&path).expect("removable");
                std::fs::write(&path, b"not an index").expect("writable");
                spoiled += 1;
            }
        }
        spoiled
    }

    /// A person's disable that is made while the index of the release's catalogue cannot be read
    /// still reaches a worker that holds a binding of it: the snapshot made from the records
    /// alone gives the release the empty cap and the end, the worker, here the worker's own broker
    /// and admissions in this process, applies it, and the binding ends at the boundary. The
    /// control: before the disable the binding is live, not ending, and its cap is not empty.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_disable_made_while_an_index_cannot_be_read_ends_the_binding_a_worker_holds() {
        use kr_protocol::admission::{FrameId, LiveRelease};
        use kr_protocol::broker::IntegrationMode;
        use kr_protocol::ids::{
            ApplicationInstanceId, BrokerBindingId, ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::{U64, Uuid};
        use kr_worker::broker::Broker;
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let environment_id = host.environment_id;
        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the worker's broker opens");
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let hand_over = |snapshot: &kr_controller::catalogue::admissions::Snapshot, round: u64| {
            let frame = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(snapshot.revision),
                round: U64::new(round),
            };
            let parts = snapshot
                .parts(environment_id, frame, Recipient::Explicit)
                .expect("parts");
            let prepared = admissions
                .prepare(&parts)
                .expect("a frame newer than the one held");
            admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            frame
        };

        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let frame = hand_over(&before, 1);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
        broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        broker
            .bind(
                binding,
                instance,
                package.package_digest,
                frame,
                MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: Digest256::from_bytes([3; 32]),
                },
                kr_ipc::now_ms(),
            )
            .expect("the package binds");
        let held = broker
            .binding_record(binding)
            .expect("the control: the binding is live");
        assert!(!held.ending, "the control: it is not ending: {held:?}");
        let state = admissions
            .releases()
            .into_iter()
            .find(|state| state.package_digest == package.package_digest)
            .expect("the worker holds a state for the release");
        assert!(!state.grant_cap.is_empty(), "the control: {state:?}");

        // The index is damaged, a computation for another set of live releases takes the whole
        // snapshot out of the cache, and the person disables the package.
        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        let another = LiveRelease {
            plugin_id: package.plugin_id.clone(),
            publisher_id: package.publisher_id.clone(),
            version: package.version.clone(),
            package_digest: Digest256::from_bytes([9; 32]),
            origin: package.origin.clone(),
        };
        let held_back = host
            .module
            .snapshot_within(std::slice::from_ref(&another), later())
            .await
            .expect("computed");
        assert!(held_back.is_partial(), "{held_back:?}");
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .set_enabled(environment_id, &claude_code(), false)
        .await
        .expect("disabled");

        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(after.is_partial(), "{after:?}");
        assert!(after.packages.is_empty(), "{:?}", after.packages);
        hand_over(&after, 2);
        let held_state = admissions
            .releases()
            .into_iter()
            .find(|state| state.package_digest == package.package_digest);
        assert!(
            held_state.is_some(),
            "the end reaches the worker as a state for the release: {:?}",
            admissions.releases()
        );
        let state = held_state.expect("asserted above");
        assert!(state.grant_cap.is_empty(), "{state:?}");
        assert!(!state.revocation.is_present(), "{state:?}");
        assert!(
            broker.binding_record(binding).is_none(),
            "the binding ended at the boundary"
        );
        assert!(
            broker.live_bindings().is_empty(),
            "no binding of the release is live"
        );
    }

    /// What every index document of the store holds, to put it back.
    #[cfg(unix)]
    fn kept_indexes(host: &Host) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let repositories = host
            ._temp
            .environment()
            .state_dir()
            .join("catalogue")
            .join("repositories");
        let mut kept = Vec::new();
        for repository in std::fs::read_dir(&repositories).expect("the repositories directory") {
            let index = repository.expect("an entry").path().join("index");
            let Ok(documents) = std::fs::read_dir(&index) else {
                continue;
            };
            for document in documents {
                let path = document.expect("an entry").path();
                let bytes = std::fs::read(&path).expect("readable");
                kept.push((path, bytes));
            }
        }
        kept
    }

    /// Overwrites the documents that [`kept_indexes`] returned, as a store whose files were
    /// damaged: the other repositories' documents are left as they are.
    #[cfg(unix)]
    fn spoil_documents(kept: &[(std::path::PathBuf, Vec<u8>)]) {
        for (path, _) in kept {
            // A document may be kept read-only: it is replaced, not written through.
            std::fs::remove_file(path).expect("removable");
            std::fs::write(path, b"not an index").expect("writable");
        }
    }

    /// Puts the documents back as a repair of the files does: no record changes.
    #[cfg(unix)]
    fn put_indexes_back(kept: &[(std::path::PathBuf, Vec<u8>)]) {
        for (path, bytes) in kept {
            let _ = std::fs::remove_file(path);
            std::fs::write(path, bytes).expect("writable");
        }
    }

    /// The refusal that a response frame carries, or `None` where the frame answers: a case that
    /// expects a refusal asserts on this, so that a frame that answers fails the case's own
    /// assertion and not a helper's.
    #[cfg(unix)]
    fn refusal_if_any(frame: ControlFrame) -> Option<kr_protocol::error::ProtocolError> {
        match frame {
            ControlFrame::Response(response) => match response.outcome {
                Outcome::Error(error) => Some(error),
                Outcome::Ok(_) => None,
            },
            other => panic!("not a response: {other:?}"),
        }
    }

    #[cfg(unix)]
    fn prepare_prompt(
        broker: &kr_worker::broker::Broker,
        instance: kr_protocol::ids::ApplicationInstanceId,
    ) {
        use kr_protocol::broker::{
            InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
            InstanceEvidenceSource, InstanceInvalidation,
        };
        use kr_protocol::ids::{CapabilityId, CapabilityRevision};
        use kr_protocol::scalars::TimestampMs;
        use kr_worker::broker::{
            BrokerError, PendingTransmission, UpstreamDispatch, UpstreamRequest,
        };

        /// A transport that takes an admission and carries nothing: the case sends no request.
        #[derive(Debug)]
        struct CarriesNothing;

        impl UpstreamDispatch for CarriesNothing {
            fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
                Ok(())
            }

            fn submit(
                &self,
                _request: &UpstreamRequest,
            ) -> Result<PendingTransmission, BrokerError> {
                Err(BrokerError::InvalidArgument(
                    "this case sends nothing".to_owned(),
                ))
            }
        }

        broker
            .bind_dispatch(instance, Arc::new(CarriesNothing))
            .expect("the transport is bound");
        broker
            .record_capability(InstanceCapabilityRecord {
                capability_id: CapabilityId::new("agent.prompt").expect("valid"),
                capability_version: "1".to_owned(),
                application_instance_id: instance,
                identity: InstanceCapabilityIdentity::default(),
                revision: CapabilityRevision::new(1),
                state: InstanceCapabilityState::QualifiedAvailable,
                source: InstanceEvidenceSource::HostProbe,
                invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
                disabled_reason: Nullable::null(),
                observed_at: TimestampMs::new(1),
            })
            .expect("the evidence is recorded");
    }

    #[cfg(unix)]
    fn prompt_call(
        instance: kr_protocol::ids::ApplicationInstanceId,
    ) -> (
        kr_worker::broker::Caller,
        kr_protocol::agent::PluginActionInvokeParams,
    ) {
        use kr_protocol::broker::ActionName;
        use kr_protocol::ids::{AgentBindingRevision, SessionId};
        use kr_protocol::scalars::Uuid;
        use kr_worker::broker::Caller;
        let caller = Caller {
            actor_id: ActorId::new("device-1").expect("valid"),
            grant_id: None,
            ingress: ActorIngress::LocalIpc,
            device_id: None,
        };
        let params = kr_protocol::agent::PluginActionInvokeParams {
            target: kr_protocol::agent::AgentMutationTarget {
                subject: kr_worker::broker::subject(
                    SessionId::new(Uuid::from_bytes([1; 16])),
                    instance,
                ),
                binding_revision: AgentBindingRevision::new(1),
            },
            plugin_id: claude_code(),
            action: ActionName::new("prompt.send").expect("valid"),
            draft_id: Nullable::null(),
            resource_id: Nullable::null(),
            parameters: kr_protocol::scalars::Bytes::from(b"{\"text\":\"hello\"}".to_vec()),
        };
        (caller, params)
    }

    #[cfg(unix)]
    #[derive(Debug)]
    struct PromptAfterWithdrawal {
        restarted: bool,
        held: Option<kr_worker::broker::Binding>,
        refusal: Option<kr_worker::broker::BrokerError>,
        covered: bool,
    }

    #[cfg(unix)]
    impl PromptAfterWithdrawal {
        fn refused_by_grant(&self, digest: Digest256) -> bool {
            use kr_protocol::broker::BrokerGrant;
            self.covered
                && matches!(
                    &self.refusal,
                    Some(kr_worker::broker::BrokerError::Grant(_))
                )
                && self.held.as_ref().is_some_and(|held| {
                    held.package_digest == digest
                        && !held.grants.holds(BrokerGrant::UpstreamAction)
                        && held.grants.holds(BrokerGrant::ApprovalInterpreter)
                        && !held.ending
                        && held.rich_disabled.is_none()
                })
        }
    }

    /// Each worker starts from the full grant. Damage occurs only after the change committed.
    #[cfg(unix)]
    async fn prompts_after_withdrawal(
        host: &Host,
        site: &Site,
        trust: kr_plugin_catalogue::SeedTrust,
        documents: &[(PathBuf, Vec<u8>)],
        before: &kr_controller::catalogue::admissions::Snapshot,
        live: &[kr_protocol::admission::LiveRelease],
    ) -> Vec<PromptAfterWithdrawal> {
        use kr_controller::catalogue::bridge::{Acceptance, Report, WorkerBridge};
        use kr_protocol::admission::FrameId;
        use kr_protocol::broker::IntegrationMode;
        use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
        use kr_protocol::ids::{
            ApplicationInstanceId, BrokerBindingId, ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::Uuid;
        use kr_worker::broker::Broker;
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;
        use std::time::Duration;

        let later = || tokio::time::Instant::now() + Duration::from_secs(30);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("admitted");
        let mut attempts = Vec::new();
        spoil_documents(documents);
        for restart in [false, true] {
            let session = SessionId::new(Uuid::from_bytes([1; 16]));
            let broker = Broker::open(
                None,
                session,
                kr_worker::persistence::JournalHealth::shared(),
            )
            .expect("broker");
            let admissions = Admissions::new();
            let sources = ConnectorSources::new();
            let deliver = |snapshot: &kr_controller::catalogue::admissions::Snapshot,
                           frame: FrameId| {
                let parts = snapshot
                    .parts(host.environment_id, frame, Recipient::Explicit)
                    .expect("parts");
                let prepared = admissions.prepare(&parts).expect("a newer frame");
                admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            };
            let first = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(before.revision),
                round: U64::new(1),
            };
            deliver(before, first);
            let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
            let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
            broker
                .register_instance(instance, IntegrationMode::NativeBridge, None, None)
                .expect("registered");
            broker
                .bind(
                    binding,
                    instance,
                    package.package_digest,
                    first,
                    MatchedExecutable {
                        path: "/usr/local/bin/claude".to_owned(),
                        digest: Digest256::from_bytes([3; 32]),
                    },
                    kr_ipc::now_ms(),
                )
                .expect("binds");
            prepare_prompt(&broker, instance);
            let (caller, params) = prompt_call(instance);
            let prompt =
                || broker.admit_plugin_action(&caller, binding, &params, None, kr_ipc::now_ms());
            let control = prompt();
            assert!(
                control.is_ok(),
                "the initial prompt must pass: {:?}",
                control.as_ref().err()
            );
            broker.abandon(&control.expect("admitted"));

            let bridge = Arc::new(WorkerBridge::new(ControllerGeneration::new(if restart {
                2
            } else {
                1
            })));
            let reopened_module;
            let module = if restart {
                // A new daemon protects the retired rows until it counts the surviving workers.
                reopened_module =
                    reopened_with_broker(host, site, bridge.clone()).expect("reopened");
                {
                    let mut catalogue =
                        tokio::time::timeout_at(later(), reopened_module.catalogue().lock())
                            .await
                            .expect("catalogue lock");
                    catalogue.trust_as(trust.clone());
                    catalogue
                        .settle_tester_standing(&Owner::acting())
                        .expect("same tester trust");
                }
                &reopened_module
            } else {
                &host.module
            };
            bridge.recorded(
                session,
                ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1),
            );
            bridge.members_known();
            let exchange = |snapshot: &kr_controller::catalogue::admissions::Snapshot| {
                let frame = bridge
                    .next_frame(
                        session,
                        snapshot.revision,
                        snapshot.epoch,
                        snapshot.covered(),
                        snapshot.withheld.clone(),
                    )
                    .expect("a new round");
                bridge.note_recipient(session, frame, Recipient::Explicit);
                deliver(snapshot, frame);
                let reports = admissions
                    .report(session, broker.live_bindings(), &BTreeMap::new())
                    .expect("report");
                let [reply] = reports.as_slice() else {
                    panic!("one reply")
                };
                bridge.accept(
                    session,
                    Report {
                        frame: reply.frame,
                        report_seq: reply.report_seq.get(),
                        bindings: reply.bindings.clone(),
                        refusals: reply.refusals.clone(),
                    },
                )
            };
            let mut reported = live.to_vec();
            if restart && !live.is_empty() {
                let discovery = module
                    .snapshot_within(&[], later())
                    .await
                    .expect("first round");
                assert_eq!(exchange(&discovery), Acceptance::Discovered);
                reported = bridge
                    .live()
                    .into_values()
                    .map(|(release, _)| release)
                    .collect();
                assert_eq!(reported.as_slice(), live);
            }
            let partial = module
                .snapshot_within(&reported, later())
                .await
                .expect("computed");
            assert!(partial.is_partial(), "{partial:?}");
            assert!(partial.revision > before.revision);
            assert!(
                partial
                    .packages
                    .iter()
                    .all(|admitted| admitted.package_digest != package.package_digest)
            );
            let accepted = exchange(&partial);
            let retry = bridge.needs_round(session, partial.revision, &|_| true);
            attempts.push(PromptAfterWithdrawal {
                restarted: restart,
                held: broker.binding_record(binding),
                refusal: prompt().err(),
                covered: accepted == Acceptance::Reconciled
                    && retry
                    && partial.covered().is_superset(&partial.withheld),
            });
        }
        put_indexes_back(documents);
        attempts
    }

    /// An unreadable index prevents a grant change but permits a disable. Damage after a
    /// withdrawal commits cannot keep the withdrawn capability on a live binding.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_grant_change_made_while_an_index_cannot_be_read_is_refused_and_a_disable_is_not() {
        use kr_protocol::admission::FrameId;
        use kr_protocol::broker::{BrokerGrant, IntegrationMode};
        use kr_protocol::ids::{
            ApplicationInstanceId, BrokerBindingId, ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::{U64, Uuid};
        use kr_worker::broker::Broker;
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let (host, _, trust) = tester_seeded_signed_by(
            &site,
            home.path(),
            Arc::new(kr_plugin_catalogue::UnboundBroker),
        )
        .await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let environment_id = host.environment_id;
        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the worker's broker opens");
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let hand_over = |snapshot: &kr_controller::catalogue::admissions::Snapshot, round: u64| {
            let frame = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(snapshot.revision),
                round: U64::new(round),
            };
            let parts = snapshot
                .parts(environment_id, frame, Recipient::Explicit)
                .expect("parts");
            let prepared = admissions
                .prepare(&parts)
                .expect("a frame newer than the one held");
            admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            frame
        };
        let grant_call = |grant: Vec<String>| {
            let plan = PluginGrantPlan {
                environment_id,
                plugin_id: claude_code(),
                version: "0.3.0".to_owned(),
                package_digest: digest.clone(),
                grant: grant.iter().cloned().collect(),
            };
            let params = wire::PluginGrantParams {
                environment_id,
                plugin_id: claude_code(),
                package_digest: digest.clone(),
                grant,
                owner_confirmation: host.ceremony.approve(
                    SensitiveAction::GrantExecutableCapability,
                    plan.action_digest().expect("a digest"),
                ),
            };
            let host = &host;
            async move {
                host.module
                    .write_frame_admitted(
                        &mutation(Method::PluginGrant, environment_id, &params),
                        Method::PluginGrant,
                        Some(host.confirmations()),
                    )
                    .await
            }
        };
        let revision = || async {
            host.module
                .catalogue()
                .lock()
                .await
                .admission_revision()
                .expect("the revision reads")
        };
        let installation = || async {
            host.module
                .catalogue()
                .lock()
                .await
                .installation(environment_id, &claude_code())
                .expect("the installation's record reads")
                .expect("the package is installed")
        };
        let narrower: Vec<String> = GRANT
            .iter()
            .filter(|name| **name != "upstream.action")
            .map(|name| (*name).to_owned())
            .collect();

        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let frame = hand_over(&before, 1);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
        broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        broker
            .bind(
                binding,
                instance,
                package.package_digest,
                frame,
                MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: Digest256::from_bytes([3; 32]),
                },
                kr_ipc::now_ms(),
            )
            .expect("the package binds");
        let held = broker
            .binding_record(binding)
            .expect("the control: the binding is live");
        assert!(
            held.grants.holds(BrokerGrant::UpstreamAction),
            "the control: the binding holds the grant that is withdrawn below: {held:?}"
        );

        // The index cannot be read: the withdrawal is refused, and the installation's record does
        // not change. The admission revision is not the measure: it rises after any change that
        // names a package, whether or not it committed, so that the native bridges follow what the
        // installation now wants.
        let kept = kept_indexes(&host);
        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        let installed_before = installation().await;
        let refused = refusal_if_any(grant_call(narrower.clone()).await);
        assert!(
            refused.is_some(),
            "the withdrawal was refused, and not answered"
        );
        let error = refused.expect("a refusal");
        assert_eq!(error.code, ErrorCode::StorageUnavailable, "{error:?}");
        for words in [
            "was not changed",
            "cannot be read now",
            "disabling the package",
        ] {
            assert!(
                error.message.contains(words),
                "the refusal says '{words}': {}",
                error.message
            );
        }
        assert_eq!(
            installation().await,
            installed_before,
            "the refused withdrawal changed no installation record"
        );

        // A disable in the same state commits.
        let revision_before = revision().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .set_enabled(environment_id, &claude_code(), false)
        .await
        .expect("disabled");
        assert!(
            revision().await > revision_before,
            "the disable moved the revision"
        );

        // The index reads again: the package is enabled, the withdrawal commits, a whole frame
        // carries it, and the worker's binding record no longer holds the grant.
        put_indexes_back(&kept);
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .set_enabled(environment_id, &claude_code(), true)
        .await
        .expect("enabled");
        let _: wire::PluginGrantResult = ok(grant_call(narrower).await);
        let attempts = prompts_after_withdrawal(&host, &site, trust, &kept, &before, &[]).await;
        assert_eq!(attempts.len(), 2);
        for (restart, attempt) in [false, true].into_iter().zip(attempts) {
            assert_eq!(attempt.restarted, restart);
            assert!(
                attempt.refused_by_grant(package.package_digest),
                "the committed withdrawal must refuse a fresh prompt, restart={restart}: {attempt:?}"
            );
        }
        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(!after.is_partial(), "{after:?}");
        hand_over(&after, 2);
        let narrowed = broker
            .binding_record(binding)
            .expect("the binding is still live");
        assert!(
            !narrowed.grants.holds(BrokerGrant::UpstreamAction),
            "the withdrawal reached the worker's binding: {narrowed:?}"
        );
        assert!(
            narrowed.grants.holds(BrokerGrant::ApprovalInterpreter),
            "what was not withdrawn is kept: {narrowed:?}"
        );
    }

    /// The Claude Code package of the generation, at another manifest digest: one label that its
    /// manifest offers is worded otherwise, so that two catalogues can publish the same package
    /// name and version as two different releases.
    #[cfg(unix)]
    fn another_release_of_the_package(directory: &Path) {
        copy_tree(
            &generation().join("targets/packages/kalareach/claude-code/0.3.0"),
            directory,
        );
        let path = directory.join("plugin.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("a manifest"))
                .expect("a readable manifest");
        let answer = manifest["actions"]
            .as_array_mut()
            .expect("the package declares actions")
            .iter_mut()
            .find(|action| action["id"] == "approval.answer")
            .expect("the package answers a tool approval");
        answer["parameters"]["parameters"][0]["kind"]["choices"] = serde_json::json!([
            {"id": "allow", "label": "Approve in the other release"},
            {"id": "deny", "label": "Decline in the other release"}
        ]);
        let mut text = serde_json::to_string_pretty(&manifest).expect("serialisable");
        text.push('\n');
        std::fs::write(&path, text).expect("writable");
    }

    /// After a move, a withdrawal needs both indexes at commit. Damage to the first index
    /// after commit cannot keep the withdrawn capability on the release the worker holds.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_withdrawal_waits_for_the_index_of_the_catalogue_a_package_moved_away_from() {
        use kr_protocol::admission::{FrameId, LiveRelease};
        use kr_protocol::broker::{BrokerGrant, IntegrationMode};
        use kr_protocol::ids::{
            ApplicationInstanceId, BrokerBindingId, ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::{U64, Uuid};
        use kr_worker::broker::Broker;
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        // The host's bridge would report the release a worker holds; this host has no worker, so
        // its broker is told which release is held once the package is installed.
        let holding = Arc::new(HoldingBroker::default());
        let (host, official_keys, trust) =
            tester_seeded_signed_by(&site, home.path(), holding.clone()).await;
        let official_digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult =
            ok(install_from(&host, "official", &official_digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let environment_id = host.environment_id;
        {
            let first = host
                .module
                .catalogue()
                .lock()
                .await
                .installation(environment_id, &claude_code())
                .expect("the installation's record reads")
                .expect("the package is installed");
            holding.hold(vec![kr_plugin_catalogue::LiveRelease {
                plugin_id: first.plugin_id.clone(),
                publisher_id: first.publisher_id.clone(),
                version: first.version.clone(),
                package_digest: first.package_digest,
                origin: kr_plugin_catalogue::ReleaseOrigin::of(&first),
            }]);
        }
        // Only the first catalogue is enrolled so far: these are its documents.
        let official_documents = kept_indexes(&host);
        assert!(
            !official_documents.is_empty(),
            "the first catalogue's store holds an index"
        );

        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the worker's broker opens");
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let hand_over = |snapshot: &kr_controller::catalogue::admissions::Snapshot, round: u64| {
            let frame = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(snapshot.revision),
                round: U64::new(round),
            };
            let parts = snapshot
                .parts(environment_id, frame, Recipient::Explicit)
                .expect("parts");
            let prepared = admissions
                .prepare(&parts)
                .expect("a frame newer than the one held");
            admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            frame
        };
        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let frame = hand_over(&before, 1);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
        broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        broker
            .bind(
                binding,
                instance,
                package.package_digest,
                frame,
                MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: Digest256::from_bytes([3; 32]),
                },
                kr_ipc::now_ms(),
            )
            .expect("the package binds");
        let held = broker
            .binding_record(binding)
            .expect("the control: the binding is live");
        assert!(
            held.grants.holds(BrokerGrant::UpstreamAction),
            "the control: the binding holds the grant that is withdrawn below: {held:?}"
        );
        // What the worker reports of that binding from now on.
        let left_behind = LiveRelease {
            plugin_id: package.plugin_id.clone(),
            publisher_id: package.publisher_id.clone(),
            version: package.version.clone(),
            package_digest: package.package_digest,
            origin: package.origin.clone(),
        };

        // The package moves to a second catalogue, which a later root of the first one's keys
        // signs (one lineage), at another release of the same name and version.
        let other_package = home.path().join("claude-code-0.3.0-other");
        another_release_of_the_package(&other_package);
        let other = generations::Generation::build(
            &home.path().join("generation-other"),
            generations::GenerationSpec {
                generation: 1,
                package: Some(other_package),
                root_version: 2,
                previous_keys: Some(official_keys),
                ..generations::GenerationSpec::default()
            },
        )
        .await;
        let _ = std::fs::remove_dir_all(&host.working);
        copy_tree(&other.directory(), &host.working);
        enrolled_and_synchronised(&host).await;
        let digest = other.manifest_digest().to_string();
        assert_ne!(
            digest, official_digest,
            "the second catalogue's release is another one"
        );
        let _: wire::PluginInstallResult = ok(install_release(
            &host,
            "development",
            &claude_code(),
            &release_statement(),
            &digest,
            true,
        )
        .await);
        let installation = || async {
            host.module
                .catalogue()
                .lock()
                .await
                .installation(environment_id, &claude_code())
                .expect("the installation's record reads")
                .expect("the package is installed")
        };
        let installed_before = installation().await;
        assert_eq!(
            installed_before.repository.as_str(),
            "development",
            "the package moved"
        );
        assert!(
            installed_before.enabled,
            "the move kept the package enabled: {installed_before:?}"
        );

        // The first catalogue's index cannot be read. The release the worker holds is held back,
        // and the withdrawal through the second catalogue is refused for it.
        spoil_documents(&official_documents);
        let held_back = host
            .module
            .snapshot_within(std::slice::from_ref(&left_behind), later())
            .await
            .expect("computed");
        assert!(held_back.is_partial(), "{held_back:?}");
        let narrower: Vec<String> = GRANT
            .iter()
            .filter(|name| **name != "upstream.action")
            .map(|name| (*name).to_owned())
            .collect();
        let grant_call = || {
            let plan = PluginGrantPlan {
                environment_id,
                plugin_id: claude_code(),
                version: "0.3.0".to_owned(),
                package_digest: digest.clone(),
                grant: narrower.iter().cloned().collect(),
            };
            let params = wire::PluginGrantParams {
                environment_id,
                plugin_id: claude_code(),
                package_digest: digest.clone(),
                grant: narrower.clone(),
                owner_confirmation: host.ceremony.approve(
                    SensitiveAction::GrantExecutableCapability,
                    plan.action_digest().expect("a digest"),
                ),
            };
            let host = &host;
            async move {
                host.module
                    .write_frame_admitted(
                        &mutation(Method::PluginGrant, environment_id, &params),
                        Method::PluginGrant,
                        Some(host.confirmations()),
                    )
                    .await
            }
        };
        let refused = refusal_if_any(grant_call().await);
        assert!(
            refused.is_some(),
            "the withdrawal was refused, and not answered"
        );
        let error = refused.expect("a refusal");
        assert_eq!(error.code, ErrorCode::StorageUnavailable, "{error:?}");
        for words in [
            "was not changed",
            "the catalogue official",
            "an earlier release",
            "cannot be read now",
            "disabling the package",
        ] {
            assert!(
                error.message.contains(words),
                "the refusal says '{words}': {}",
                error.message
            );
        }
        assert_eq!(
            installation().await,
            installed_before,
            "the refused withdrawal changed no installation record"
        );

        // The index reads again: the withdrawal commits, a whole frame carries it, and the
        // binding on the first catalogue's release holds the narrower grant.
        put_indexes_back(&official_documents);
        let _: wire::PluginGrantResult = ok(grant_call().await);
        let attempts = prompts_after_withdrawal(
            &host,
            &site,
            trust,
            &official_documents,
            &before,
            std::slice::from_ref(&left_behind),
        )
        .await;
        assert_eq!(attempts.len(), 2);
        for (restart, attempt) in [false, true].into_iter().zip(attempts) {
            assert_eq!(attempt.restarted, restart);
            assert!(
                attempt.refused_by_grant(package.package_digest),
                "the committed withdrawal must refuse a fresh prompt, restart={restart}: {attempt:?}"
            );
        }
        let after = host
            .module
            .snapshot_within(std::slice::from_ref(&left_behind), later())
            .await
            .expect("computed");
        assert!(!after.is_partial(), "{after:?}");
        hand_over(&after, 2);
        let narrowed = broker
            .binding_record(binding)
            .expect("the binding is still live");
        assert_eq!(
            narrowed.package_digest, package.package_digest,
            "the binding is the one on the first catalogue's release"
        );
        assert!(
            !narrowed.grants.holds(BrokerGrant::UpstreamAction),
            "the withdrawal reached the binding on the release the package left: {narrowed:?}"
        );
        assert!(
            narrowed.grants.holds(BrokerGrant::ApprovalInterpreter),
            "what was not withdrawn is kept: {narrowed:?}"
        );
    }

    /// A binding that its repository's revocation has refused, on a release whose index then cannot
    /// be read, still ends when a person disables the package. The state the host makes from its
    /// own records carries an empty cap and no revocation. The binding has no open work, so
    /// it closes at the boundary and only then does the session stop holding a revoked release.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_revoked_binding_that_gets_the_end_while_an_index_cannot_be_read_ends_and_nothing_binds_the_release_again()
     {
        use kr_protocol::admission::{AdmissionRevocation, FrameId, LiveRelease, RevocationPolicy};
        use kr_protocol::attention::AdapterTransition;
        use kr_protocol::broker::IntegrationMode;
        use kr_protocol::ids::{
            ApplicationInstanceId, BrokerBindingId, ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::{U64, Uuid};
        use kr_worker::broker::Broker;
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let environment_id = host.environment_id;
        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the worker's broker opens");
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let hand_over = |snapshot: &kr_controller::catalogue::admissions::Snapshot, round: u64| {
            let frame = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(snapshot.revision),
                round: U64::new(round),
            };
            let parts = snapshot
                .parts(environment_id, frame, Recipient::Explicit)
                .expect("parts");
            let prepared = admissions
                .prepare(&parts)
                .expect("a frame newer than the one held");
            admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            frame
        };
        let executable = || MatchedExecutable {
            path: "/usr/local/bin/claude".to_owned(),
            digest: Digest256::from_bytes([3; 32]),
        };

        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let frame = hand_over(&before, 1);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
        broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        broker
            .bind(
                binding,
                instance,
                package.package_digest,
                frame,
                executable(),
                kr_ipc::now_ms(),
            )
            .expect("the package binds");

        // The repository revokes the release, under the policy that refuses a binding's rich work.
        let mut revoked = before.clone();
        revoked.policy = RevocationPolicy::DisableAtNextAdmission;
        let mut stated = 0;
        for state in &mut revoked.releases {
            if state.package_digest == package.package_digest {
                state.revocation = Nullable::some(AdmissionRevocation {
                    reason: "vulnerable".to_owned(),
                    revoked_at: kr_ipc::now_ms(),
                    statement: "Replaced by a later release".to_owned(),
                });
                stated += 1;
            }
        }
        assert_eq!(stated, 1, "the release has one state");
        hand_over(&revoked, 2);
        let refused = broker
            .binding_record(binding)
            .expect("the control: the revoked binding is held");
        assert!(
            refused.rich_disabled.is_some() && refused.revocation_disabled && !refused.ending,
            "the control: refused by the revocation, and not ending: {refused:?}"
        );
        let noticed = broker.take_notices();
        assert!(
            noticed
                .iter()
                .any(|notice| matches!(notice.transition, AdapterTransition::Revoked)),
            "the control: the worker noticed the revocation: {noticed:?}"
        );

        // The index is damaged, a computation for another set of live releases takes the whole
        // snapshot out of the cache, and the person disables the package.
        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        let another = LiveRelease {
            plugin_id: package.plugin_id.clone(),
            publisher_id: package.publisher_id.clone(),
            version: package.version.clone(),
            package_digest: Digest256::from_bytes([9; 32]),
            origin: package.origin.clone(),
        };
        let held_back = host
            .module
            .snapshot_within(std::slice::from_ref(&another), later())
            .await
            .expect("computed");
        assert!(held_back.is_partial(), "{held_back:?}");
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .set_enabled(environment_id, &claude_code(), false)
        .await
        .expect("disabled");

        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(after.is_partial(), "{after:?}");
        assert!(after.packages.is_empty(), "{:?}", after.packages);
        let ended = hand_over(&after, 3);
        let state = admissions
            .releases()
            .into_iter()
            .find(|state| state.package_digest == package.package_digest)
            .expect("the worker holds a state for the release");
        assert!(state.grant_cap.is_empty(), "{state:?}");
        assert!(!state.revocation.is_present(), "{state:?}");
        assert!(
            broker.binding_record(binding).is_none(),
            "the binding ended at the boundary and serves no rich work"
        );
        assert!(
            broker.live_bindings().is_empty(),
            "no binding of the release is live"
        );
        let again = broker
            .bind(
                BrokerBindingId::new(Uuid::from_bytes([103; 16])),
                instance,
                package.package_digest,
                ended,
                executable(),
                kr_ipc::now_ms(),
            )
            .expect_err("nothing binds the release again");
        assert!(
            format!("{again:?}").contains("do not admit"),
            "refused because the package is no longer admitted: {again:?}"
        );
        let notices = broker.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].plugin_id, claude_code());
        assert_eq!(notices[0].transition, AdapterTransition::Cleared);
    }

    /// `plugin.list`, answered with `view` as what the workers reported and the admissions in
    /// force.
    #[cfg(unix)]
    async fn listed_with(
        host: &Host,
        view: &kr_controller::catalogue::bridge::LiveView,
    ) -> wire::PluginListResult {
        ok(host
            .module
            .read_frame(
                ActorIngress::LocalIpc,
                &request(
                    Method::PluginList,
                    &wire::PluginListParams {
                        environment_id: host.environment_id,
                    },
                ),
                Some(view),
            )
            .await)
    }

    /// What `plugin.list` says of a release that a worker reports live and no installation
    /// describes, while the index of its catalogue cannot be read. A release that the host's own
    /// records do not end is listed without a revocation or an end, though the
    /// worker's report says it is ending, which is the limit the documents name. Once the person
    /// disables the package the records end the release, and the list says it is ending and
    /// the installation is disabled.
    #[cfg(unix)]
    #[tokio::test]
    async fn plugin_list_says_only_what_the_records_decide_of_a_live_release_whose_index_cannot_be_read()
     {
        use kr_controller::catalogue::bridge::{LiveView, key_of};
        use kr_protocol::admission::LiveRelease;

        let site = Site::new();
        let host = host(&site);
        let digest = synchronised(&host).await;
        let _: wire::PluginInstallResult = installed_and_enabled(&host, &digest).await;
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let whole = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let package = whole
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        // An older release of the installed package, which a worker still holds and reports as
        // ending: no installation describes it.
        let older = LiveRelease {
            plugin_id: package.plugin_id.clone(),
            publisher_id: package.publisher_id.clone(),
            version: package.version.clone(),
            package_digest: Digest256::from_bytes([9; 32]),
            origin: package.origin.clone(),
        };
        let reported = LiveView {
            live: BTreeMap::from([(key_of(&older), (older.clone(), true))]),
            ..LiveView::default()
        };
        assert!(
            listed_with(&host, &reported).await.live_releases[0].ending,
            "the control: with the index readable the release is listed as ending"
        );

        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        let listed = listed_with(&host, &reported).await;
        println!("what the list prints while the index cannot be read: {listed:#?}");
        assert_eq!(listed.live_releases.len(), 1, "{listed:?}");
        let release = &listed.live_releases[0];
        assert!(!release.ending, "the records do not end it: {release:?}");
        assert!(
            !release.revoked,
            "no published revocation is known: {release:?}"
        );
        assert!(
            matches!(
                &listed.plugins[0].admission,
                Nullable(Some(wire::PluginAdmission::LeftOut {
                    reason: wire::PluginLeftOutReason::Incomplete,
                    ..
                }))
            ),
            "the installation is listed as not whole: {:?}",
            listed.plugins[0].admission
        );

        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            host.module.catalogue().lock(),
        )
        .await
        .expect("the catalogue's lock is free within the bound")
        .set_enabled(host.environment_id, &claude_code(), false)
        .await
        .expect("disabled");
        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let reported = LiveView {
            admissions: Some(after),
            ..reported
        };
        let listed = listed_with(&host, &reported).await;
        println!("what the list prints once the package is disabled: {listed:#?}");
        let release = &listed.live_releases[0];
        assert!(release.ending, "the records end it: {release:?}");
        assert!(!release.revoked, "{release:?}");
        assert!(
            matches!(
                &listed.plugins[0].admission,
                Nullable(Some(wire::PluginAdmission::LeftOut {
                    reason: wire::PluginLeftOutReason::Disabled,
                    ..
                }))
            ),
            "the installation is listed as disabled: {:?}",
            listed.plugins[0].admission
        );
    }

    /// A snapshot that holds a release back, computed for another set of live releases, removes
    /// the whole one the cache holds: the same releases asked again meet the index as it is, and
    /// are not given the set from before the index could not be read, whose packages and states
    /// would reach a worker as if the index were whole. The control: before the index is damaged
    /// the same releases asked again are given the cached snapshot, and nothing is computed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_snapshot_that_holds_a_release_back_removes_the_whole_one_the_cache_holds() {
        use kr_protocol::admission::LiveRelease;

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);

        let whole = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(!whole.is_partial(), "the index is whole: {whole:?}");
        let package = whole
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        let again = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert_eq!(again, whole, "the control: the cached snapshot is given");
        assert_eq!(
            host.module.policies_carried().len(),
            1,
            "the control: the second request computed nothing"
        );

        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        let another = LiveRelease {
            plugin_id: package.plugin_id.clone(),
            publisher_id: package.publisher_id.clone(),
            version: package.version.clone(),
            package_digest: Digest256::from_bytes([9; 32]),
            origin: package.origin.clone(),
        };
        let partial = host
            .module
            .snapshot_within(std::slice::from_ref(&another), later())
            .await
            .expect("computed");
        assert!(
            partial.is_partial(),
            "the index cannot be read: {partial:?}"
        );
        assert_eq!(host.module.policies_carried().len(), 2);

        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(
            after.is_partial(),
            "the whole snapshot from before the index was damaged is not given: {after:?}"
        );
        assert_eq!(
            host.module.policies_carried().len(),
            3,
            "the same releases were computed again"
        );
    }

    /// A whole snapshot whose computation began before a partial one ended writes nothing to the
    /// cache and is not given: it says what the index held before it could not be read. The first
    /// computation stops at its package checks, the index is damaged, a second computation holds
    /// the release back, and the first one then finishes: its whole result is dropped and the
    /// call computes again, so what it gives holds the release back too; the same releases asked
    /// after that meet the index as it is. A wait here ends when the other side signals, and is
    /// bounded at a minute.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_whole_snapshot_that_began_before_a_partial_one_writes_nothing_to_the_cache() {
        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let (entered, entering) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let entered = std::sync::Mutex::new(entered);
        let released = std::sync::Mutex::new(released);
        let first = std::sync::atomic::AtomicBool::new(true);
        host.module.at_testing_point(move |point| {
            if point == TestingPoint::PackageChecks
                && first.swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                let _ = entered
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(());
                let _ = released
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(std::time::Duration::from_secs(60));
            }
        });
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let deadline = later();
        let meanwhile = async {
            tokio::task::spawn_blocking(move || {
                entering.recv_timeout(std::time::Duration::from_secs(60))
            })
            .await
            .expect("the wait ended")
            .expect("the first snapshot is checking its packages");
            assert!(spoil_every_index(&host) > 0, "the store holds an index");
            let partial = host
                .module
                .snapshot_within(&[], deadline)
                .await
                .expect("computed");
            drop(release);
            partial
        };
        let (older, partial) = tokio::join!(host.module.snapshot_within(&[], deadline), meanwhile);
        let older = older.expect("computed");
        assert!(
            older.is_partial(),
            "the whole result it made before the index was damaged is not given, and it meets the \
             index as it is: {older:?}"
        );
        assert!(partial.is_partial(), "{partial:?}");

        let after = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        assert!(
            after.is_partial(),
            "the older snapshot wrote nothing to the cache: {after:?}"
        );
    }

    /// A worker that outlives the daemon holds a binding made under the standing of the build
    /// that made it. The daemon starts again as a build with no tester set over a store whose
    /// index is damaged. The worker, here the worker's own broker and admissions in this process,
    /// applies the admissions that new daemon computes: the release's cap it holds is empty, its
    /// binding ends at the next boundary and holds no grant, and a rich admission through it is
    /// refused. The control: the admissions of the build that trusts the catalogue leave the
    /// binding with its grant and a rich admission passes.
    ///
    /// An admitted action is held open across the round, so that the binding stays and its own
    /// grants can be read: with the narrowing to the empty cap taken out of the worker's binder,
    /// the binding would keep the grant it was made with. The binding closes at the next round
    /// after the action is given up. The worker here has no session. A session that holds no
    /// binding of the package is shown by the worker's channel case
    /// `kr_req_12_18_a_relayed_approval_is_recorded_and_its_views_are_told`: the approval is
    /// visible and not answerable, and the application's own dialog answers it. The two plugin
    /// runtime cases whose names end in "and the native terminal goes on" and "and the terminal
    /// goes on" show the same route for a binding that is disabled and still exists.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_worker_holding_a_binding_of_an_untrusted_catalogue_loses_it_whatever_state_its_index_is_in()
     {
        use kr_protocol::admission::FrameId;
        use kr_protocol::broker::{ActionName, BrokerGrant, IntegrationMode};
        use kr_protocol::ids::{
            ActorId, AgentBindingRevision, ApplicationInstanceId, BrokerBindingId,
            ControllerGeneration, SessionId,
        };
        use kr_protocol::scalars::{Digest256, U64, Uuid};
        use kr_worker::broker::binder::MatchedExecutable;
        use kr_worker::broker::catalogue::Admissions;
        use kr_worker::broker::connectors::ConnectorSources;
        use kr_worker::broker::{Broker, Invocation};

        let site = Site::new();
        let home = tempfile::tempdir().expect("a temporary directory");
        let mut host = tester_seeded(&site, home.path()).await;
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let later = || tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let environment_id = host.environment_id;

        // The worker: the product's own broker and admissions, which apply a snapshot's parts as a
        // worker process does.
        let broker = Broker::open(
            None,
            SessionId::new(Uuid::from_bytes([1; 16])),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the worker's broker opens");
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let hand_over = |snapshot: &kr_controller::catalogue::admissions::Snapshot, round: u64| {
            let frame = FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(snapshot.revision),
                round: U64::new(round),
            };
            let parts = snapshot
                .parts(environment_id, frame, Recipient::Explicit)
                .expect("parts");
            let prepared = admissions
                .prepare(&parts)
                .expect("a frame newer than the one held");
            admissions.publish(prepared, &sources, &broker, kr_ipc::now_ms());
            frame
        };

        // Before the start: the trusting build's admissions, and a binding on the package.
        let before = host
            .module
            .snapshot_within(&[], later())
            .await
            .expect("computed");
        let frame = hand_over(&before, 1);
        let package = before
            .packages
            .iter()
            .find(|package| package.plugin_id == claude_code())
            .expect("the package is admitted")
            .clone();
        // The program the binding runs. The seeded package names no build for this host, and a
        // binding needs no build to be made: the digest only names the program.
        let program = Digest256::from_bytes([3; 32]);
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        let binding = BrokerBindingId::new(Uuid::from_bytes([102; 16]));
        broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        broker
            .bind(
                binding,
                instance,
                package.package_digest,
                frame,
                MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: program,
                },
                kr_ipc::now_ms(),
            )
            .expect("the package binds");
        let held = broker
            .binding_record(binding)
            .expect("the control: the binding is live");
        assert!(!held.ending, "the control: it is not ending: {held:?}");
        assert!(
            held.rich_disabled.is_none(),
            "the control: no refusal stands: {held:?}"
        );
        assert!(
            held.grants.holds(BrokerGrant::UpstreamAction),
            "the control: the binding holds the grant to act upstream: {held:?}"
        );

        // What a prepared action needs of the instance: a transport and the evidence of the
        // capability it acts through. Then one rich admission, as the control, and one admitted
        // action that stays open across the round.
        prepare_prompt(&broker, instance);
        let rich_work = || Invocation {
            actor_id: ActorId::new("device-1").expect("valid"),
            grant: BrokerGrant::UpstreamAction,
            grant_id: None,
            application_instance_id: instance,
            binding_revision: AgentBindingRevision::new(1),
            action: ActionName::new("prompt.send").expect("valid"),
            draft_id: None,
            capability: None,
            parameters: b"{\"text\":\"hello\"}".to_vec(),
        };
        let allowed = broker.issue_token(binding, &rich_work(), kr_ipc::now_ms());
        assert!(
            allowed.is_ok(),
            "the control: a rich admission passes before the restart: {:?}",
            allowed.as_ref().err()
        );
        let (caller, params) = prompt_call(instance);
        let open_action =
            broker.admit_plugin_action(&caller, binding, &params, None, kr_ipc::now_ms());
        assert!(
            open_action.is_ok(),
            "the control: an action is admitted before the restart: {:?}",
            open_action.as_ref().err()
        );
        let open_action = open_action.expect("admitted");

        // The index is damaged and the daemon starts again with no tester set.
        assert!(spoil_every_index(&host) > 0, "the store holds an index");
        restarted(&mut host, &site);
        let computed = host.module.snapshot_within(&[], later()).await;
        assert!(
            computed.is_ok(),
            "the admissions are computed whatever state the index is in: {:?}",
            computed.as_ref().err().map(|error| &error.message)
        );
        let after = computed.expect("computed");
        assert!(after.revision > before.revision, "the revision rose");
        hand_over(&after, 2);

        let state = admissions
            .releases()
            .into_iter()
            .find(|state| state.package_digest == package.package_digest)
            .expect("the worker holds a state for the release");
        assert!(
            state.grant_cap.is_empty(),
            "the cap the worker holds is empty: {state:?}"
        );

        // The admitted action is still open, so the binding stays; it is ending, it holds no grant
        // at all, and it admits no rich work.
        let ending = broker.binding_record(binding);
        assert!(
            ending.is_some(),
            "the binding stays while its admitted action is open"
        );
        let ending = ending.expect("the binding");
        assert!(ending.ending, "it is ending: {ending:?}");
        assert!(
            ending.grants.is_empty(),
            "the binding holds no grant: {ending:?}"
        );
        assert!(
            broker
                .live_bindings()
                .iter()
                .any(|live| live.binding_id == binding && live.ending),
            "and is reported ending"
        );
        let refused = broker.issue_token(binding, &rich_work(), kr_ipc::now_ms());
        assert!(refused.is_err(), "a rich admission is refused");

        // The action is given up: the binding closes at the next round, and still admits nothing.
        broker.abandon(&open_action);
        hand_over(&after, 3);
        assert!(
            broker.binding_record(binding).is_none(),
            "the binding ended at the boundary after its action was given up"
        );
        assert!(
            broker.live_bindings().is_empty(),
            "no binding of the release is live"
        );
        let refused = broker.issue_token(binding, &rich_work(), kr_ipc::now_ms());
        assert!(
            refused.is_err(),
            "a rich admission of the closed binding is refused"
        );
    }

    /// KR-REQ-11.42: a bundled generation newer than the one in use is followed as a
    /// synchronisation is. A release it revokes, whose bridge the owner confirmed, keeps no
    /// registration once the seed activates it; the control is a newer bundle that revokes
    /// nothing, which leaves the registration where it is.
    #[cfg(unix)]
    #[tokio::test]
    async fn kr_req_11_42_a_newer_bundle_that_revokes_a_confirmed_bridge_takes_its_registration_out()
     {
        let site = Site::new();
        let host = host(&site);
        let home = tempfile::tempdir().expect("a temporary directory");
        let first = built_again(&host, home.path(), None, 1, None).await;
        let keys = first.keys();
        let bundle = generations::seed_bundle(&first);
        use_fixture_trust(&host, &bundle).await;
        let outcome = host.module.seed(&bundle).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        let before = site.tree();
        let digest = seeded_digest(&host).await;
        let _: wire::PluginInstallResult = ok(install_from(&host, "official", &digest, true).await);
        let placed = applied(&before, &generation());
        assert_eq!(
            site.tree(),
            placed,
            "the confirmed install applies the recipe"
        );

        let second = built_again(&host, home.path(), Some(keys.clone()), 2, None).await;
        let outcome = host.module.seed(&generations::seed_bundle(&second)).await;
        assert!(outcome.activated.is_some(), "{}", outcome.report());
        assert_eq!(
            site.tree(),
            placed,
            "a bundle that revokes nothing leaves the registration"
        );
        assert!(bridge_facts(&host, &digest).is_some());

        // The seed is stopped right after it activates the revoking generation, as an interruption
        // would: what it committed is followed all the same.
        let third = built_again(&host, home.path(), Some(keys), 3, Some(revoked)).await;
        host.module
            .catalogue()
            .lock()
            .await
            .stop_seed_at(Some(kr_plugin_catalogue::SeedPoint::AfterActivation));
        let outcome = host.module.seed(&generations::seed_bundle(&third)).await;
        assert!(outcome.activated.is_some(), "{}", outcome.report());
        assert!(
            outcome.failure.is_some(),
            "the seed was stopped: {}",
            outcome.report()
        );
        assert_eq!(
            site.tree(),
            before,
            "the revoked release's registration is out"
        );
        assert!(bridge_facts(&host, &digest).is_none());
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .is_some(),
            "the installation stays"
        );
    }

    /// A repository the seed made under a root this build does not trust is named by the doctor
    /// from the enrolment on, before any generation is activated.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_doctor_names_a_seeded_repository_this_build_leaves_alone_from_its_enrolment() {
        let site = Site::new();
        let host = host(&site);
        host.module
            .catalogue()
            .lock()
            .await
            .stop_seed_at(Some(kr_plugin_catalogue::SeedPoint::AfterEnrolment));

        let bundle = seed_bundle();
        use_fixture_trust(&host, &bundle).await;
        let outcome = host.module.seed(&bundle).await;

        assert!(outcome.enrolled, "{}", outcome.report());
        let evidence = host
            .module
            .evidence_within(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
            .await
            .expect("readable");
        assert_eq!(evidence.len(), 1, "{evidence:?}");
        assert!(
            evidence[0]
                .detail
                .contains("its root is not one this build trusts, so the seed leaves it"),
            "{evidence:?}"
        );
    }

    /// A seed that has been made is not repeated by a restart, and one that is asked again does
    /// nothing: no commit, no revision, and the owner's disable stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_seeded_catalogue_is_not_seeded_again() {
        let site = Site::new();
        let mut host = host(&site);
        // Restart settles tester standing with compiled trust before we can set fixture trust.
        let bundle = if kr_plugin_catalogue::SeedTrust::compiled()
            .tester()
            .is_some()
        {
            kr_plugin_catalogue::SeedBundle::embedded().expect("a tester bundle")
        } else {
            seed_bundle()
        };
        use_fixture_trust(&host, &bundle).await;
        let first = host.module.seed(&bundle).await;
        assert!(
            first.installed.contains(&claude_code()),
            "{}",
            first.report()
        );
        let _: wire::PluginEnableResult = ok(plugin_change(&host, Method::PluginDisable).await);
        let revision = host
            .module
            .admission_revision_within(
                tokio::time::Instant::now() + std::time::Duration::from_secs(30),
            )
            .await
            .expect("a revision");

        restarted(&mut host, &site);
        assert_eq!(
            host.module
                .admission_revision_within(
                    tokio::time::Instant::now() + std::time::Duration::from_secs(30)
                )
                .await
                .expect("a revision"),
            revision
        );
        use_fixture_trust(&host, &bundle).await;
        let outcome = host.module.seed(&bundle).await;

        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(!outcome.committed, "{}", outcome.report());
        assert!(outcome.installed.is_empty());
        assert_eq!(
            host.module
                .admission_revision_within(
                    tokio::time::Instant::now() + std::time::Duration::from_secs(30)
                )
                .await
                .expect("a revision"),
            revision
        );
        let catalogue = host.module.catalogue().lock().await;
        assert!(
            !catalogue
                .installation(host.environment_id, &claude_code())
                .expect("readable")
                .expect("installed")
                .enabled,
            "the owner's disable stays"
        );
    }

    /// The Claude Code package of the bridge generation, written into `directory` as the package
    /// of an outside vendor: another publisher, a repository of its own, and its own labels for
    /// the decisions its protocol table offers. Its manifest names the digest and size of the
    /// connector table that changed. The package has a name of its own under the vendor, not the
    /// application's: it is Claude Code's bridge because its recipe declares Claude Code.
    #[cfg(unix)]
    fn vendor_package(directory: &Path) {
        copy_tree(
            &generation().join("targets/packages/kalareach/claude-code/0.3.0"),
            directory,
        );
        let write = |relative: &str, value: &serde_json::Value| -> Vec<u8> {
            let mut text = serde_json::to_string_pretty(value).expect("serialisable");
            text.push('\n');
            std::fs::write(directory.join(relative), &text).expect("writable");
            text.into_bytes()
        };
        let read = |relative: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(directory.join(relative)).expect("a file"))
                .expect("a document")
        };

        let mut table = read("connector.json");
        table["plugin_id"] = serde_json::json!("example-vendor/claude-code-bridge");
        let table_bytes = write("connector.json", &table);

        let mut manifest = read("plugin.json");
        manifest["publisher_id"] = serde_json::json!("example-vendor");
        manifest["plugin_name"] = serde_json::json!("claude-code-bridge");
        manifest["source"]["repository"] =
            serde_json::json!("https://vendor.example/claude-code-bridge");
        let answer = manifest["actions"]
            .as_array_mut()
            .expect("the package declares actions")
            .iter_mut()
            .find(|action| action["id"] == "approval.answer")
            .expect("the package answers a tool approval");
        answer["parameters"]["parameters"][0]["kind"]["choices"] = serde_json::json!([
            {"id": "allow", "label": "Approve in Claude Code"},
            {"id": "deny", "label": "Decline in Claude Code"}
        ]);
        let payload = manifest["payloads"]
            .as_array_mut()
            .expect("the package names its payloads")
            .iter_mut()
            .find(|payload| payload["path"] == "connector.json")
            .expect("the connector table is a payload");
        payload["digest"] =
            serde_json::json!(kr_plugin_sdk::digest::PayloadDigest::of(&table_bytes).to_string());
        payload["size_bytes"] = serde_json::json!(table_bytes.len().to_string());
        write("plugin.json", &manifest);
    }

    /// KR-REQ-11.44: a package a vendor publishes in a repository of its own supplies its native
    /// bridge and its protocol mappings, and the host uses them. The vendor is not the first-party
    /// publisher: the repository's signed index says so. The package, signed as the vendor's,
    /// installs through the daemon with the owner's confirmation; once it is enabled the daemon
    /// applies the package's own bridge recipe in the application's directory, and hands the
    /// worker the installed package with the bridge it put in place. What a worker's reader then
    /// takes from that package is the vendor's: its publisher, its bridge, and the decisions it
    /// offers under the vendor's own labels, which its manifest declares and its table maps.
    ///
    /// What the package is: Claude Code's package of the bridge generation republished under
    /// another publisher and another name, so the bridge files are the same bytes. It is a Claude
    /// Code bridge because its recipe declares Claude Code, an application the host has a layout
    /// for (Claude Code and Gemini CLI), and its registration starts the forwarder for that
    /// application. The reader runs in the test process; no worker is started.
    ///
    /// Not shown here: the transport the application is given, which the core makes and a worker
    /// serves and which no package supplies.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_package_of_another_publisher_supplies_its_bridge_and_mappings_and_the_host_uses_them()
     {
        let site = Site::new();
        let host = host(&site);
        let home = tempfile::tempdir().expect("a temporary directory");
        let package = home.path().join("claude-code-0.3.0");
        vendor_package(&package);
        let published = generations::Generation::build(
            &home.path().join("generation"),
            generations::GenerationSpec {
                package: Some(package.clone()),
                ..generations::GenerationSpec::default()
            },
        )
        .await;
        let _ = std::fs::remove_dir_all(&host.working);
        copy_tree(&published.directory(), &host.working);
        enrolled_and_synchronised(&host).await;

        // The repository's own index says the vendor is not the first-party publisher.
        {
            let catalogue = host.module.catalogue().lock().await;
            let index = catalogue
                .index(&RepositoryId::new("development").expect("a valid identifier"))
                .expect("an activated index");
            let vendor = index
                .publishers
                .iter()
                .find(|publisher| publisher.id.as_str() == "example-vendor")
                .expect("the vendor's record");
            assert!(!vendor.first_party, "{vendor:?}");
        }

        let vendor_plugin =
            PluginId::new("example-vendor/claude-code-bridge").expect("a plugin identifier");
        let statement = serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(package.join("plugin.json")).expect("a manifest"),
        )
        .expect("a readable manifest")["native_bridge"]["grant_statement"]
            .as_str()
            .expect("a statement")
            .to_owned();
        let before = site.tree();
        let digest = published.manifest_digest().to_string();
        let _: wire::PluginInstallResult = ok(install_release(
            &host,
            "development",
            &vendor_plugin,
            &statement,
            &digest,
            true,
        )
        .await);
        let _: wire::PluginEnableResult =
            ok(plugin_change_of(&host, &vendor_plugin, Method::PluginEnable).await);

        // The daemon applied the vendor's own recipe: its three files, byte for byte, in the
        // application's directory.
        let after = site.tree();
        for (placed, source) in [
            (
                "skills/kalareach-channels/.claude-plugin/plugin.json",
                "bridge/plugin-manifest.json",
            ),
            (
                "skills/kalareach-channels/.mcp.json",
                "bridge/mcp-servers.json",
            ),
            (
                "skills/kalareach-channels/hooks/hooks.json",
                "bridge/hooks.json",
            ),
        ] {
            assert!(
                !before.contains_key(placed),
                "{placed} was not there before"
            );
            assert_eq!(
                after.get(placed),
                Some(&Some(
                    std::fs::read(package.join(source)).expect("a bridge file")
                )),
                "{placed} is the vendor's {source}"
            );
        }

        // What the worker is handed is the vendor's installed package, with the bridge the host put
        // in place, and what it reads of it is the vendor's.
        let snapshot = host
            .module
            .snapshot_within(
                &[],
                tokio::time::Instant::now() + std::time::Duration::from_secs(30),
            )
            .await
            .expect("computed");
        let admitted = snapshot
            .packages
            .iter()
            .find(|package| package.plugin_id == vendor_plugin)
            .expect("the vendor's package is admitted");
        assert_eq!(admitted.publisher_id.as_str(), "example-vendor");
        assert_eq!(
            admitted
                .bridge
                .0
                .as_ref()
                .map(|bridge| bridge.application.as_str()),
            Some("claude-code"),
            "the host put the vendor's bridge in place and says so"
        );
        let connector = kr_worker::broker::connectors::InstalledConnector::read(
            kr_worker::broker::catalogue::source_of(admitted),
        )
        .expect("the worker reads the installed package");
        assert_eq!(connector.plugin_id(), vendor_plugin);
        assert!(
            connector.installed_bridge().is_some(),
            "the worker has the vendor's bridge"
        );
        let offered: Vec<(String, String)> = connector
            .offered_decisions()
            .into_iter()
            .map(|decision| (decision.option_id, decision.label))
            .collect();
        assert_eq!(
            offered,
            [
                ("allow".to_owned(), "Approve in Claude Code".to_owned()),
                ("deny".to_owned(), "Decline in Claude Code".to_owned()),
            ],
            "the decisions the table maps are offered under the vendor's labels"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.14 and KR-ACC-017: a change under the catalogue lock leaves the executor
// ---------------------------------------------------------------------------------------------

/// A sync, an installation and the reads of a catalogue of ten thousand entries, as the daemon
/// serves them, hold no thread the daemon's other tasks run on.
///
/// The daemon runs a change in a task of its own beside the tasks of every terminal, on a runtime
/// with a few worker threads. A change that does its blocking work on its worker keeps the tasks
/// queued on that worker waiting until it is done. These cases run the change on a runtime with
/// one worker thread, beside a task that stands for a terminal's input task, and make the change
/// ask that task for a run of turns at the point under test and wait for them: only a change that
/// has handed the worker's other tasks on can be answered, so the cases decide by what the input
/// task did and never by how long anything took.
mod off_the_executor {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::generations::{Generation, GenerationSpec, synthetic_index};
    use super::*;

    /// How many turns the input task makes for each request.
    const TURNS: usize = 200;

    /// What ends a run in which the input task never got a turn. A run that passes never reaches
    /// it.
    const BOUND: std::time::Duration = std::time::Duration::from_secs(30);

    /// A task that stands for a terminal's input task: for each request it makes `TURNS` turns on
    /// the runtime it shares with the change, and then answers.
    struct Input {
        ask: tokio::sync::mpsc::UnboundedSender<std::sync::mpsc::Sender<()>>,
        answered: AtomicUsize,
    }

    impl Input {
        fn start() -> Arc<Self> {
            let (ask, mut asked) =
                tokio::sync::mpsc::unbounded_channel::<std::sync::mpsc::Sender<()>>();
            tokio::spawn(async move {
                while let Some(answer) = asked.recv().await {
                    for _ in 0..TURNS {
                        tokio::task::yield_now().await;
                    }
                    let _ = answer.send(());
                }
            });
            Arc::new(Self {
                ask,
                answered: AtomicUsize::new(0),
            })
        }

        /// Asks the task for a fresh run of turns and waits, on the calling thread, for its
        /// answer. A turn that began before this request cannot answer it.
        fn turns(&self) -> CatalogueResult<()> {
            let (answer, answered) = std::sync::mpsc::channel();
            self.ask
                .send(answer)
                .map_err(|_| CatalogueError::StorageUnavailable {
                    detail: "the input task ended".to_owned(),
                })?;
            answered
                .recv_timeout(BOUND)
                .map_err(|_| CatalogueError::StorageUnavailable {
                    detail: "the input task made no turn while the catalogue held its thread"
                        .to_owned(),
                })?;
            self.answered.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn answers(&self) -> usize {
            self.answered.load(Ordering::SeqCst)
        }
    }

    /// The daemon's admission as far as the catalogue sees it, with a run of the input task's
    /// turns asked for where the change asks whether it may go on and at each commit.
    struct Handshaking {
        input: Arc<Input>,
    }

    impl Authority for Handshaking {
        fn check(&self) -> CatalogueResult<()> {
            self.input.turns()
        }

        fn commit(
            &self,
            _effect: &Effect,
            commit: &mut dyn FnMut() -> CatalogueResult<()>,
        ) -> CatalogueResult<()> {
            self.input.turns()?;
            commit()
        }

        fn owner_confirmed(&self) -> bool {
            false
        }
    }

    impl Admission for Handshaking {
        fn accepted_deadline_ms(&self) -> Option<u64> {
            None
        }

        fn check_retained(&self) -> CatalogueResult<()> {
            Authority::check(self)
        }
    }

    /// A host whose catalogue has a repository of ten thousand entries enrolled, and the
    /// generation behind it.
    async fn crowded() -> (Arc<Host>, Generation, tempfile::TempDir) {
        let host = Arc::new(host());
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(
            home.path(),
            GenerationSpec {
                listed_only: synthetic_index(9_999).entries,
                ..GenerationSpec::default()
            },
        )
        .await;
        let enrolment = Enrolment::new(
            RepositoryId::new("crowded").expect("a repository identifier"),
            RepositoryKind::Community,
            generation.metadata_url(),
            generation.targets_url(),
            generation.root_bytes(),
            kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .expect("an enrollable repository");
        host.module
            .catalogue()
            .lock()
            .await
            .enrol(enrolment, true)
            .expect("the owner adopted the root");
        (host, generation, home)
    }

    /// One change, run in a task of its own on the runtime as both routes run it.
    async fn changed<P: serde::Serialize>(
        host: &Arc<Host>,
        method: Method,
        params: &P,
        admission: Arc<dyn Admission>,
    ) -> Result<ParamsValue, kr_protocol::error::ProtocolError> {
        let host = Arc::clone(host);
        let request = mutation(method, host.environment_id, params);
        tokio::spawn(async move {
            host.module
                .write(
                    &ActorId::new("kr:local").expect("an actor"),
                    &request,
                    method,
                    None,
                    admission,
                    None,
                )
                .await
                .into_answer_for_test()
        })
        .await
        .expect("the change ran to its end")
    }

    /// One read, run in a task of its own.
    async fn read<P: serde::Serialize>(
        host: &Arc<Host>,
        method: Method,
        params: &P,
    ) -> Result<ParamsValue, kr_protocol::error::ProtocolError> {
        let host = Arc::clone(host);
        let request = request(method, params);
        tokio::spawn(async move {
            host.module
                .read(ActorIngress::LocalIpc, &request, None)
                .await
        })
        .await
        .expect("the read ran to its end")
    }

    /// The daemon builds its runtime with `Builder::new_multi_thread().enable_all()` and runs the
    /// seed on the main thread inside that runtime's `block_on`, where `block_in_place` is allowed
    /// but there is no worker queue to hand on; every other change runs in a task on a worker.
    /// Both places run a change, and a suite whose tests build a current-thread runtime (where
    /// `block_in_place` panics) runs the same changes inline.
    #[test]
    fn a_change_runs_on_the_daemons_own_runtime_from_its_main_thread_and_from_a_task() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime built as the daemon builds its own");
        let host = Arc::new(host());
        let sync = |host: &Host| {
            mutation(
                Method::CatalogueSync,
                host.environment_id,
                &wire::CatalogueSyncParams {
                    environment_id: host.environment_id,
                    catalogue_id: "development".to_owned(),
                },
            )
        };
        runtime.block_on(async {
            let _: wire::CatalogueAddResult = ok(host
                .module
                .write_frame_admitted(
                    &mutation(
                        Method::CatalogueAdd,
                        host.environment_id,
                        &add_params(&host),
                    ),
                    Method::CatalogueAdd,
                    Some(host.confirmations()),
                )
                .await);
            let _: wire::CatalogueSyncResult = ok(host
                .module
                .write_frame_admitted(&sync(&host), Method::CatalogueSync, None)
                .await);
        });
        let again = Arc::clone(&host);
        let synced: wire::CatalogueSyncResult = runtime.block_on(async move {
            let task = tokio::spawn(async move {
                ok(again
                    .module
                    .write_frame_admitted(&sync(&again), Method::CatalogueSync, None)
                    .await)
            });
            task.await.expect("the change ran to its end")
        });
        assert_eq!(synced.generation.get(), 1);
    }

    /// KR-REQ-11.14, the part about no input delay: a sync and an installation of a repository of
    /// ten thousand entries are answered while the input task takes its turns at each of their
    /// checks and commits, so the change leaves the daemon's other tasks running.
    ///
    /// KR-ACC-017, the part about syncing ten thousand definitions: the sync answers with all ten
    /// thousand entries and the installation from it succeeds. Not shown here: browsing offline,
    /// cached and uncached activation, mirror quotas, delegation, interrupted generations or pinned
    /// bindings.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn kr_ac_017_a_sync_and_an_installation_of_ten_thousand_entries_leave_the_input_task_running()
     {
        let (host, generation, _home) = crowded().await;
        let input = Input::start();
        let admission: Arc<dyn Admission> = Arc::new(Handshaking {
            input: Arc::clone(&input),
        });

        let synced: wire::CatalogueSyncResult = changed(
            &host,
            Method::CatalogueSync,
            &wire::CatalogueSyncParams {
                environment_id: host.environment_id,
                catalogue_id: "crowded".to_owned(),
            },
            Arc::clone(&admission),
        )
        .await
        .expect("the sync was answered while the input task ran")
        .to_typed()
        .expect("a result");
        assert_eq!(synced.entries, U64::new(10_000));
        assert!(
            input.answers() > 2,
            "the input task was asked at the sync's checks and commits, not only once"
        );

        let before = input.answers();
        let installed: wire::PluginInstallResult = changed(
            &host,
            Method::PluginInstall,
            &wire::PluginInstallParams {
                environment_id: host.environment_id,
                catalogue_id: "crowded".to_owned(),
                plugin_id: plugin(),
                version: "0.1.0".to_owned(),
                package_digest: generation.manifest_digest().to_string(),
                grant: Vec::new(),
                owner_confirmation: Nullable::null(),
            },
            admission,
        )
        .await
        .expect("the installation was answered while the input task ran")
        .to_typed()
        .expect("a result");
        assert_eq!(installed.plugin.plugin_id, plugin());
        assert!(
            input.answers() > before + 2,
            "the input task was asked at the installation's checks and commits too"
        );
    }

    /// KR-REQ-11.14, the part about no input delay: the reads of an installed plugin's capabilities
    /// and of the plugin list, from a catalogue of ten thousand entries, are answered while the
    /// input task takes its turns at the point where each read holds its thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn kr_ac_017_the_reads_of_a_catalogue_of_ten_thousand_entries_leave_the_input_task_running()
     {
        let (host, generation, _home) = crowded().await;
        let installing: Arc<dyn Admission> = Arc::new(Owner::acting());
        let _: wire::CatalogueSyncResult = changed(
            &host,
            Method::CatalogueSync,
            &wire::CatalogueSyncParams {
                environment_id: host.environment_id,
                catalogue_id: "crowded".to_owned(),
            },
            Arc::clone(&installing),
        )
        .await
        .expect("synced")
        .to_typed()
        .expect("a result");
        let _: wire::PluginInstallResult = changed(
            &host,
            Method::PluginInstall,
            &wire::PluginInstallParams {
                environment_id: host.environment_id,
                catalogue_id: "crowded".to_owned(),
                plugin_id: plugin(),
                version: "0.1.0".to_owned(),
                package_digest: generation.manifest_digest().to_string(),
                grant: Vec::new(),
                owner_confirmation: Nullable::null(),
            },
            installing,
        )
        .await
        .expect("installed")
        .to_typed()
        .expect("a result");

        let input = Input::start();
        let held = Arc::new(AtomicUsize::new(0));
        let (asking, counting) = (Arc::clone(&input), Arc::clone(&held));
        host.module.at_testing_point(move |point| {
            if point == TestingPoint::Held {
                asking
                    .turns()
                    .expect("the input task ran while the read held its thread");
                counting.fetch_add(1, Ordering::SeqCst);
            }
        });
        let _: wire::PluginCapabilitiesResult = read(
            &host,
            Method::PluginCapabilities,
            &wire::PluginCapabilitiesParams {
                environment_id: host.environment_id,
                plugin_id: plugin(),
            },
        )
        .await
        .expect("the capabilities were answered while the input task ran")
        .to_typed()
        .expect("a result");
        assert_eq!(
            held.load(Ordering::SeqCst),
            1,
            "the read ran off the executor"
        );
        let _: wire::PluginListResult = read(
            &host,
            Method::PluginList,
            &wire::PluginListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("the list was answered while the input task ran")
        .to_typed()
        .expect("a result");
        assert_eq!(
            held.load(Ordering::SeqCst),
            2,
            "the list ran off the executor"
        );
    }
}
