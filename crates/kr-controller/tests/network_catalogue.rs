//! The two plugin method groups over the network path.
//!
//! These cases are about the paired-device ingress of the plugin catalogue and plugin method
//! groups. The registry admits a device to all thirteen methods; until now the network dispatcher
//! refused the three reads as unsupported and sent the ten mutations to the worker proxy, which
//! wants a session a catalogue mutation does not name.
//!
//! A catalogue and an installed package belong to the environment, so the daemon answers all
//! thirteen itself and a device is given what the owner's own socket is given. What is additionally
//! held against a device is its grant, the subject check that keeps a receipt from naming a session
//! the effect never touched, and the owner's own ceremony for the two confirmed methods: the
//! challenge is the host's, and the ledger consumes it exactly once.
//!
//! No worker is started here. The catalogue is a copy of the published development generation, made
//! on the internal disk before anything opens it.

mod net_support;

use std::path::Path;

use kr_client::session::Session;
use kr_crypto::keys::DeviceKeys;
use kr_plugin_catalogue::{CapabilityCeiling, Enrolment, RepositoryId, RepositoryKind};
use kr_protocol::catalogue as wire;
use kr_protocol::confirmation::{CatalogueTrustPlan, PluginGrantPlan};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{EnvironmentId, PluginId, RepositoryGeneration};
use kr_protocol::method::Method;
use kr_protocol::pairing::SensitiveAction;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable, U64};
use net_support::Host;

/// The rights a device needs to reach every catalogue and plugin method.
const CATALOGUE_RIGHTS: &[ActionRight] = &[ActionRight::HostManage];

/// How long a mutation asks for. A sync verifies metadata and an installation extracts a package.
const LIFETIME: DurationMs = DurationMs::new(120_000);

/// Where the published development generation lives inside this checkout.
fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/catalogue/development")
}

fn plugin() -> PluginId {
    PluginId::new("kalareach/example-declarative").expect("a valid plugin identifier")
}

/// Runs one read over the network.
async fn remote_read<P, R>(
    session: &Session,
    method: Method,
    params: &P,
) -> Result<R, ProtocolError>
where
    P: serde::Serialize + ?Sized,
    R: kr_protocol::wire::WireMessage,
{
    session.read(method, params).await.map_err(client_refusal)
}

/// Runs one mutation over the network, and returns whatever the daemon answered.
async fn remote_mutation<P>(
    session: &Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> Result<ParamsValue, ProtocolError>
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
        .map_err(client_refusal)
        .map(|settled| {
            settled
                .result()
                .cloned()
                .expect("a catalogue mutation answers with its result")
        })
}

/// The host's own refusal, out of whatever the client wrapped it in.
fn client_refusal(error: kr_client::error::ClientError) -> ProtocolError {
    match error {
        kr_client::error::ClientError::Host(error) => error,
        other => panic!("the host refused with something else: {other:?}"),
    }
}

fn typed<T: kr_protocol::wire::WireMessage>(value: &ParamsValue) -> T {
    value.to_typed().expect("a result of the declared shape")
}

/// A copy of the published generation, on the internal disk.
struct Published {
    _temp: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl Published {
    fn create() -> Self {
        let temp = tempfile::tempdir().expect("a temporary directory on the internal disk");
        let root = temp.path().join("development");
        copy_tree(&fixture(), &root);
        Self { _temp: temp, root }
    }

    /// The manifest digest one entry of the published index declares.
    ///
    /// A device learns a package's hash from the generation it verified. Reading it out of the
    /// same published bytes the daemon verifies is what lets this suite name the exact package
    /// `plugin.install` will be given.
    fn manifest_digest(&self, plugin_id: &PluginId, version: &str) -> String {
        let index: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.root.join("targets/index.json")).expect("a published index"),
        )
        .expect("a readable index");
        index["entries"]
            .as_array()
            .expect("the index lists entries")
            .iter()
            .find(|entry| entry["plugin_id"] == plugin_id.as_str() && entry["version"] == version)
            .expect("the published index names this package")["manifest_digest"]
            .as_str()
            .expect("a digest")
            .to_owned()
    }

    fn metadata_url(&self) -> String {
        directory_url(&self.root.join("metadata"))
    }

    fn targets_url(&self) -> String {
        directory_url(&self.root.join("targets"))
    }

    fn root_bytes(&self) -> Vec<u8> {
        std::fs::read(self.root.join("root.json")).expect("a trust root")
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

/// The key identifiers the root declares for its own role, read out of the root document.
fn root_key_ids(
    root: &[u8],
    metadata_url: &str,
    targets_url: &str,
) -> kr_protocol::scalars::CanonicalSet<String> {
    Enrolment::new(
        RepositoryId::new("development").expect("a valid identifier"),
        RepositoryKind::Local,
        url::Url::parse(metadata_url).expect("a location"),
        url::Url::parse(targets_url).expect("a location"),
        root.to_vec(),
        kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrolment")
    .root_key_ids()
    .expect("a readable root")
    .into_iter()
    .collect()
}

/// The parameters of a `catalogue.add`, with the owner's confirmation of that exact enrolment.
fn add_params(host: &Host, owner: &DeviceKeys, published: &Published) -> wire::CatalogueAddParams {
    use base64::Engine as _;
    let root = published.root_bytes();
    let metadata_url = published.metadata_url();
    let targets_url = published.targets_url();
    let mut params = wire::CatalogueAddParams {
        environment_id: host.environment_id,
        catalogue_id: "development".to_owned(),
        kind: wire::CatalogueKind::Local,
        metadata_url: metadata_url.clone(),
        targets_url: targets_url.clone(),
        root: base64::engine::general_purpose::STANDARD.encode(&root),
        budgets: budgets(),
        ceiling: Vec::new(),
        owner_confirmation: Nullable::null(),
    };
    // The owner is asked about this exact enrolment: this repository, its locations, this root,
    // its budgets and this ceiling.
    let digest = CatalogueTrustPlan::of_request(
        &params,
        kr_plugin_sdk::digest::PayloadDigest::of(&root).to_string(),
        root_key_ids(&root, &metadata_url, &targets_url),
    )
    .action_digest()
    .expect("a digest");
    params.owner_confirmation =
        Nullable::some(host.confirm(owner, SensitiveAction::TrustRepositoryRoot, digest));
    params
}

/// The parameters of a `plugin.grant`, with the owner's confirmation of that exact grant.
fn grant_params(
    host: &Host,
    owner: &DeviceKeys,
    package_digest: &str,
    grant: Vec<String>,
) -> wire::PluginGrantParams {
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
        owner_confirmation: host.confirm(owner, SensitiveAction::GrantExecutableCapability, digest),
    }
}

// ---------------------------------------------------------------------------------------------
// The plugin catalogue and plugin method groups at the paired-device ingress
// ---------------------------------------------------------------------------------------------

/// KR-REQ-23.28 and KR-REQ-23.29: every one of the thirteen methods answers a paired device whose
/// grant carries `host.manage`, and answers it about this host.
///
/// The order is the product order: trust a root, synchronise a generation, install a package from
/// it, enable it, read what it can do, and take all of it away again.
///
/// Shown here: all thirteen methods answer a device that holds `host.manage`; a root is added under
/// the owner's confirmation, and its generation is synchronised, listed and pinned; an install is
/// on the hash the verified generation declares, and the capability evidence names that hash. Not
/// shown here: the refusal of a device without `host.manage`, a root added under a confirmation
/// that is no owner device's, enlarged trust, the repository's budget or ceiling, an install on a
/// hash the generation does not declare, the environment and binding checks, or scoped read
/// authority for capability queries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_28_and_23_29_a_paired_device_reaches_every_catalogue_and_plugin_method() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, session) = net_support::paired_device(&host, &owner, CATALOGUE_RIGHTS).await;
    let published = Published::create();
    let environment_id = host.environment_id;

    // Nothing is enrolled, and the device is told so rather than being refused the method.
    let listed: wire::CatalogueListResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::CatalogueList,
            &wire::CatalogueListParams { environment_id },
        )
        .await
        .expect("catalogue.list answers a device"),
    );
    assert!(listed.catalogues.is_empty());

    // catalogue.add, under the owner's confirmation of this exact root.
    let added: wire::CatalogueAddResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueAdd,
            &add_params(&host, &owner, &published),
        )
        .await
        .expect("catalogue.add answers a device"),
    );
    assert_eq!(added.catalogue.catalogue_id, "development");
    assert_eq!(added.catalogue.generation, Nullable(None));
    // Where a catalogue lives is shown to a device that may manage the host, as the host holds it,
    // a directory on this machine included.
    assert!(
        published.metadata_url().starts_with("file:///"),
        "{}",
        published.metadata_url()
    );
    assert_eq!(added.catalogue.metadata_url, published.metadata_url());
    assert_eq!(added.catalogue.targets_url, published.targets_url());

    // catalogue.sync verifies the published generation and activates its index.
    let synced: wire::CatalogueSyncResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueSync,
            &wire::CatalogueSyncParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
        )
        .await
        .expect("catalogue.sync answers a device"),
    );
    assert_eq!(synced.generation.get(), 1);
    assert_eq!(synced.entries, U64::new(7));

    // catalogue.list now describes what this host trusts.
    let listed: wire::CatalogueListResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::CatalogueList,
            &wire::CatalogueListParams { environment_id },
        )
        .await
        .expect("catalogue.list answers a device"),
    );
    assert_eq!(listed.catalogues.len(), 1);
    assert_eq!(
        listed.catalogues[0].generation,
        Nullable(Some(RepositoryGeneration::new(1)))
    );
    assert_eq!(listed.catalogues[0].metadata_url, published.metadata_url());
    assert_eq!(listed.catalogues[0].targets_url, published.targets_url());

    // catalogue.pin holds it at the generation the device read.
    let pinned: wire::CataloguePinResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CataloguePin,
            &wire::CataloguePinParams {
                environment_id,
                catalogue_id: "development".to_owned(),
                generation: Nullable(Some(RepositoryGeneration::new(1))),
            },
        )
        .await
        .expect("catalogue.pin answers a device"),
    );
    assert_eq!(
        pinned.catalogue.pinned_generation,
        Nullable(Some(RepositoryGeneration::new(1)))
    );

    // plugin.install, on the exact hash the verified generation declares.
    let package_digest = published.manifest_digest(&plugin(), "0.1.0");
    let installed: wire::PluginInstallResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginInstall,
            &wire::PluginInstallParams {
                environment_id,
                catalogue_id: "development".to_owned(),
                plugin_id: plugin(),
                version: "0.1.0".to_owned(),
                package_digest: package_digest.clone(),
                grant: Vec::new(),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("plugin.install answers a device"),
    );
    assert_eq!(installed.plugin.package_digest, package_digest);
    assert!(!installed.plugin.enabled, "installing does not enable");

    // plugin.enable and plugin.pin.
    let enabled: wire::PluginEnableResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginEnable,
            &wire::PluginEnableParams {
                environment_id,
                plugin_id: plugin(),
            },
        )
        .await
        .expect("plugin.enable answers a device"),
    );
    assert!(enabled.plugin.enabled);

    let held: wire::PluginPinResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginPin,
            &wire::PluginPinParams {
                environment_id,
                plugin_id: plugin(),
                package_digest: Nullable(Some(package_digest.clone())),
            },
        )
        .await
        .expect("plugin.pin answers a device"),
    );
    assert!(held.plugin.pinned);

    // plugin.list and the scoped capability query. The evidence names the exact package hash the
    // installation is on, which is what makes the answer about this installation rather than about
    // whatever the repository now publishes.
    let plugins: wire::PluginListResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::PluginList,
            &wire::PluginListParams { environment_id },
        )
        .await
        .expect("plugin.list answers a device"),
    );
    assert_eq!(plugins.plugins.len(), 1);
    assert_eq!(plugins.plugins[0].catalogue_id, "development");

    let capabilities: wire::PluginCapabilitiesResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::PluginCapabilities,
            &wire::PluginCapabilitiesParams {
                environment_id,
                plugin_id: plugin(),
            },
        )
        .await
        .expect("plugin.capabilities answers a device"),
    );
    assert_eq!(capabilities.plugin.package_digest, package_digest);
    assert_eq!(
        capabilities.capabilities.len(),
        capabilities.evidence.len(),
        "every requested capability has an answer"
    );
    for record in &capabilities.evidence {
        assert_eq!(
            record.package_digest, package_digest,
            "evidence names the exact package hash it is about"
        );
    }

    // plugin.grant completes over the network, under the owner's confirmation of that exact
    // grant: the capability is one the package asks for and the repository's ceiling reaches.
    let granted: wire::PluginGrantResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginGrant,
            &grant_params(
                &host,
                &owner,
                &package_digest,
                vec!["broker.semantic_events".to_owned()],
            ),
        )
        .await
        .expect("plugin.grant answers a device"),
    );
    assert!(
        granted.capabilities.iter().any(|grant| {
            grant.capability.as_str().contains("broker.semantic_events") && grant.permitted
        }),
        "{granted:?}"
    );

    // And it reaches the module's own decision: a capability this package does not ask for is
    // refused by name, which nothing in the dispatcher knows how to say.
    let refused = remote_mutation(
        &session,
        environment_id,
        Method::PluginGrant,
        &grant_params(
            &host,
            &owner,
            &package_digest,
            vec!["filesystem.read".to_owned()],
        ),
    )
    .await
    .expect_err("this package does not ask for filesystem.read");
    assert_eq!(refused.code, ErrorCode::PluginGrantRequired, "{refused:?}");
    assert!(
        refused.message.contains("does not request filesystem.read"),
        "{refused:?}"
    );

    // An owner confirmation this host never issued authorises nothing, whichever door it arrives
    // at: the challenge in the proof has to be one this host's own ledger is still holding.
    let mut forged = grant_params(
        &host,
        &owner,
        &package_digest,
        vec!["broker.semantic_events".to_owned()],
    );
    forged.owner_confirmation = host.confirm(
        &owner,
        SensitiveAction::GrantExecutableCapability,
        kr_protocol::scalars::Digest256::from_bytes([9u8; 32]),
    );
    let refused = remote_mutation(&session, environment_id, Method::PluginGrant, &forged)
        .await
        .expect_err("a confirmation of another action grants nothing");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // plugin.disable, plugin.remove and catalogue.remove.
    let disabled: wire::PluginEnableResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginDisable,
            &wire::PluginEnableParams {
                environment_id,
                plugin_id: plugin(),
            },
        )
        .await
        .expect("plugin.disable answers a device"),
    );
    assert!(!disabled.plugin.enabled);

    let removed: wire::PluginRemoveResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginRemove,
            &wire::PluginRemoveParams {
                environment_id,
                plugin_id: plugin(),
            },
        )
        .await
        .expect("plugin.remove answers a device"),
    );
    assert_eq!(removed.plugin_id, plugin());

    let dropped: wire::CatalogueRemoveResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueRemove,
            &wire::CatalogueRemoveParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
        )
        .await
        .expect("catalogue.remove answers a device"),
    );
    assert_eq!(dropped.catalogue_id, "development");
    assert!(dropped.installed_packages.is_empty());

    session.close();
    host.stop().await;
}

/// KR-REQ-26.42: an owner adds a private plugin repository, by its address and its own trust root, to
/// a host that has no account and selects no managed service, and the host trusts and reads it. The
/// repository is a directory on the machine, as a person's own is; before and after, the host
/// holds no account and names each managed integration as one it does without.
///
/// KR-REQ-23.28, the success path of adding and synchronising a root only: `catalogue.add` under
/// the owner's confirmation of the root, and `catalogue.sync` to its first generation, answer a
/// device that holds `host.manage`. Not shown here: that `host.manage` or the confirmation is
/// required, enlarged trust, the repository's budget, or the other catalogue methods.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_26_42_an_owner_adds_a_private_plugin_repository_to_a_host_with_no_account() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    let host = Host::start_with_document(&owner, &document).await;
    host.assert_it_needs_no_account().await;
    let (_device, session) = net_support::paired_device(&host, &owner, CATALOGUE_RIGHTS).await;
    let published = Published::create();
    let environment_id = host.environment_id;

    let added: wire::CatalogueAddResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueAdd,
            &add_params(&host, &owner, &published),
        )
        .await
        .expect("catalogue.add answers a device"),
    );
    assert_eq!(added.catalogue.catalogue_id, "development");
    let synced: wire::CatalogueSyncResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueSync,
            &wire::CatalogueSyncParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
        )
        .await
        .expect("catalogue.sync answers a device"),
    );
    assert_eq!(synced.generation.get(), 1);

    host.assert_it_needs_no_account().await;
    session.close();
    host.stop().await;
}

/// A device's catalogue mutation is held to the subject rule the owner's own door applies.
///
/// A target naming a session would produce a receipt against something the effect never touched,
/// and the parameters have to name the environment the target names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_catalogue_mutation_from_a_device_names_an_environment_and_never_a_session() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, session) = net_support::paired_device(&host, &owner, CATALOGUE_RIGHTS).await;
    let environment_id = host.environment_id;

    // A complete session target, so what refuses it is the subject rule rather than an envelope
    // that named half a session.
    let mut target = ActionTarget::environment(environment_id);
    target.session_id = Nullable(Some(kr_protocol::ids::SessionId::new(kr_ipc::new_uuid())));
    target.session_epoch = Nullable(Some(kr_protocol::ids::SessionEpoch::new(1)));
    let refused = session
        .mutate(
            Method::CatalogueSync,
            target,
            None,
            &ParamsValue::empty(),
            &wire::CatalogueSyncParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
            LIFETIME,
        )
        .await
        .map(|_| ())
        .expect_err("a catalogue acts on no session");
    let refused = client_refusal(refused);
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(
        refused.message.contains("not on a session"),
        "the refusal names the subject rule: {refused:?}"
    );

    session.close();
    host.stop().await;
}

/// KR-REQ-23.28 and KR-REQ-23.29: the registry decides what a device without `host.manage`
/// reaches, and the daemon holds it there.
///
/// Both groups are admitted at this ingress, so what keeps a device out of them is the rights its
/// grant carries. Every mutation and `catalogue.list` require `host.manage`; `plugin.list` and
/// `plugin.capabilities` require no right at all, and a device without `host.manage` still reads
/// them.
///
/// Shown here: `catalogue.list`, `catalogue.sync`, `catalogue.remove` and `plugin.enable` require
/// `host.manage`, and `plugin.list` answers a device without `host.manage` but refuses an
/// environment this daemon does not own. Not shown here: the other catalogue and plugin mutations,
/// scoped read authority for `plugin.capabilities`, the repository's root, generation and budget,
/// the owner's confirmation, or the package hash, ceiling and binding checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_device_without_host_manage_reaches_is_what_the_registry_lists() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, session) =
        net_support::paired_device(&host, &owner, &[ActionRight::SessionView]).await;
    let environment_id = host.environment_id;

    let refused = remote_read::<_, ParamsValue>(
        &session,
        Method::CatalogueList,
        &wire::CatalogueListParams { environment_id },
    )
    .await
    .expect_err("catalogue.list needs host.manage");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    for method in [
        Method::CatalogueSync,
        Method::CatalogueRemove,
        Method::PluginEnable,
    ] {
        let refused = session
            .mutate(
                method,
                ActionTarget::environment(environment_id),
                None,
                &ParamsValue::empty(),
                &wire::CatalogueSyncParams {
                    environment_id,
                    catalogue_id: "development".to_owned(),
                },
                LIFETIME,
            )
            .await
            .map(|_| ())
            .expect_err("every mutation in both groups needs host.manage");
        let refused = client_refusal(refused);
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{}: {refused:?}",
            method.as_str()
        );
    }

    // The two reads the registry lists with no required right answer this device.
    let plugins: wire::PluginListResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::PluginList,
            &wire::PluginListParams { environment_id },
        )
        .await
        .expect("plugin.list requires no right"),
    );
    assert!(plugins.plugins.is_empty());

    // And an environment this daemon does not own is refused before anything is read.
    let refused = remote_read::<_, ParamsValue>(
        &session,
        Method::PluginList,
        &wire::PluginListParams {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
        },
    )
    .await
    .expect_err("this daemon owns one environment");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");

    session.close();
    host.stop().await;
}

/// A device that submits the same catalogue action twice is given its first answer back.
///
/// The receipt lives with the catalogue, beside the state the effect changed, so the answer comes
/// from the record that effect settled rather than from performing it a second time.
///
/// KR-REQ-23.24, the duplicate half only: a duplicate request from a device that is still
/// authorised returns the retained receipt without a second performance. Not shown here: the check
/// of current authority before a retained receipt is returned, as for a device that has been
/// revoked, or the rule for a replacement action identifier after an uncertain result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resubmitted_catalogue_action_is_answered_from_its_own_record() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(CATALOGUE_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();
    let published = Published::create();
    let environment_id = host.environment_id;

    let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let params = add_params(&host, &owner, &published);
    // The window is part of what an action is, and the host renews the one a connection holds, so
    // the action is presented the second time under the window it was first presented under: under
    // a renewed one the resubmission would be another action.
    let window = raw.action_window_id();
    let submitted_at = kr_ipc::now_ms().get();
    let first: wire::CatalogueAddResult = typed(
        &raw.mutate_in(
            window.clone(),
            Method::CatalogueAdd,
            action_id,
            ActionTarget::environment(environment_id),
            &params,
        )
        .await
        .expect("catalogue.add answers a device"),
    );
    let read_receipt = || async {
        typed::<kr_protocol::receipt::ActionReadResult>(
            &raw.read(
                Method::ActionRead,
                &kr_protocol::receipt::ActionReadParams {
                    action_id,
                    session_id: None,
                },
            )
            .await
            .expect("action.read answers for a catalogue action"),
        )
    };
    // The receipt keeps the deadline the daemon accepted the action under, which is inside the
    // lifetime the device asked for.
    let accepted = read_receipt().await;
    let deadline = accepted
        .receipt
        .accepted_deadline_ms
        .0
        .expect("the deadline the action was accepted under")
        .get();
    assert!(
        deadline > submitted_at && deadline <= kr_ipc::now_ms().get() + 120_000,
        "{deadline} is inside the lifetime asked for at {submitted_at}"
    );

    // The same identity and the same payload. A second enrolment of one root is refused, so an
    // answer that repeats the first can only have come from the record the first settled.
    let again: wire::CatalogueAddResult = typed(
        &raw.mutate_in(
            window,
            Method::CatalogueAdd,
            action_id,
            ActionTarget::environment(environment_id),
            &params,
        )
        .await
        .expect("the resubmission is answered rather than performed"),
    );
    assert_eq!(again.catalogue.catalogue_id, first.catalogue.catalogue_id);
    assert_eq!(again.catalogue.root_digest, first.catalogue.root_digest);

    // The receipt is readable where the action was: it names no session, so the catalogue that
    // performed the action answers, with the state it settled in and the answer it gave. The
    // resubmission moved nothing in it, the accepted deadline included.
    let read = read_receipt().await;
    assert_eq!(read.receipt, accepted.receipt);
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Applied
    );
    assert_eq!(read.receipt.action_id, action_id);
    let retained: wire::CatalogueAddResult =
        typed(read.result.0.as_ref().expect("the retained answer"));
    assert_eq!(retained.catalogue.root_digest, first.catalogue.root_digest);

    raw.close();
    host.stop().await;
}

/// KR-REQ-10.05: the catalogue's confirmed decisions are this host's owner's, confirmed on its owner
/// devices and on nothing else. A proof of exactly this enrolment signed with a key that is not an
/// owner device's is refused and trusts nothing; the owner device's own proof then trusts it.
///
/// KR-REQ-23.28, the owner's confirmation of a new root only: `catalogue.add` by a device holding
/// `host.manage` is refused under a proof of a key that is no owner device's, and the catalogue
/// list stays empty. Not shown here: the other catalogue methods, or enlarged trust.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_catalogue_decision_is_confirmed_by_an_owner_device_and_by_nothing_else() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, session) = net_support::paired_device(&host, &owner, CATALOGUE_RIGHTS).await;
    let published = Published::create();
    let environment_id = host.environment_id;

    let stranger = DeviceKeys::generate().expect("keys that are no owner device's");
    let refused = remote_mutation(
        &session,
        environment_id,
        Method::CatalogueAdd,
        &add_params(&host, &stranger, &published),
    )
    .await
    .expect_err("a key that is no owner device's confirms nothing");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    let listed: wire::CatalogueListResult = typed(
        &remote_read::<_, ParamsValue>(
            &session,
            Method::CatalogueList,
            &wire::CatalogueListParams { environment_id },
        )
        .await
        .expect("catalogue.list answers a device"),
    );
    assert!(listed.catalogues.is_empty(), "nothing was trusted");

    let _: wire::CatalogueAddResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueAdd,
            &add_params(&host, &owner, &published),
        )
        .await
        .expect("the owner device's own proof trusts it"),
    );
    host.stop().await;
}

/// KR-REQ-10.05: granting an installed package a capability is this host's owner's decision,
/// confirmed on its owner device and on nothing else. The exact grant is refused under a proof
/// signed with a stranger's key, under the owner's own key on the terminal bootstrap's channel,
/// under the owner device's proof of another capability set, and under the owner device's proof of
/// the exact grant once a grant has spent it. After each refusal the host has accepted no proof,
/// and what the package may do reads the same. The owner device's own proof of the exact grant
/// grants it, and the host records that proof as accepted from the owner device and spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_grant_is_confirmed_by_an_owner_device_and_by_nothing_else() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, session) = net_support::paired_device(&host, &owner, CATALOGUE_RIGHTS).await;
    let published = Published::create();
    let environment_id = host.environment_id;

    // Something to grant: a trusted repository, its generation, and a package installed from it.
    let _: wire::CatalogueAddResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueAdd,
            &add_params(&host, &owner, &published),
        )
        .await
        .expect("the owner device's proof trusts the repository"),
    );
    let _: wire::CatalogueSyncResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::CatalogueSync,
            &wire::CatalogueSyncParams {
                environment_id,
                catalogue_id: "development".to_owned(),
            },
        )
        .await
        .expect("the generation verifies"),
    );
    let package_digest = published.manifest_digest(&plugin(), "0.1.0");
    let _: wire::PluginInstallResult = typed(
        &remote_mutation(
            &session,
            environment_id,
            Method::PluginInstall,
            &wire::PluginInstallParams {
                environment_id,
                catalogue_id: "development".to_owned(),
                plugin_id: plugin(),
                version: "0.1.0".to_owned(),
                package_digest: package_digest.clone(),
                grant: Vec::new(),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("installed with nothing granted"),
    );

    // What the package may do: the installation and each capability's decision. The evidence
    // beside them says when it was gathered, which is not a decision.
    let read = || async {
        let read: wire::PluginCapabilitiesResult = typed(
            &remote_read::<_, ParamsValue>(
                &session,
                Method::PluginCapabilities,
                &wire::PluginCapabilitiesParams {
                    environment_id,
                    plugin_id: plugin(),
                },
            )
            .await
            .expect("plugin.capabilities answers a device"),
        );
        (read.plugin, read.capabilities)
    };
    let accepted = |proof: &kr_protocol::pairing::OwnerConfirmationProof| {
        host.network()
            .pairing()
            .rows()
            .acceptance(proof.request.confirmation_id)
            .expect("readable")
    };
    let refuses = |params: wire::PluginGrantParams, what: &'static str| {
        let session = &session;
        async move {
            let refused = remote_mutation(session, environment_id, Method::PluginGrant, &params)
                .await
                .expect_err(what);
            assert_eq!(
                refused.code,
                ErrorCode::PermissionDenied,
                "{what}: {refused:?}"
            );
            params.owner_confirmation
        }
    };
    let asked = vec!["broker.semantic_events".to_owned()];
    let before = read().await;

    // A key that is no owner device's.
    let stranger = DeviceKeys::generate().expect("keys that are no owner device's");
    let proof = refuses(
        grant_params(&host, &stranger, &package_digest, asked.clone()),
        "a stranger's key grants nothing",
    )
    .await;
    assert!(accepted(&proof).is_none(), "the host accepted no proof");
    assert_eq!(read().await, before);

    // The owner's own key, on the channel only the first owner's terminal bootstrap may use.
    let mut bootstrap = grant_params(&host, &owner, &package_digest, asked.clone());
    bootstrap.owner_confirmation = kr_pairing::confirm::sign_confirmation(
        &owner.authorisation,
        &bootstrap.owner_confirmation.request,
        kr_protocol::pairing::ConfirmationChannel::LocalBootstrapTerminal,
    )
    .expect("a proof");
    let proof = refuses(bootstrap, "the bootstrap's channel grants nothing").await;
    assert!(accepted(&proof).is_none(), "the host accepted no proof");
    assert_eq!(read().await, before);

    // The owner device's proof of another capability set, carried to this one.
    let mut another = grant_params(&host, &owner, &package_digest, asked.clone());
    another.owner_confirmation =
        grant_params(&host, &owner, &package_digest, Vec::new()).owner_confirmation;
    let proof = refuses(another, "a proof of another set grants nothing").await;
    assert!(accepted(&proof).is_none(), "the host accepted no proof");
    assert_eq!(read().await, before);

    // The owner device's own proof of the exact grant grants it, and is spent doing so.
    let exact = grant_params(&host, &owner, &package_digest, asked.clone());
    let granted: wire::PluginGrantResult = typed(
        &remote_mutation(&session, environment_id, Method::PluginGrant, &exact)
            .await
            .expect("the owner device's own proof grants it"),
    );
    assert_eq!(granted.plugin.package_digest, package_digest);
    let spent = accepted(&exact.owner_confirmation).expect("the host accepted the owner's proof");
    assert_eq!(spent.channel, "owner_device_presence");
    assert!(spent.consumed_at_ms.is_some(), "the grant spent it");
    let after = read().await;

    // Once spent, the same proof grants nothing again, and its record stays as it was.
    let proof = refuses(exact, "a spent proof grants nothing").await;
    assert_eq!(accepted(&proof), Some(spent));
    assert_eq!(read().await, after);

    session.close();
    host.stop().await;
}

/// A catalogue action that fails on a file of this host is answered to a device, and recorded in
/// its receipt, without the file's place; the owner's own client is told it.
///
/// The generation a device asked the host to read is taken away before the read, so the failure is
/// the one a real host meets when a repository it trusts has gone. The receipt is the catalogue's
/// own, which a device reads back with `action.read`, and it says that its message was replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_catalogue_action_does_not_show_a_device_where_the_generation_was() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(CATALOGUE_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();
    let published = Published::create();
    let environment_id = host.environment_id;
    let _: wire::CatalogueAddResult = typed(
        &raw.mutate(
            Method::CatalogueAdd,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment_id),
            &add_params(&host, &owner, &published),
        )
        .await
        .expect("catalogue.add answers a device"),
    );
    let place = published
        ._temp
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a name")
        .to_owned();
    std::fs::remove_dir_all(&published.root).expect("the generation goes away");

    let sync = wire::CatalogueSyncParams {
        environment_id,
        catalogue_id: "development".to_owned(),
    };
    let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let told = net_support::refusal(
        raw.mutate(
            Method::CatalogueSync,
            action_id,
            ActionTarget::environment(environment_id),
            &sync,
        )
        .await,
    );
    assert!(!told.message.contains(&place), "{told:?}");
    let read: kr_protocol::receipt::ActionReadResult = typed(
        &raw.read(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await
        .expect("action.read answers for a catalogue action"),
    );
    assert!(read.receipt.error_withheld, "{:?}", read.receipt);
    let recorded = read.receipt.error.0.expect("the failure is recorded");
    assert_eq!(recorded.code, told.code);
    assert!(!recorded.message.contains(&place), "{recorded:?}");

    // The owner, on the local socket, is told where the generation was.
    let mut local = host.client().await;
    let owner_told = net_support::refusal(
        local
            .mutate(
                Method::CatalogueSync,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &sync,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert!(owner_told.message.contains(&place), "{owner_told:?}");

    raw.close();
    host.stop().await;
}

/// A catalogue action that fails without naming anything of the host is read back by the device that
/// submitted it as the host wrote it, with nothing marked as withheld.
///
/// The action asks for a repository that was never enrolled, so the failure is the catalogue's own
/// sentence and carries no path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_catalogue_action_that_names_nothing_of_the_host_is_read_back_whole() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(CATALOGUE_RIGHTS),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();
    let environment_id = host.environment_id;
    let sync = wire::CatalogueSyncParams {
        environment_id,
        catalogue_id: "never-enrolled".to_owned(),
    };
    let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let told = net_support::refusal(
        raw.mutate(
            Method::CatalogueSync,
            action_id,
            ActionTarget::environment(environment_id),
            &sync,
        )
        .await,
    );
    let read: kr_protocol::receipt::ActionReadResult = typed(
        &raw.read(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await
        .expect("action.read answers for a catalogue action"),
    );
    let recorded = read
        .receipt
        .error
        .0
        .clone()
        .expect("the failure is recorded");
    assert_eq!(recorded, told, "the receipt says what the answer said");
    assert!(
        !read.receipt.error_withheld,
        "a message that names nothing of the host is not marked as withheld: {:?}",
        read.receipt
    );

    raw.close();
    host.stop().await;
}

#[cfg(unix)]
fn paired_setup_required(bundle: &kr_plugin_catalogue::SeedBundle) -> bool {
    use kr_plugin_catalogue::Permitted;

    let Some(mode) = std::env::var_os("KR_REQUIRE_PAIRED_SETUP") else {
        assert_eq!(
            bundle.trust().tester().is_some(),
            kr_plugin_catalogue::SeedTrust::compiled()
                .tester()
                .is_some()
        );
        return false;
    };
    let required = match mode.to_str() {
        Some("development") => Permitted::Development,
        Some("1") => Permitted::Tester,
        _ => panic!("unknown paired setup mode {mode:?}"),
    };
    assert_eq!(
        bundle.trust().tester().is_some(),
        required == Permitted::Tester
    );
    assert_eq!(bundle.trust().permit(bundle.highest_root()), Ok(required));
    true
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_setup_spends_one_answer_and_keeps_one_applied_receipt() {
    tokio::time::timeout(std::time::Duration::from_secs(180), async {
        use kr_protocol::agent_programs::{
            HostAgentProgramsListParams, HostAgentProgramsListResult,
        };
        use kr_protocol::confirmation::{
            ConfirmationDisplay, ConfirmationSubject, OwnerConfirmationCompleteParams,
            OwnerConfirmationPendingParams, OwnerConfirmationPendingResult,
            OwnerConfirmationRequestParams, OwnerConfirmationRequestResult,
        };
        use kr_protocol::ids::ActionId;
        use kr_protocol::pairing::ConfirmationChannel;
        let owner = DeviceKeys::generate().expect("keys");
        let host = Host::start(&owner).await;
        let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("compiled bundle");
        let required = paired_setup_required(&bundle);
        let outcome = host.controller().seed_catalogue(&bundle).await;
        let record = host.owner.as_ref().expect("pairing");
        let device = host.owner_device.as_ref().expect("owner");
        let raw = net_support::RawDevice::connect(&host, device, record).await;
        raw.claim();
        let programs = program_directory();
        let root = net_support::program_root(&host, &programs);
        let marker = programs.path().join("started");
        kr_ipc::testing::place_script(
            &programs.path().join("codex"),
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/started\"\n",
        );
        check_program_path(root, &programs.path().join("codex"));
        host.controller()
            .catalogue()
            .search_path()
            .report_at(
                &[programs.path().display().to_string()],
                std::time::Instant::now(),
            )
            .expect("path");
        let offers = async || {
            typed::<HostAgentProgramsListResult>(
                &raw.read(
                    Method::HostAgentProgramsList,
                    &HostAgentProgramsListParams {},
                )
                .await
                .expect("discovery"),
            )
        };
        let list = offers().await;
        if required {
            assert!(outcome.failure.is_none(), "{}", outcome.report());
            let [offer] = list.setup.as_slice() else {
                panic!("one setup offer: {list:?}")
            };
            let row = list
                .packages
                .iter()
                .find(|row| row.plugin_id == offer.plugin_id)
                .expect("release");
            let new_id = || ActionId::new(kr_ipc::new_uuid());
            let target = ActionTarget::environment(host.environment_id);
            let grant = record.grant.grant_id;
            let params = wire::PluginSetupParams {
                action_id: new_id(),
                device_id: record.device_id,
                grant_id: grant,
                environment_id: host.environment_id,
                catalogue_id: row.build_catalogue_id.0.clone().expect("repository"),
                plugin_id: offer.plugin_id.clone(),
                version: row.build_version.0.clone().expect("version"),
                package_digest: row.build_package_digest.0.clone().expect("digest"),
                prior: offer.prior,
                grant: offer.grant.clone(),
            };
            assert_eq!(params.plugin_id.as_str(), "kalareach/codex");
            assert_eq!(
                offer.prior,
                kr_protocol::agent_programs::SetupPrior::UntouchedSeed
            );
            assert_eq!(
                params
                    .grant
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::BTreeSet<_>>(),
                std::collections::BTreeSet::from([
                    "upstream.action",
                    "approval.decode",
                    "approval.respond",
                    "command_integration.launch"
                ])
            );
            let legacy = net_support::RawDevice::without_setup(&host, device, record).await;
            legacy.claim();
            let request_for = |p| OwnerConfirmationRequestParams {
                subject: ConfirmationSubject::PluginSetup(Box::new(p)),
            };
            let ask = async |peer: &net_support::RawDevice, id, p| {
                peer.mutate_naming_in(
                    grant,
                    peer.action_window_id(),
                    Method::OwnerConfirmationRequest,
                    id,
                    target.clone(),
                    &request_for(p),
                )
                .await
            };
            let refused =
                |result: Result<ParamsValue, ProtocolError>| result.err().map(|error| error.code);
            assert_eq!(
                refused(ask(&legacy, new_id(), params.clone()).await),
                Some(ErrorCode::PermissionDenied)
            );
            let legacy_action = wire::PluginSetupParams {
                action_id: new_id(),
                ..params.clone()
            };
            assert_eq!(
                refused(
                    legacy
                        .mutate_naming_in(
                            grant,
                            legacy.action_window_id(),
                            Method::PluginSetup,
                            legacy_action.action_id,
                            target.clone(),
                            &legacy_action
                        )
                        .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            assert_eq!(
                refused(
                    ask(
                        &raw,
                        new_id(),
                        wire::PluginSetupParams {
                            device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
                            ..params.clone()
                        }
                    )
                    .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            assert_eq!(
                refused(
                    ask(
                        &raw,
                        new_id(),
                        wire::PluginSetupParams {
                            grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
                            ..params.clone()
                        }
                    )
                    .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            let shared = new_id();
            assert_eq!(
                refused(
                    ask(
                        &raw,
                        shared,
                        wire::PluginSetupParams {
                            action_id: shared,
                            ..params.clone()
                        }
                    )
                    .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            let unconfirmed = wire::PluginSetupParams {
                action_id: new_id(),
                ..params.clone()
            };
            assert_eq!(
                raw.mutate_naming_in(
                    grant,
                    raw.action_window_id(),
                    Method::PluginSetup,
                    unconfirmed.action_id,
                    target.clone(),
                    &unconfirmed
                )
                .await
                .err()
                .map(|e| e.code),
                Some(ErrorCode::OwnerConfirmationRequired)
            );
            let old = wire::PluginSetupParams {
                action_id: new_id(),
                ..params.clone()
            };
            let old_ask = new_id();
            let old_request = ask(&raw, old_ask, old.clone()).await;
            assert!(old_request.is_ok(), "{old_request:?}");
            let expired: OwnerConfirmationRequestResult = typed(&old_request.expect("checked"));
            host.controller()
                .owner_authority()
                .pass(std::time::Duration::from_secs(121));
            assert_eq!(
                refused(ask(&raw, new_id(), old.clone()).await),
                Some(ErrorCode::OwnerConfirmationRequired)
            );
            let ask_id = new_id();
            assert_ne!(ask_id, old_ask);
            assert_ne!(old.action_id, params.action_id);
            let request = OwnerConfirmationRequestParams {
                subject: ConfirmationSubject::PluginSetup(Box::new(params.clone())),
            };
            let (reached, release) = host
                .controller()
                .pause_before_the_challenges_of_a_confirmation();
            let check = std::sync::Arc::clone(host.controller().catalogue().catalogue());
            let held = tokio::task::spawn_blocking(move || {
                reached
                    .recv_timeout(std::time::Duration::from_secs(20))
                    .expect("owner reached");
                let held = check.try_lock().is_err();
                release.send(()).expect("release");
                held
            });
            let challenge: OwnerConfirmationRequestResult = typed(
                &raw.mutate_naming_in(
                    grant,
                    raw.action_window_id(),
                    Method::OwnerConfirmationRequest,
                    ask_id,
                    target.clone(),
                    &request,
                )
                .await
                .expect("setup challenge"),
            );
            assert_ne!(
                challenge.request.confirmation_id,
                expired.request.confirmation_id
            );
            assert!(held.await.expect("catalogue check"));
            let pending = async |setup| {
                typed::<OwnerConfirmationPendingResult>(
                    &raw.read(
                        Method::OwnerConfirmationPending,
                        &OwnerConfirmationPendingParams { setup },
                    )
                    .await
                    .expect("pending"),
                )
            };
            let competing = async || {
                let next = wire::PluginSetupParams {
                    action_id: new_id(),
                    ..params.clone()
                };
                refused(ask(&raw, new_id(), next).await)
            };
            assert_eq!(
                competing().await,
                Some(ErrorCode::OwnerConfirmationRequired)
            );
            assert_eq!(pending(true).await.pending.len(), 1);
            assert!(pending(false).await.pending.is_empty());
            let legacy_list: OwnerConfirmationPendingResult = typed(
                &legacy
                    .read(
                        Method::OwnerConfirmationPending,
                        &OwnerConfirmationPendingParams { setup: true },
                    )
                    .await
                    .expect("old device pending"),
            );
            assert!(legacy_list.pending.is_empty());
            let list = pending(true).await;
            let [one] = list.pending.as_slice() else {
                panic!("one setup challenge")
            };
            assert_eq!(one.request, challenge.request);
            let ConfirmationDisplay::PluginSetup(plan) = &one.display else {
                panic!("setup display")
            };
            assert_eq!(plan.params, params);
            let stored = host.record_of(record.device_id);
            assert_eq!(record.grant.grant_id, stored.grant.grant_id);
            assert_eq!(
                plan.pairing_digest,
                kr_protocol::confirmation::PluginSetupPlan::pairing_digest(&stored.grant)
                    .expect("pairing")
            );
            assert_eq!(
                plan.action_digest().expect("digest"),
                one.request.action_digest
            );
            assert!(plan.grant_statement.is_present());
            let proof = kr_pairing::confirm::sign_confirmation(
                &owner.authorisation,
                &one.request,
                ConfirmationChannel::OwnerDevicePresence,
            )
            .expect("proof");
            raw.mutate(
                Method::OwnerConfirmationComplete,
                new_id(),
                target.clone(),
                &OwnerConfirmationCompleteParams {
                    proof,
                    bootstrap_signer: Nullable::null(),
                },
            )
            .await
            .expect("recorded");
            assert!(pending(true).await.pending[0].answered);
            assert_eq!(
                competing().await,
                Some(ErrorCode::OwnerConfirmationRequired)
            );
            assert_eq!(pending(true).await.pending.len(), 1);
            assert_eq!(
                refused(
                    raw.mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::PluginSetup,
                        new_id(),
                        target.clone(),
                        &params
                    )
                    .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            assert_eq!(
                refused(
                    raw.mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::PluginSetup,
                        old.action_id,
                        target.clone(),
                        &old
                    )
                    .await
                ),
                Some(ErrorCode::OwnerConfirmationRequired)
            );
            assert!(pending(true).await.pending[0].answered);
            let omitted = wire::PluginSetupParams {
                action_id: new_id(),
                ..params.clone()
            };
            assert_eq!(
                refused(
                    raw.mutate(
                        Method::PluginSetup,
                        omitted.action_id,
                        target.clone(),
                        &omitted
                    )
                    .await
                ),
                Some(ErrorCode::PermissionDenied)
            );
            assert!(pending(true).await.pending[0].answered);
            let window = raw.action_window_id();
            let send = || {
                raw.mutate_naming_in(
                    grant,
                    window.clone(),
                    Method::PluginSetup,
                    params.action_id,
                    target.clone(),
                    &params,
                )
            };
            // Even an answered setup remains usable when a concurrent look is busy.
            let (reached, waiting) = tokio::sync::oneshot::channel();
            let reached = std::sync::Mutex::new(Some(reached));
            let (release, held) = std::sync::mpsc::channel();
            let held = std::sync::Mutex::new(held);
            host.controller()
                .catalogue()
                .at_testing_point(move |point| {
                    if point == kr_controller::catalogue::TestingPoint::Look
                        && let Some(reached) = reached.lock().expect("signal").take()
                    {
                        let _ = reached.send(());
                        let _ = held
                            .lock()
                            .expect("hold")
                            .recv_timeout(std::time::Duration::from_secs(35));
                    }
                });
            let list_params = HostAgentProgramsListParams {};
            let request_id = new_id();
            let (look, (request_busy, busy)) = tokio::join!(
                legacy.read(Method::HostAgentProgramsList, &list_params),
                async {
                    tokio::time::timeout(std::time::Duration::from_secs(20), waiting)
                        .await
                        .expect("look started")
                        .expect("permit held");
                    let request_busy = ask(&raw, request_id, params.clone()).await;
                    let response =
                        tokio::time::timeout(std::time::Duration::from_secs(20), send()).await;
                    let _ = release.send(());
                    (request_busy, response)
                }
            );
            assert_eq!(refused(request_busy), Some(ErrorCode::ResourceUnavailable));
            for id in [request_id, params.action_id] {
                assert!(
                    host.controller()
                        .devices()
                        .action_route(&record.principal(), id)
                        .expect("route")
                        .is_none()
                );
            }
            assert_eq!(pending(true).await.pending.len(), 1);
            assert!(look.is_ok(), "{look:?}");
            let reply = busy.expect("setup answered before the deadline");
            assert_eq!(
                refused(reply),
                Some(ErrorCode::ResourceUnavailable),
                "busy setup"
            );
            assert!(pending(true).await.pending[0].answered);
            host.controller()
                .catalogue()
                .search_path()
                .report_at(
                    &[programs.path().display().to_string()],
                    std::time::Instant::now(),
                )
                .expect("unchanged report");
            let confirmed = send().await;
            assert!(confirmed.is_ok(), "{confirmed:?}");
            let first = confirmed.expect("checked");
            let result: wire::PluginInstallResult = typed(&first);
            assert!(result.plugin.enabled);
            assert_eq!(result.plugin.package_digest, params.package_digest);
            assert!(result.capabilities.iter().all(|cap| cap.permitted));
            let mut capabilities = result
                .capabilities
                .iter()
                .map(|cap| cap.capability.to_string())
                .collect::<Vec<_>>();
            capabilities.sort();
            let mut requested = plan
                .requested
                .iter()
                .map(|name| format!("plugin.{name}/1"))
                .collect::<Vec<_>>();
            requested.sort();
            assert_eq!(capabilities, requested);
            assert!(pending(true).await.pending.is_empty());
            assert!(offers().await.setup.is_empty());
            assert_eq!(send().await.expect("same answer"), first);
            let read: kr_protocol::receipt::ActionReadResult = typed(
                &raw.read(
                    Method::ActionRead,
                    &kr_protocol::receipt::ActionReadParams {
                        action_id: params.action_id,
                        session_id: None,
                    },
                )
                .await
                .expect("receipt"),
            );
            assert_eq!(
                read.receipt.state,
                kr_protocol::receipt::ReceiptState::Applied
            );
            assert_eq!(read.receipt.actor_id, record.principal());
            assert_eq!(read.receipt.action_id, params.action_id);
            assert_eq!(read.receipt.method.as_str(), "plugin.setup");
            assert_eq!(read.result.0, Some(first));
        } else if bundle.trust().permit(bundle.highest_root()).is_err() {
            assert!(list.setup.is_empty());
        }
        assert!(!marker.exists());
        drop(raw);
        host.stop().await;
    })
    .await
    .expect("bounded network setup");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_refuses_a_changed_program_expiry_and_revocation_at_commit() {
    use kr_controller::catalogue::TestingPoint;
    use kr_protocol::agent_programs::{HostAgentProgramsListParams, HostAgentProgramsListResult};
    use kr_protocol::confirmation::{
        ConfirmationSubject, OwnerConfirmationCompleteParams, OwnerConfirmationRequestParams,
        OwnerConfirmationRequestResult,
    };
    use kr_protocol::ids::ActionId;
    use kr_protocol::pairing::ConfirmationChannel;
    use kr_protocol::receipt::ReceiptState;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("compiled release");
    if !paired_setup_required(&bundle) {
        return;
    }
    for race in [
        "program",
        "report",
        "late-report",
        "replace",
        "late-earlier",
        "late-ancestor",
        "earlier",
        "package",
        "utc",
        "boot",
        "window",
        "offline",
        "revoked",
        "catalogue",
        "connector",
        "marker-clock",
        "verified",
        "late-program",
        "late-package",
        "path-read",
        "path-before",
        "path-after",
        "path-changed",
        "busy",
    ] {
        tokio::time::timeout(Duration::from_secs(180), async {
            let keys = DeviceKeys::generate().expect("keys");
            let (time, clocks) = net_support::Moved::new();
            let host = Host::start_on_clocks(&keys, clocks).await;
            if race == "offline" {
                host.controller()
                    .update_policy(|policy| {
                        policy.set_offline_validity(Some(
                            kr_protocol::sharing::OfflineValidityPolicy {
                                maximum_offline_ms: kr_protocol::scalars::DurationMs::new(30_000),
                                last_synchronised_at_ms: Nullable::some(kr_ipc::now_ms()),
                            },
                        ));
                    })
                    .expect("offline policy");
            }
            let seeded = host.controller().seed_catalogue(&bundle).await;
            assert!(seeded.failure.is_none(), "{}", seeded.report());
            let record = host.owner.as_ref().expect("owner");
            let raw = net_support::RawDevice::connect(
                &host,
                host.owner_device.as_ref().expect("device"),
                record,
            )
            .await;
            raw.claim();
            let sandbox = program_directory();
            let root = net_support::program_root(&host, &sandbox);
            let programs = kr_ipc::testing::PrivateTempDir::create_in(sandbox.path());
            let bin = programs.path().join("codex");
            let first = kr_ipc::testing::PrivateTempDir::create_in(sandbox.path());
            let earlier = first.path().to_path_buf();
            let marker = programs.path().join("started");
            kr_ipc::testing::place_script(&bin, "#!/bin/sh\ntouch \"$(dirname \"$0\")/started\"\n");
            let path = host.controller().catalogue().search_path();
            check_program_path(root, &bin);
            check_program_path(root, &earlier);
            let directories = [
                earlier.display().to_string(),
                programs.path().display().to_string(),
            ];
            path.report_at(&directories, std::time::Instant::now())
                .expect("path");
            let list: HostAgentProgramsListResult = typed(
                &raw.read(
                    Method::HostAgentProgramsList,
                    &HostAgentProgramsListParams {},
                )
                .await
                .expect("list"),
            );
            assert_eq!(list.setup.len(), 1, "{list:?}");
            let offer = &list.setup[0];
            let release = list
                .packages
                .iter()
                .find(|row| row.plugin_id == offer.plugin_id)
                .expect("package");
            let id = || ActionId::new(kr_ipc::new_uuid());
            let grant = record.grant.grant_id;
            let device_id = record.device_id;
            let params = wire::PluginSetupParams {
                action_id: id(),
                grant_id: grant,
                device_id,
                environment_id: host.environment_id,
                catalogue_id: release.build_catalogue_id.0.clone().expect("repo"),
                plugin_id: offer.plugin_id.clone(),
                version: release.build_version.0.clone().expect("version"),
                package_digest: release.build_package_digest.0.clone().expect("digest"),
                prior: offer.prior,
                grant: offer.grant.clone(),
            };
            let target = ActionTarget::environment(host.environment_id);
            if race.starts_with("path-") {
                use kr_protocol::confirmation::{
                    OwnerConfirmationPendingParams, OwnerConfirmationPendingResult,
                };
                let when = match race {
                    "path-read" => TestingPoint::Resolved,
                    "path-before" => TestingPoint::BeforeIssue,
                    _ => TestingPoint::AfterSetupClaim,
                };
                let (reached, wait) = tokio::sync::oneshot::channel();
                let reached = std::sync::Mutex::new(Some(reached));
                let (resume, paused) = std::sync::mpsc::channel();
                let paused = std::sync::Mutex::new(paused);
                host.controller()
                    .catalogue()
                    .at_testing_point(move |point| {
                        if point == when
                            && let Some(send) = reached.lock().expect("signal").take()
                        {
                            send.send(()).expect("check reached");
                            paused
                                .lock()
                                .expect("pause")
                                .recv_timeout(Duration::from_secs(20))
                                .expect("resume request");
                        }
                    });
                let ask_id = id();
                let request = OwnerConfirmationRequestParams {
                    subject: ConfirmationSubject::PluginSetup(Box::new(params.clone())),
                };
                let mut held = None;
                let (response, ()) = tokio::join!(
                    raw.mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::OwnerConfirmationRequest,
                        ask_id,
                        target.clone(),
                        &request
                    ),
                    async {
                        tokio::time::timeout(Duration::from_secs(20), wait)
                            .await
                            .expect("bounded wait")
                            .expect("path check");
                        if race == "path-changed" {
                            path.report_at(&directories[1..], std::time::Instant::now())
                                .expect("replacement report");
                        } else {
                            held = Some(path.hold_report().expect("take the report lock"));
                        }
                        resume.send(()).expect("resume");
                    }
                );
                drop(held);
                let reason = if race == "path-changed" {
                    ErrorCode::PermissionDenied
                } else {
                    ErrorCode::ResourceUnavailable
                };
                assert_eq!(response.err().map(|e| e.code), Some(reason), "{race}");
                let route = host
                    .controller()
                    .devices()
                    .action_route(&record.principal(), ask_id)
                    .expect("route");
                assert_eq!(
                    route.is_some(),
                    when == TestingPoint::AfterSetupClaim,
                    "{race}"
                );
                let pending: OwnerConfirmationPendingResult = typed(
                    &raw.read(
                        Method::OwnerConfirmationPending,
                        &OwnerConfirmationPendingParams { setup: true },
                    )
                    .await
                    .expect("pending"),
                );
                assert!(pending.pending.is_empty(), "{race}");
                drop(raw);
                host.stop().await;
                return;
            }
            if matches!(race, "catalogue" | "busy" | "connector") {
                use kr_protocol::confirmation::{
                    OwnerConfirmationPendingParams, OwnerConfirmationPendingResult,
                };
                let catalogue = Arc::clone(host.controller().catalogue().catalogue());
                let running = Arc::new(AtomicBool::new(false));
                let seen = Arc::clone(&running);
                let lock = Arc::new(std::sync::Mutex::new(None));
                let held = Arc::clone(&lock);
                let environment = host.environment_id;
                let plugin = params.plugin_id.clone();
                host.controller()
                    .catalogue()
                    .at_testing_point(move |point| {
                        let when = if race == "connector" {
                            TestingPoint::Resolved
                        } else {
                            TestingPoint::BeforeIssue
                        };
                        if point != when || seen.swap(true, Ordering::SeqCst) {
                            return;
                        }
                        let mut db = Arc::clone(&catalogue)
                            .try_lock_owned()
                            .expect("between reads");
                        match race {
                            "busy" => *held.lock().expect("hold") = Some(db),
                            "catalogue" => {
                                db.raise_admission_revision(&kr_plugin_catalogue::Owner::acting())
                                    .expect("revision");
                            }
                            _ => {
                                let seed = db
                                    .installation(environment, &plugin)
                                    .expect("row")
                                    .expect("seed");
                                let root = db.store_of(&seed).package_dir(seed.package_digest);
                                std::fs::rename(root.join("connector.json"), root.join("removed"))
                                    .expect("move connector");
                            }
                        }
                    });
                let ask_id = id();
                let response = raw
                    .mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::OwnerConfirmationRequest,
                        ask_id,
                        target.clone(),
                        &OwnerConfirmationRequestParams {
                            subject: ConfirmationSubject::PluginSetup(Box::new(params.clone())),
                        },
                    )
                    .await;
                drop(lock.lock().expect("release").take());
                assert!(running.load(Ordering::SeqCst), "{race}");
                let expected = match race {
                    "busy" => ErrorCode::ResourceUnavailable,
                    "catalogue" => ErrorCode::PermissionDenied,
                    _ => ErrorCode::StorageUnavailable,
                };
                assert_eq!(response.err().map(|e| e.code), Some(expected), "{race}");
                assert!(
                    host.controller()
                        .devices()
                        .action_route(&record.principal(), ask_id)
                        .expect("route")
                        .is_none(),
                    "{race}"
                );
                let pending: OwnerConfirmationPendingResult = typed(
                    &raw.read(
                        Method::OwnerConfirmationPending,
                        &OwnerConfirmationPendingParams { setup: true },
                    )
                    .await
                    .expect("pending"),
                );
                assert!(pending.pending.is_empty(), "{race}");
                drop(raw);
                host.stop().await;
                return;
            }
            let challenge: OwnerConfirmationRequestResult = typed(
                &raw.mutate_naming_in(
                    grant,
                    raw.action_window_id(),
                    Method::OwnerConfirmationRequest,
                    id(),
                    target.clone(),
                    &OwnerConfirmationRequestParams {
                        subject: ConfirmationSubject::PluginSetup(Box::new(params.clone())),
                    },
                )
                .await
                .expect("request"),
            );
            let proof = kr_pairing::confirm::sign_confirmation(
                &keys.authorisation,
                &challenge.request,
                ConfirmationChannel::OwnerDevicePresence,
            )
            .expect("signed");
            raw.mutate(
                Method::OwnerConfirmationComplete,
                id(),
                target.clone(),
                &OwnerConfirmationCompleteParams {
                    proof,
                    bootstrap_signer: Nullable::null(),
                },
            )
            .await
            .expect("answer");
            let revision = host
                .controller()
                .catalogue()
                .admission_revision()
                .await
                .expect("revision");
            let catalogue = host.controller().catalogue().catalogue();
            let before = catalogue
                .lock()
                .await
                .installations()
                .expect("installations");
            let installed = before
                .iter()
                .find(|item| item.plugin_id == params.plugin_id)
                .expect("seed");
            let package = catalogue
                .lock()
                .await
                .store_of(installed)
                .package_dir(installed.package_digest);
            let owner = Arc::clone(host.controller().owner_authority());
            let directory = Arc::clone(host.controller().devices());
            let witness = kr_ipc::paths::allocation_path(
                host.environment_paths().state_root(),
                host.environment_id,
            );
            let previous = std::fs::read(&witness).expect("initial checkpoint");
            let (published, pause) = tokio::sync::oneshot::channel();
            let published = std::sync::Mutex::new(Some(published));
            let (resume, wait) = std::sync::mpsc::channel();
            let wait = std::sync::Mutex::new(wait);
            let ran = Arc::new(AtomicBool::new(false));
            let signalled = Arc::clone(&ran);
            let looked = AtomicBool::new(false);
            host.controller()
                .catalogue()
                .at_testing_point(move |point| {
                    if point == TestingPoint::Look {
                        looked.store(true, Ordering::SeqCst);
                    }
                    let when = match race {
                        "program" | "report" => TestingPoint::Held,
                        "verified" | "marker-clock" | "late-report" => TestingPoint::Verified,
                        "late-program" | "late-package" | "late-earlier" | "late-ancestor"
                        | "offline" | "window" => TestingPoint::DeviceRead,
                        _ => TestingPoint::Commit,
                    };
                    if point == when
                        && looked.load(Ordering::SeqCst)
                        && !signalled.swap(true, Ordering::SeqCst)
                    {
                        if matches!(when, TestingPoint::DeviceRead | TestingPoint::Verified) {
                            assert_ne!(
                                std::fs::read(&witness).expect("published checkpoint"),
                                previous,
                                "checkpoint publication must precede final verification"
                            );
                        }
                        match race {
                            "marker-clock" => {
                                published
                                    .lock()
                                    .expect("signal")
                                    .take()
                                    .expect("once")
                                    .send(())
                                    .expect("pause");
                                wait.lock()
                                    .expect("wait")
                                    .recv_timeout(Duration::from_secs(20))
                                    .expect("resume");
                            }
                            "program" => {
                                std::fs::rename(&bin, bin.with_extension("moved")).expect("move")
                            }
                            // The first directory is empty. The report changes
                            // while the executable and the package stay the same.
                            "report" | "late-report" => {
                                path.report_at(&directories[1..], std::time::Instant::now())
                                    .expect("replace");
                            }
                            "replace" | "late-program" => {
                                std::fs::rename(&bin, bin.with_extension("moved")).expect("move");
                                kr_ipc::testing::place_script(&bin, "#!/bin/sh\nexit 1\n");
                            }
                            "late-ancestor" => {
                                use std::os::unix::fs::PermissionsExt as _;
                                std::fs::set_permissions(
                                    bin.parent().expect("directory"),
                                    std::fs::Permissions::from_mode(0o722),
                                )
                                .expect("writable ancestor");
                            }
                            "earlier" | "late-earlier" => kr_ipc::testing::place_script(
                                &earlier.join("codex"),
                                "#!/bin/sh\nexit 1\n",
                            ),
                            "verified" => {
                                let file = package.join("connector.json");
                                let moved = package.with_extension("removed");
                                std::fs::rename(&file, &moved).expect("move connector");
                                let modified = std::fs::metadata(&moved)
                                    .expect("original")
                                    .modified()
                                    .expect("time");
                                std::fs::copy(&moved, &file).expect("same bytes in another file");
                                std::fs::File::open(&file)
                                    .expect("replacement")
                                    .set_modified(modified)
                                    .expect("same modification time");
                            }
                            "package" | "late-package" => std::fs::rename(
                                package.join("connector.json"),
                                package.join("removed"),
                            )
                            .expect("move connector"),
                            "offline" => time.advance_wall(Duration::from_secs(31)),
                            "window" => time.advance_continuous(Duration::from_secs(301)),
                            "utc" => owner.pass_the_wall(Duration::from_secs(600)),
                            "boot" => owner.pass(Duration::from_secs(600)),
                            _ => assert!(
                                directory
                                    .revoke(device_id, kr_ipc::now_ms())
                                    .expect("revoke")
                            ),
                        }
                    }
                });
            let submit = raw.try_answer_in(
                Some(grant),
                raw.action_window_id(),
                Method::PluginSetup,
                params.action_id,
                target.clone(),
                &params,
            );
            if race == "marker-clock" {
                let _ = tokio::join!(submit, async {
                    tokio::time::timeout(Duration::from_secs(20), pause)
                        .await
                        .expect("bounded checkpoint wait")
                        .expect("published");
                    let writer = rusqlite::Connection::open(
                        host.state_dir()
                            .join("catalogue")
                            .join(kr_plugin_catalogue::db::DATABASE_FILE),
                    )
                    .expect("catalogue");
                    writer.busy_timeout(Duration::ZERO).expect("no wait");
                    let blocked = writer
                        .execute_batch("BEGIN IMMEDIATE")
                        .expect_err("writer must stay locked");
                    assert_eq!(
                        blocked.sqlite_error_code(),
                        Some(rusqlite::ErrorCode::DatabaseBusy)
                    );
                    host.controller()
                        .owner_authority()
                        .pass(Duration::from_secs(600));
                    resume.send(()).expect("resume publication");
                });
            } else {
                let _ = submit.await;
            }
            if race == "late-ancestor" {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(programs.path(), std::fs::Permissions::from_mode(0o700))
                    .expect("restore private directory");
            }
            assert!(ran.load(Ordering::SeqCst), "{race}");
            let receipt = host
                .controller()
                .catalogue()
                .action_read(&record.principal(), params.action_id)
                .await
                .expect("read");
            assert_eq!(
                receipt.as_ref().map(|read| read.receipt.state),
                Some(ReceiptState::Refused),
                "{race}: {receipt:?}"
            );
            if matches!(race, "program" | "report") {
                assert!(
                    host.controller()
                        .owner_authority()
                        .outstanding(&challenge.request),
                    "{race}"
                );
            }
            let expected = if race == "revoked" {
                ErrorCode::OwnerConfirmationRequired
            } else if matches!(race, "package" | "late-package" | "verified") {
                ErrorCode::InvalidArgument
            } else {
                ErrorCode::PermissionDenied
            };
            assert_eq!(
                receipt.as_ref().and_then(|read| read
                    .receipt
                    .error
                    .as_ref()
                    .map(|error| error.code)),
                Some(expected),
                "{race}: {receipt:?}"
            );
            assert_eq!(
                host.controller()
                    .catalogue()
                    .admission_revision()
                    .await
                    .expect("current"),
                revision,
                "{race}"
            );
            assert_eq!(
                catalogue.lock().await.installations().expect("current"),
                before,
                "{race}"
            );
            if race == "late-program" {
                // The first answer was spent. Restoring eligibility after refusal
                // must not let a different action reuse it.
                let offers: HostAgentProgramsListResult = typed(
                    &raw.read(
                        Method::HostAgentProgramsList,
                        &HostAgentProgramsListParams {},
                    )
                    .await
                    .expect("list after refusal"),
                );
                assert_eq!(offers.setup.len(), 1, "the refused change keeps its offer");
                let unconfirmed = wire::PluginSetupParams {
                    action_id: id(),
                    ..params.clone()
                };
                let denied = raw
                    .mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::PluginSetup,
                        unconfirmed.action_id,
                        target.clone(),
                        &unconfirmed,
                    )
                    .await
                    .expect_err("new action needs its own consent");
                assert_eq!(denied.code, ErrorCode::OwnerConfirmationRequired);
                let fresh = wire::PluginSetupParams {
                    action_id: id(),
                    ..params.clone()
                };
                let renewed: OwnerConfirmationRequestResult = typed(
                    &raw.mutate_naming_in(
                        grant,
                        raw.action_window_id(),
                        Method::OwnerConfirmationRequest,
                        id(),
                        target.clone(),
                        &OwnerConfirmationRequestParams {
                            subject: ConfirmationSubject::PluginSetup(Box::new(fresh.clone())),
                        },
                    )
                    .await
                    .expect("renewed challenge"),
                );
                assert_ne!(
                    renewed.request.confirmation_id,
                    challenge.request.confirmation_id
                );
                let proof = kr_pairing::confirm::sign_confirmation(
                    &keys.authorisation,
                    &renewed.request,
                    ConfirmationChannel::OwnerDevicePresence,
                )
                .expect("signed");
                raw.mutate(
                    Method::OwnerConfirmationComplete,
                    id(),
                    target.clone(),
                    &OwnerConfirmationCompleteParams {
                        proof,
                        bootstrap_signer: Nullable::null(),
                    },
                )
                .await
                .expect("new answer");
                raw.mutate_naming_in(
                    grant,
                    raw.action_window_id(),
                    Method::PluginSetup,
                    fresh.action_id,
                    target,
                    &fresh,
                )
                .await
                .expect("fresh consent applies");
                for (action, state) in [
                    (params.action_id, ReceiptState::Refused),
                    (fresh.action_id, ReceiptState::Applied),
                ] {
                    assert_eq!(
                        host.controller()
                            .catalogue()
                            .action_read(&record.principal(), action)
                            .await
                            .expect("read")
                            .expect("receipt")
                            .receipt
                            .state,
                        state
                    );
                }
            }
            assert!(!marker.exists(), "{race}");
            drop(raw);
            host.stop().await;
        })
        .await
        .expect("bounded setup");
    }
}

#[cfg(unix)]
fn program_directory() -> kr_ipc::testing::PrivateTempDir {
    // The host checks every ancestor. The system temporary directory can be world-writable.
    kr_ipc::testing::PrivateTempDir::create_in(&std::env::home_dir().expect("home directory"))
}

#[cfg(unix)]
fn check_program_path(root: &std::path::Path, path: &std::path::Path) {
    kr_client::writers::check(
        path,
        root,
        kr_ipc::paths::current_uid(),
        cfg!(target_os = "macos").then_some(kr_client::writers::ADMIN_GROUP),
    )
    .expect("the executable and every ancestor must pass the host writer check");
}
