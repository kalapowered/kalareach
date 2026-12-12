//! A package that declares what its upstream accepts of a prompt's files, installed in an
//! environment before that environment's daemon starts.
//!
//! The package is the worker's own test package of the shape, published in a signed generation of
//! the catalogue's builder, enrolled, installed with every capability it asks for and enabled, so a
//! daemon started on the environment afterwards computes admissions that hold it. The package is
//! published for Linux and macOS, so a suite that includes this module runs on Unix hosts.

use std::path::{Path, PathBuf};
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

/// The package of the Codex-shaped shapes, which every case that installs one package names.
#[must_use]
pub fn plugin() -> PluginId {
    plugin_of(&fixture::Shape::codex_backend())
}

/// The package that `shape` writes.
#[must_use]
pub fn plugin_of(shape: &fixture::Shape) -> PluginId {
    PluginId::new(format!("kalareach/{}", shape.plugin_name)).expect("a plugin identifier")
}

/// Installs, grants and enables the package of `shape` in the environment of `temp`.
///
/// # Panics
///
/// Panics when the package cannot be published or installed.
pub async fn install(temp: &kr_ipc::testing::TempHost, shape: &fixture::Shape) -> Installed {
    install_in(temp, shape, "development", &generations::KeySet::generate()).await
}

/// Installs, grants and enables the packages of `first` and `second`, which name two packages, each
/// from a repository of its own. Both repositories are signed by one set of keys, as one
/// publisher's packages are, so the catalogue does not take the second for another root's.
///
/// # Panics
///
/// Panics when a package cannot be published or installed.
pub async fn install_both(
    temp: &kr_ipc::testing::TempHost,
    first: &fixture::Shape,
    second: &fixture::Shape,
) -> [Installed; 2] {
    let keys = generations::KeySet::generate();
    [
        install_in(temp, first, "development", &keys).await,
        install_in(temp, second, "beside", &keys).await,
    ]
}

async fn install_in(
    temp: &kr_ipc::testing::TempHost,
    shape: &fixture::Shape,
    repository: &str,
    keys: &generations::KeySet,
) -> Installed {
    let plugin = plugin_of(shape);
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
            keys: Some(keys.clone()),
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
    let id = RepositoryId::new(repository).expect("an identifier");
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
        .find(&plugin, &version)
        .expect("the package")
        .manifest_digest;
    catalogue
        .install_with(
            &id,
            environment_id,
            &plugin,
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
        .set_enabled(environment_id, &plugin, true)
        .await
        .expect("enabled");
    Installed {
        _generation_home: generation_home,
    }
}

/// The connector table of one package that a catalogue under `catalogue` holds an extracted copy
/// of, moved aside, so that a read of the package cannot find its table.
#[derive(Debug)]
pub struct Aside {
    moved: Vec<(PathBuf, PathBuf)>,
}

impl Aside {
    /// Puts every table back where it was.
    ///
    /// # Panics
    ///
    /// Panics when a table cannot be moved back.
    pub fn restore(self) {
        for (table, aside) in self.moved {
            std::fs::rename(&aside, &table).expect("the table is put back");
        }
    }
}

/// Every document of every index that a catalogue under `catalogue` holds, moved to a folder
/// beside it, so that no index can be read; `restore` puts each back.
///
/// # Panics
///
/// Panics when the catalogue holds no index document or one cannot be moved.
#[must_use]
pub fn put_indexes_aside(catalogue: &Path) -> Aside {
    let folder = catalogue.with_file_name("indexes-aside");
    std::fs::create_dir_all(&folder).expect("a folder for the documents");
    let mut moved = Vec::new();
    for repository in
        std::fs::read_dir(catalogue.join("repositories")).expect("the repositories directory")
    {
        let repository = repository.expect("a directory entry").path();
        let Ok(documents) = std::fs::read_dir(repository.join("index")) else {
            continue;
        };
        for document in documents {
            let path = document.expect("a directory entry").path();
            let aside = folder.join(format!("{}", moved.len()));
            std::fs::rename(&path, &aside).expect("the document is moved aside");
            moved.push((path, aside));
        }
    }
    assert!(!moved.is_empty(), "the catalogue holds an index");
    Aside { moved }
}

/// Moves aside the connector table of `plugin` that `catalogue` holds extracted next to its
/// manifest.
///
/// # Panics
///
/// Panics when the catalogue's directories cannot be read, when it holds no table of `plugin`, or
/// when a table cannot be moved.
#[must_use]
pub fn put_aside(catalogue: &Path, plugin: &PluginId) -> Aside {
    fn tables(directory: &Path, plugin: &PluginId, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("a readable directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                tables(&path, plugin, found);
            } else if path
                .file_name()
                .is_some_and(|name| name == "connector.json")
                && path
                    .parent()
                    .is_some_and(|package| package.join("plugin.json").is_file())
                && std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|table| table["plugin_id"] == plugin.to_string())
            {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    tables(catalogue, plugin, &mut found);
    assert!(
        !found.is_empty(),
        "the catalogue holds the table of {plugin}"
    );
    let moved = found
        .into_iter()
        .map(|table| {
            let aside = table.with_file_name("connector.json.aside");
            std::fs::rename(&table, &aside).expect("the table is moved aside");
            (table, aside)
        })
        .collect();
    Aside { moved }
}
