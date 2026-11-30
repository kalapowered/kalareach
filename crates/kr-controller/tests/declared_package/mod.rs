//! A package that declares what its upstream accepts of a prompt's files, installed in an
//! environment before that environment's daemon starts.
//!
//! The package is the worker's own test package of the shape, published in a signed generation of
//! the catalogue's builder, enrolled, installed with every capability it asks for and enabled, so a
//! daemon started on the environment afterwards computes admissions that hold it. The package is
//! published for Linux and macOS, so a suite that includes this module runs on Unix hosts.

use std::sync::Arc;

use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    CapabilityCeiling, Catalogue, Change, Enrolment, InstallationGrant, Owner, RepositoryId,
    RepositoryKind,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_protocol::ids::PluginId;
use kr_worker::broker::connectors::fixture;

/// The catalogue's own builder of signed generations.
#[allow(dead_code)]
#[path = "../../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

/// What keeps the installed package's generation on disk while a daemon reads it.
#[derive(Debug)]
pub struct Installed {
    _generation_home: tempfile::TempDir,
}

/// The package of every shape this module installs.
#[must_use]
pub fn plugin() -> PluginId {
    PluginId::new("kalareach/codex").expect("a plugin identifier")
}

/// Installs, grants and enables the package of `shape` in the environment of `temp`.
///
/// # Panics
///
/// Panics when the package cannot be published or installed.
pub async fn install(temp: &kr_ipc::testing::TempHost, shape: &fixture::Shape) -> Installed {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    environment.create().expect("the environment's directories");

    let written = temp.root().join("written");
    let source = fixture::package(&written, &temp.root().join("bin").join("kr-hook"), shape)
        .expect("the package is written");
    let generation_home = tempfile::tempdir().expect("a directory on the internal disk");
    let generation = generations::Generation::build(
        generation_home.path(),
        generations::GenerationSpec {
            package: Some(source.package_dir.clone()),
            ..generations::GenerationSpec::default()
        },
    )
    .await;

    let mut catalogue = Catalogue::open(
        &environment.state_dir().join("catalogue"),
        Arc::new(RepositoryTransport::local_only(
            "this test reads its repository from disk",
        )),
    )
    .expect("an openable catalogue");
    let id = RepositoryId::new("development").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Local,
                generations::directory_url(&generation.metadata_dir()),
                generations::directory_url(&generation.targets_dir()),
                generation.root_bytes(),
                kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue.sync(&id).await.expect("a generation");
    let version = kr_plugin_sdk::version::PackageVersion::parse("0.3.0").expect("a version");
    let digest = catalogue
        .index(&id)
        .expect("activated")
        .find(&plugin(), &version)
        .expect("the package")
        .manifest_digest;
    catalogue
        .install_with(
            &id,
            environment_id,
            &plugin(),
            &version,
            digest,
            InstallationGrant::with([
                PluginCapability::UpstreamAction,
                PluginCapability::ApprovalDecode,
                PluginCapability::ApprovalRespond,
                PluginCapability::CommandIntegrationLaunch,
            ]),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(environment_id, &plugin(), true)
        .await
        .expect("enabled");
    Installed {
        _generation_home: generation_home,
    }
}
