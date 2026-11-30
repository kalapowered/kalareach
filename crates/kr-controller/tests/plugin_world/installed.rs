//! A package installed from a repository of its own, before the daemon starts.
//!
//! The repository is enrolled by its owner, synchronised, and the package is installed and enabled
//! through the catalogue, so that the daemon which then starts finds the installation as a person's
//! daemon does, and its admissions carry the repository's generation. The package ships the
//! preparing component and declares one action that component prepares.

#![allow(
    dead_code,
    reason = "each suite that includes this harness uses the part of it that it needs"
)]

use std::path::Path;
use std::sync::Arc;

use kr_ipc::testing::TempHost;
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    CapabilityCeiling, Catalogue, Change, Enrolment, InstallationGrant, Owner, RepositoryId,
    RepositoryKind,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_protocol::ids::PluginId;

/// The catalogue's own builder of signed generations, for a package this harness writes.
#[allow(dead_code)]
#[path = "../../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

/// The generation of its repository that the installed package comes from, as the repository's
/// index says it.
pub const REPOSITORY_GENERATION: u64 = 7;

/// The version every signed role of the repository's metadata carries, which is neither the
/// repository's generation nor a revision the admissions are likely to be at.
pub const METADATA_VERSION: u64 = 11;

/// The name the repository is enrolled under.
pub const REPOSITORY: &str = "own-repository";

/// The publisher of the package: a vendor with a repository of its own, not the first party.
pub const PUBLISHER: &str = "example-vendor";

/// The plugin the installed package is.
pub fn plugin() -> PluginId {
    PluginId::new("example-vendor/example-preparing").expect("an identifier")
}

/// What was installed, and where its repository publishes it.
pub struct Published {
    /// The package's hash: the digest of its manifest, which the repository's index names.
    pub package_digest: kr_plugin_sdk::digest::PayloadDigest,
    /// The package's version.
    pub version: String,
    _published: tempfile::TempDir,
}

/// Writes the package: the example declarative package with `component` shipped in it, and the
/// cancellation that component prepares declared beside the example's own action.
fn write_package(into: &Path, component: &[u8]) {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/valid/example-declarative");
    std::fs::create_dir_all(into).expect("a package directory");
    std::fs::copy(
        example.join("presentation.json"),
        into.join("presentation.json"),
    )
    .expect("the presentation");
    let mut manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(example.join("plugin.json")).expect("the example manifest"),
    )
    .expect("a manifest");
    manifest["publisher_id"] = serde_json::json!(PUBLISHER);
    manifest["plugin_name"] = serde_json::json!("example-preparing");
    manifest["payloads"]
        .as_array_mut()
        .expect("the manifest lists its payloads")
        .push(serde_json::json!({
            "role": "component",
            "path": "component.wasm",
            "digest": kr_plugin_sdk::digest::PayloadDigest::of(component).to_string(),
            "size_bytes": component.len().to_string(),
        }));
    manifest["capabilities"]
        .as_array_mut()
        .expect("the manifest lists its capabilities")
        .push(serde_json::json!({
            "capability": "upstream.action",
            "reason": "Cancel the turn the agent is running",
        }));
    manifest["actions"]
        .as_array_mut()
        .expect("the manifest lists its actions")
        .push(serde_json::json!({
            "id": "turn.cancel",
            "label": "Cancel the turn",
            "effect": "upstream.cancel",
            "implementation": { "type": "component" },
            "parameters": { "parameters": [] },
            "description": "Cancel the turn the agent is running",
            "confirmation_required": false,
        }));
    std::fs::write(
        into.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("a manifest"),
    )
    .expect("the manifest");
    std::fs::write(into.join("component.wasm"), component).expect("the component");
}

fn directory_url(path: &Path) -> url::Url {
    url::Url::from_directory_path(std::fs::canonicalize(path).expect("an existing directory"))
        .expect("an absolute path")
}

/// Publishes the package as generation [`REPOSITORY_GENERATION`] of a repository of its own,
/// enrols that repository as its owner acting directly, synchronises it, and installs and enables
/// the package with the grant its action needs, on `tree`, before any daemon opens the catalogue.
pub async fn install_before_the_daemon(tree: &TempHost, component: &[u8]) -> Published {
    let published = tempfile::tempdir().expect("a directory on the internal disk");
    let package = published.path().join("package");
    write_package(&package, component);
    let generation = generations::Generation::build(
        published.path(),
        generations::GenerationSpec {
            generation: REPOSITORY_GENERATION,
            metadata_version: Some(METADATA_VERSION),
            package: Some(package),
            ..generations::GenerationSpec::default()
        },
    )
    .await;
    let environment = tree.environment();
    let directory = generation.directory();
    let mut catalogue = Catalogue::open(
        &environment.state_dir().join("catalogue"),
        Arc::new(RepositoryTransport::local_only(
            "this test reads its repository from disk",
        )),
    )
    .expect("an openable catalogue");
    let id = RepositoryId::new(REPOSITORY).expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Local,
                directory_url(&directory.join("metadata")),
                directory_url(&directory.join("targets")),
                std::fs::read(directory.join("root.json")).expect("a trust root"),
                kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue.sync(&id).await.expect("a generation");
    let version = kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version");
    let digest = catalogue
        .index(&id)
        .expect("activated")
        .find(&plugin(), &version)
        .expect("the package")
        .manifest_digest;
    // The grant goes beyond the repository's ceiling, which the owner confirms for this package.
    catalogue
        .install_with(
            &id,
            tree.environment_id(),
            &plugin(),
            &version,
            digest,
            InstallationGrant::with([PluginCapability::UpstreamAction]),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(tree.environment_id(), &plugin(), true)
        .await
        .expect("enabled");
    Published {
        package_digest: generation.manifest_digest(),
        version: "0.1.0".to_owned(),
        _published: published,
    }
}
