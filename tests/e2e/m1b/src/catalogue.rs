//! A plugin catalogue, enrolled the way the product enrols one.
//!
//! Adopting a repository's trust root is the owner's decision, so the device asks the host for a
//! challenge about that exact enrolment, answers it in its own ceremony, and sends the proof with
//! `catalogue.add` over its paired connection. The host then synchronises the generation and
//! installs from it, which is what `kr plugin repo sync` and `kr plugin install` ask of it.
//!
//! The trust root is never fetched from the place it is meant to verify. For the published release
//! it is the highest root the bundle ships, taken only when its digest is the one
//! `bundled-plugins.lock` pins, which is the root the bundled copy was verified against. For a
//! generation a leg serves from the internal disk it is the root of the committed development
//! generation fixture, taken only when its digest is the one this crate pins for that fixture.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use kr_plugin_catalogue::{CapabilityCeiling, Enrolment, RepositoryId, RepositoryKind};
use kr_protocol::catalogue as wire;
use kr_protocol::confirmation::CatalogueTrustPlan;
use kr_protocol::method::Method;
use kr_protocol::pairing::SensitiveAction;

use crate::device::Remote;

/// The package the lock bundles and the legs install.
pub const PLUGIN: &str = "kalareach/example-declarative";

/// The workspace this crate was built from.
#[must_use]
pub fn workspace() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// What `bundled-plugins.lock` pins about the bundled package and the root it was verified
/// against.
#[derive(Clone, Debug)]
pub struct BundledLock {
    /// The release the bundle carries.
    pub version: String,
    /// The manifest digest, which is the package's hash.
    pub manifest_digest: String,
    /// The digest of the trust root the bundle was verified against.
    pub root_digest: String,
}

impl BundledLock {
    /// Reads what the lock this repository commits pins for the package `plugin`.
    ///
    /// # Panics
    ///
    /// Panics when the lock is missing, unreadable or does not bundle `plugin`.
    #[must_use]
    pub fn read(plugin: &str) -> Self {
        let path = workspace().join("bundled-plugins.lock");
        let lock: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
        )
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let package = lock["packages"]
            .as_array()
            .and_then(|packages| {
                packages
                    .iter()
                    .find(|package| package["plugin_id"] == plugin)
            })
            .unwrap_or_else(|| panic!("the bundled lock carries {plugin}"));
        let text = |value: &serde_json::Value| {
            value
                .as_str()
                .unwrap_or_else(|| panic!("the bundled lock names {value}"))
                .to_owned()
        };
        Self {
            version: text(&package["version"]),
            manifest_digest: text(&package["manifest"]["digest"]),
            root_digest: text(&lock["trust_root"]["digest"]),
        }
    }
}

/// The committed development generation, a copy of what the plugin repository published.
#[must_use]
pub fn development_generation() -> PathBuf {
    workspace().join("fixtures/plugins/catalogue/development")
}

/// The digest of the root of the committed development generation fixture, which is core's own
/// copy of an earlier generation and not the bundle's.
pub const FIXTURE_ROOT_DIGEST: &str =
    "874233c78ea4a6db808b3967fe6b750c6419084edf2007d2c4fc2e5486d1ed8e";

/// The root the bundle ships, taken only when its digest is the one the lock pins, which is the
/// root a published release's metadata is verified against.
///
/// # Panics
///
/// Panics when the bundle's highest root is not the root the lock pins.
#[must_use]
pub fn bundled_root(lock: &BundledLock) -> Vec<u8> {
    let path = workspace().join("bundled-plugins/metadata/root.json");
    let root = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(&root).to_string();
    assert_eq!(
        digest, lock.root_digest,
        "the bundle's highest root is the root the bundled lock pins"
    );
    root
}

/// The root of the committed development generation, taken only when its digest is the one this
/// crate pins for that fixture.
///
/// # Panics
///
/// Panics when the committed root is not the root this crate pins.
#[must_use]
pub fn fixture_root() -> Vec<u8> {
    let path = development_generation().join("root.json");
    let root = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(&root).to_string();
    assert_eq!(
        digest, FIXTURE_ROOT_DIGEST,
        "the committed development root is the one this crate pins for the fixture"
    );
    root
}

/// The release of [`PLUGIN`] the committed development generation's own index carries, and its
/// package hash: what a leg that serves the fixture installs, read from the fixture and not from
/// the bundle's lock.
///
/// # Panics
///
/// Panics when the fixture's index does not name [`PLUGIN`].
#[must_use]
pub fn fixture_release() -> (String, String) {
    let path = development_generation().join("targets/index.json");
    let index: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let entry = index["entries"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["plugin_id"] == PLUGIN))
        .unwrap_or_else(|| panic!("the fixture's index names {PLUGIN}"));
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    (text(&entry["version"]), text(&entry["manifest_digest"]))
}

/// Enrols a repository on the host through `remote`, with the owner device's confirmation of that
/// exact enrolment: this identifier, its kind and locations, this root, its key identifiers, its
/// budgets, and no ceiling beyond the default.
///
/// # Errors
///
/// Returns the host's refusal of the challenge or of the enrolment.
pub async fn enrol(
    remote: &Remote,
    catalogue_id: &str,
    kind: wire::CatalogueKind,
    metadata_url: &str,
    targets_url: &str,
    root: &[u8],
) -> Result<wire::CatalogueAddResult, String> {
    let repository_kind = match kind {
        wire::CatalogueKind::Official => RepositoryKind::Official,
        wire::CatalogueKind::Vendor => RepositoryKind::Vendor,
        wire::CatalogueKind::Community => RepositoryKind::Community,
        wire::CatalogueKind::Local => RepositoryKind::Local,
        wire::CatalogueKind::Mirror => RepositoryKind::Mirror,
    };
    let root_key_ids = Enrolment::new(
        RepositoryId::new(catalogue_id).map_err(|error| error.to_string())?,
        repository_kind,
        url::Url::parse(metadata_url).map_err(|error| error.to_string())?,
        url::Url::parse(targets_url).map_err(|error| error.to_string())?,
        root.to_vec(),
        kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .map_err(|error| format!("the enrolment: {error}"))?
    .root_key_ids()
    .map_err(|error| format!("the root's key identifiers: {error}"))?
    .into_iter()
    .collect();
    let defaults = kr_plugin_sdk::limits::RepositoryBudgets::defaults();
    let mut params = wire::CatalogueAddParams {
        environment_id: remote.environment_id(),
        catalogue_id: catalogue_id.to_owned(),
        kind,
        metadata_url: metadata_url.to_owned(),
        targets_url: targets_url.to_owned(),
        root: base64::engine::general_purpose::STANDARD.encode(root),
        budgets: wire::CatalogueBudgets {
            metadata_bytes: defaults.metadata_bytes,
            metadata_entries: defaults.metadata_entries,
            retained_generations: defaults.retained_generations,
            retained_metadata_bytes: defaults.retained_metadata_bytes,
            payload_cache_bytes: defaults.payload_cache_bytes,
            full_offline_mirror: false,
        },
        ceiling: Vec::new(),
        owner_confirmation: kr_protocol::scalars::Nullable::null(),
    };
    let digest = CatalogueTrustPlan::of_request(
        &params,
        kr_plugin_sdk::digest::PayloadDigest::of(root).to_string(),
        root_key_ids,
    )
    .action_digest()
    .map_err(|error| format!("the enrolment's digest: {error}"))?;
    let proof = remote
        .confirm_described(SensitiveAction::TrustRepositoryRoot, digest)
        .await?;
    params.owner_confirmation = kr_protocol::scalars::Nullable::some(proof);
    remote
        .mutate_environment(Method::CatalogueAdd, &params)
        .await
        .map_err(|error| format!("catalogue.add: {error}"))
}

/// Copies a directory tree, for a generation served from the internal disk.
///
/// # Panics
///
/// Panics when anything cannot be read or written.
pub fn copy_tree(from: &Path, to: &Path) {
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

/// The `file:` address of a directory, as a local repository names its metadata and targets.
///
/// # Panics
///
/// Panics when the directory does not exist.
#[must_use]
pub fn directory_url(path: &Path) -> String {
    let absolute = std::fs::canonicalize(path).expect("an existing directory");
    url::Url::from_directory_path(absolute)
        .expect("an absolute path")
        .to_string()
}
