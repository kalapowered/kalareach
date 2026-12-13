//! Seeding the catalogue from the generation compiled into the host.
//!
//! A fresh installation has no repository and may have no network, and it still has to match,
//! present and activate the adapters' packages. So the host carries a signed catalogue generation:
//! the metadata that verifies it, its index and the packages of the adapters. The seed enrols the
//! official repository against the highest root that generation ships, activates the generation
//! through the ordinary update client over an in-memory transport, and installs each bundled
//! package once, enabled and with an empty grant, so that admission has something to admit.
//!
//! What the seed never does: grant anything (every capability past the default ceiling stays the
//! owner's decision, shown the publisher's own words when the owner makes it); replace an
//! installation that is already there; undo an owner's removal, uninstall or disable; touch an
//! enrolment it did not make; or trust a root this build does not name. A release build without
//! the feature `tester-trust` names no root until the production root exists, so it refuses every
//! bundle and reports why; with the feature it names the tester root and seeds the tester bundle.
//! A build with debug assertions also names the development lineage's root keys, which anybody can
//! sign with.

use std::collections::BTreeMap;
use std::sync::Arc;

use kr_plugin_sdk::bundle::{BundleLock, BundledFile, BundledPackage};
use kr_plugin_sdk::catalogue::CatalogueIndex;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::limits::RepositoryBudgets;
use kr_protocol::ids::{EnvironmentId, RepositoryGeneration};
use tough::schema::{RoleType, Root, Signed};

use crate::authority::{Authority, Effect, committed};
use crate::ceiling::InstallationGrant;
use crate::db::{Changes, Enrolled, Records};
use crate::error::{CatalogueError, CatalogueResult};
use crate::install::Installation;
use crate::repository::{CapabilityCeiling, Enrolment, EnrolmentKey, RepositoryId, RepositoryKind};
use crate::tester::TesterSet;
use crate::trust::Met;
use crate::{Catalogue, Change, Transition, Via, committing, extract};

/// What the host calls the repository the seed enrols.
pub const OFFICIAL: &str = "official";

/// The prefix of the record that names the enrolment the seed made.
pub const SEEDED: &str = "seeded:";

/// The prefix of the record that keeps the tester origin of an enrolment the seed took off a root
/// this build does not trust. The enrolment and the record that the seed made it are gone; this one
/// stays for as long as an installation or a retired release of that key exists, so that none of
/// them reads as the owner's.
pub const LEFT_TESTER: &str = "tester_left:";

/// A departed tester key cannot confer authority, whatever removed its enrolment.
pub(crate) const TESTER_ORIGIN: &str = "tester_origin:";

/// The prefix of the record that says the owner removed the enrolment the seed made.
pub const REMOVED: &str = "removed:";

/// The prefix of the record that says the seed found the owner's own enrolment of this root.
pub const DECLINED: &str = "declined:";

/// The prefix of the seed's package decisions and the owner's removals.
pub const SEED_INSTALLED: &str = "seed_installed:";

pub(crate) fn scoped_decision(environment_id: EnvironmentId, plugin_id: &PluginId) -> String {
    format!("{SEED_INSTALLED}{environment_id}:{plugin_id}")
}

/// The prefix of the record that says where the seeded generation came from.
pub const PROVENANCE: &str = "seed_provenance:";

/// What a root's keys have to be for a build to trust it without the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permitted {
    /// Every key is one the production set names, and the root meets the production threshold.
    Production,
    /// Every key is one of the development lineage's, and this build admits those.
    Development,
    /// Every key is one of the tester set's, which only a build with the feature knows, and the
    /// root meets the tester threshold.
    Tester,
}

/// Why a build does not trust a root.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The root declares no key for its own role.
    #[error("the root declares no key for the root role")]
    NoKeys,
    /// A release trusts no bundled root yet.
    #[error(
        "this build trusts no bundled root: the production root keys are not yet committed, and a \
         release does not trust the development lineage"
    )]
    NoProductionRoot,
    /// A key is in no set this build names.
    #[error("the root names the key {0}, which this build does not trust")]
    UnknownKey(String),
    /// Every key is trusted, and not by one set: the root has a production key and a development
    /// one.
    #[error("the root names production keys and development keys together")]
    Mixed,
    /// The root is the production root's keys with fewer signatures than the production root needs.
    #[error("the root requires {have} root signature(s) and a production root requires {need}")]
    BelowThreshold {
        /// The threshold the root carries.
        have: u64,
        /// The threshold a production root has to carry.
        need: u64,
    },
}

/// Decides whether a build trusts a root, from the key identifiers of its root role alone.
///
/// Nothing a root says about itself is read: a marker in signed data would be a claim by whoever
/// signed it. A root is trusted as a production root only when the production set is not empty,
/// every key is in it and the root meets its threshold; and as a development root only where
/// `development` is `Some` (a build with debug assertions) and every key is in it; and as a tester
/// root only when `tester` is not empty, every key is in it and the root meets `tester_threshold`.
/// A root with one key of each, with no key, or with a key of neither is refused.
///
/// # Errors
///
/// Returns why the root is not trusted.
pub fn permitted(
    root_key_ids: &[&str],
    threshold: u64,
    production: &[&str],
    production_threshold: u64,
    development: Option<&[&str]>,
    tester: &[&str],
    tester_threshold: u64,
) -> Result<Permitted, Refusal> {
    if root_key_ids.is_empty() {
        return Err(Refusal::NoKeys);
    }
    if !production.is_empty() && root_key_ids.iter().all(|key| production.contains(key)) {
        return if threshold >= production_threshold {
            Ok(Permitted::Production)
        } else {
            Err(Refusal::BelowThreshold {
                have: threshold,
                need: production_threshold,
            })
        };
    }
    if !tester.is_empty() && root_key_ids.iter().all(|key| tester.contains(key)) {
        return if threshold >= tester_threshold {
            Ok(Permitted::Tester)
        } else {
            Err(Refusal::BelowThreshold {
                have: threshold,
                need: tester_threshold,
            })
        };
    }
    if let Some(development) = development
        && root_key_ids.iter().all(|key| development.contains(key))
    {
        return Ok(Permitted::Development);
    }
    if production.is_empty() && development.is_none() && tester.is_empty() {
        return Err(Refusal::NoProductionRoot);
    }
    match root_key_ids.iter().find(|key| {
        !production.contains(key)
            && !tester.contains(key)
            && !development.is_some_and(|keys| keys.contains(key))
    }) {
        Some(unknown) => Err(Refusal::UnknownKey((*unknown).to_owned())),
        None => Err(Refusal::Mixed),
    }
}

/// What a build trusts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedTrust {
    production: Vec<String>,
    production_threshold: u64,
    development: Option<Vec<String>>,
    tester: Option<TesterSet>,
}

impl SeedTrust {
    /// The trust this build commits: the production keys, the development lineage's where this
    /// build has debug assertions, and the tester set where this build has the feature.
    #[must_use]
    pub fn compiled() -> Self {
        Self {
            tester: crate::tester::compiled(),
            production: crate::seed_trust::PRODUCTION_ROOT_KEYS
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            production_threshold: crate::seed_trust::PRODUCTION_ROOT_THRESHOLD,
            development: cfg!(debug_assertions).then(|| {
                crate::seed_trust::DEVELOPMENT_ROOT_KEYS
                    .iter()
                    .map(|key| (*key).to_owned())
                    .collect()
            }),
        }
    }

    /// A trust a test names: production keys, their threshold and the development keys.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn named(
        production: Vec<String>,
        production_threshold: u64,
        development: Option<Vec<String>>,
    ) -> Self {
        Self {
            production,
            production_threshold,
            development,
            tester: None,
        }
    }

    /// This trust with the tester set a test names.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_tester(mut self, tester: TesterSet) -> Self {
        self.tester = Some(tester);
        self
    }

    /// The tester set this build knows, where it knows one.
    #[must_use]
    pub const fn tester(&self) -> Option<&TesterSet> {
        self.tester.as_ref()
    }

    /// The trust of a test that admits the development set, naming the key identifiers of
    /// `root`'s own role.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::Untrusted`] when the root cannot be read.
    #[cfg(any(test, feature = "testing"))]
    pub fn trusting_root_of(root: &[u8]) -> CatalogueResult<Self> {
        let (keys, _) = root_role(root, Met::Bundle)?;
        Ok(Self::named(Vec::new(), 1, Some(keys)))
    }

    /// Whether this trust names a signing root at all: a production, tester or development key.
    /// The bundle still has to pass the root and package checks.
    #[must_use]
    pub fn names_a_root(&self) -> bool {
        !self.production.is_empty()
            || self.tester().is_some_and(|set| !set.keys().is_empty())
            || self
                .development
                .as_ref()
                .is_some_and(|keys| !keys.is_empty())
    }

    /// Decides whether this trust names the root, from its own bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::Untrusted`] when the root cannot be read or is not trusted.
    pub fn permit(&self, root: &[u8]) -> CatalogueResult<Permitted> {
        self.permit_met(root, Met::Bundle)
    }

    /// [`Self::permit`], for a root met where `met` says, which decides what a refusal tells a
    /// person to do.
    pub(crate) fn permit_met(&self, root: &[u8], met: Met) -> CatalogueResult<Permitted> {
        let (keys, threshold) = root_role(root, met)?;
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let production: Vec<&str> = self.production.iter().map(String::as_str).collect();
        let development: Option<Vec<&str>> = self
            .development
            .as_ref()
            .map(|keys| keys.iter().map(String::as_str).collect());
        let tester: Vec<&str> = self
            .tester
            .iter()
            .flat_map(|set| set.keys().iter().map(String::as_str))
            .collect();
        permitted(
            &keys,
            threshold,
            &production,
            self.production_threshold,
            development.as_deref(),
            &tester,
            self.tester.as_ref().map_or(1, TesterSet::threshold),
        )
        .map_err(|refusal| CatalogueError::Untrusted {
            detail: refusal.to_string(),
        })
    }
}

/// The key identifiers of a root's own role and the signatures it needs, as the client reads them.
pub(crate) fn root_role(root: &[u8], met: Met) -> CatalogueResult<(Vec<String>, u64)> {
    let signed: Signed<Root> =
        serde_json::from_slice(root).map_err(|source| CatalogueError::Untrusted {
            detail: format!("a bundled root could not be read: {source}"),
        })?;
    crate::trust::check_role_keys(&signed.signed, met)?;
    let role =
        signed
            .signed
            .roles
            .get(&RoleType::Root)
            .ok_or_else(|| CatalogueError::Untrusted {
                detail: Refusal::NoKeys.to_string(),
            })?;
    let mut keys: Vec<String> = role.keyids.iter().map(|key| hex_of(key.as_ref())).collect();
    keys.sort();
    Ok((keys, role.threshold.get()))
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The generation compiled into the host, with what it needs to be verified and served.
#[derive(Clone, Debug)]
pub struct SeedBundle {
    lock: BundleLock,
    files: Arc<BTreeMap<String, Vec<u8>>>,
    by_digest: Arc<BTreeMap<PayloadDigest, String>>,
    trust: SeedTrust,
    roots: BTreeMap<u64, String>,
    /// The digest of the index's canonical rendering, which is what a store names a generation's
    /// index by.
    index_digest: PayloadDigest,
}

impl SeedBundle {
    /// The bundle compiled into this build: the tester bundle in a build with the feature
    /// `tester-trust`, which is the only bundle that build compiles, and the development bundle in
    /// every other. This is the one place that chooses.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::Integrity`] when what is compiled in is not what its lock names,
    /// which a build made from this repository's own bundle never is.
    pub fn embedded() -> CatalogueResult<Self> {
        #[cfg(not(feature = "tester-trust"))]
        let (lock, compiled) = (crate::bundled_files::LOCK, crate::bundled_files::FILES);
        #[cfg(feature = "tester-trust")]
        let (lock, compiled) = (
            crate::bundled_files_tester::LOCK,
            crate::bundled_files_tester::FILES,
        );
        let files = compiled
            .iter()
            .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
            .collect();
        Self::assemble(lock, files, SeedTrust::compiled())
    }

    /// Keeps the tester mark in a tester build. Otherwise admits the fixture's development root.
    ///
    /// # Errors
    ///
    /// Returns an error if the compiled bundle or its root cannot be read.
    #[cfg(feature = "testing")]
    pub fn format_fixture() -> CatalogueResult<Self> {
        let mut bundle = Self::embedded()?;
        if bundle.trust.tester().is_none() {
            bundle.trust = SeedTrust::trusting_root_of(bundle.highest_root())?;
        }
        Ok(bundle)
    }

    /// A bundle made of files a test supplies, trusting what the test names.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::embedded`] returns for the files given.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_files(
        lock: &[u8],
        files: BTreeMap<String, Vec<u8>>,
        trust: SeedTrust,
    ) -> CatalogueResult<Self> {
        Self::assemble(lock, files, trust)
    }

    /// A bundle made of a generation published in a directory (`metadata/` and `targets/`), with a
    /// lock written for every package its index lists whose files are there, trusting `trust`.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::embedded`] returns for the files found.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_directory(directory: &std::path::Path, trust: SeedTrust) -> CatalogueResult<Self> {
        let unreadable = |error: std::io::Error| CatalogueError::StorageUnavailable {
            detail: format!("{} cannot be read: {error}", directory.display()),
        };
        let mut files = BTreeMap::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).map_err(unreadable)? {
                let path = entry.map_err(unreadable)?.path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                let relative = path
                    .strip_prefix(directory)
                    .map_or_else(|_| path.clone(), std::path::Path::to_path_buf)
                    .to_string_lossy()
                    .replace('\\', "/");
                if relative.starts_with("metadata/") || relative.starts_with("targets/") {
                    files.insert(relative, std::fs::read(&path).map_err(unreadable)?);
                }
            }
        }
        let integrity = |detail: String| CatalogueError::Integrity { detail };
        let index: CatalogueIndex = serde_json::from_slice(
            files
                .get("targets/index.json")
                .ok_or_else(|| integrity("the directory carries no index".to_owned()))?,
        )
        .map_err(|source| integrity(format!("its index cannot be read: {source}")))?;
        let highest = files
            .keys()
            .filter_map(|path| {
                path.strip_prefix("metadata/")?
                    .strip_suffix(".root.json")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .ok_or_else(|| integrity("the directory ships no numbered root".to_owned()))?;
        let root_bytes = files[&format!("metadata/{highest}.root.json")].clone();
        let root: serde_json::Value = serde_json::from_slice(&root_bytes)
            .map_err(|source| integrity(format!("its root cannot be read: {source}")))?;
        let describe = |path: &str| {
            let bytes = &files[path];
            serde_json::json!({
                "path": path,
                "digest": PayloadDigest::of(bytes).to_string(),
                "size_bytes": bytes.len().to_string(),
            })
        };
        let mut metadata: Vec<serde_json::Value> = files
            .keys()
            .filter(|path| path.starts_with("metadata/") || path.as_str() == "targets/index.json")
            .map(|path| describe(path))
            .collect();
        metadata.sort_by_key(|entry| entry["path"].as_str().map(str::to_owned));
        let mut packages = Vec::new();
        let mut kept: Vec<String> = Vec::new();
        for entry in &index.entries {
            let prefix = format!(
                "targets/packages/{}/{}/{}",
                entry.publisher_id, entry.plugin_name, entry.version
            );
            let names: Vec<String> = std::iter::once("plugin.json".to_owned())
                .chain(
                    entry
                        .payloads
                        .iter()
                        .map(|payload| payload.path.to_string()),
                )
                .collect();
            if names
                .iter()
                .any(|name| !files.contains_key(&format!("{prefix}/{name}")))
            {
                continue;
            }
            kept.extend(names.iter().map(|name| format!("{prefix}/{name}")));
            let payloads: Vec<serde_json::Value> = entry
                .payloads
                .iter()
                .map(|payload| {
                    serde_json::json!({
                        "role": serde_json::to_value(payload.role).unwrap_or_default(),
                        "path": payload.path.as_str(),
                        "digest": payload.digest.to_string(),
                        "size_bytes": payload.size_bytes.get().to_string(),
                    })
                })
                .collect();
            packages.push(serde_json::json!({
                "directory": prefix,
                "plugin_id": entry.plugin_id.to_string(),
                "publisher_id": entry.publisher_id.to_string(),
                "plugin_name": entry.plugin_name.to_string(),
                "version": entry.version.to_string(),
                "sdk_range": entry.sdk_range.to_string(),
                "wit_range": entry.wit_range.to_string(),
                "manifest": {
                    "path": "plugin.json",
                    "digest": entry.manifest_digest.to_string(),
                    "size_bytes": entry.manifest_size_bytes.get().to_string(),
                },
                "payloads": payloads,
                "total_size_bytes": entry.total_size_bytes.get().to_string(),
            }));
        }
        files.retain(|path, _| {
            path.starts_with("metadata/")
                || path == "targets/index.json"
                || kept.iter().any(|name| name == path)
        });
        let lock = serde_json::json!({
            "lock_version": 2,
            "source": {
                "repository": "https://example.invalid/plugins",
                "commit": "0123456789abcdef0123456789abcdef01234567",
                "generation_path": "snapshots/test",
                "tree_url": "https://example.invalid/tree",
                "generation": index.generation.get().to_string(),
                "produced_at": index.produced_at.get().to_string(),
            },
            "trust_root": {
                "digest": PayloadDigest::of(&root_bytes).to_string(),
                "version": highest,
                "expires": root["signed"]["expires"],
                "key_ids": root["signed"]["roles"]["root"]["keyids"],
            },
            "metadata": metadata,
            "packages": packages,
        });
        Self::assemble(lock.to_string().as_bytes(), files, trust)
    }

    fn assemble(
        lock_bytes: &[u8],
        files: BTreeMap<String, Vec<u8>>,
        trust: SeedTrust,
    ) -> CatalogueResult<Self> {
        let integrity = |detail: String| CatalogueError::Integrity { detail };
        let lock = BundleLock::from_slice(lock_bytes, "the bundled lock")
            .map_err(|error| integrity(error.to_string()))?;

        // Every file the lock names is there with the digest and length it names, and nothing is
        // there that it does not.
        let mut declared: BTreeMap<String, (PayloadDigest, u64)> = BTreeMap::new();
        for entry in &lock.metadata {
            declared.insert(entry.path.clone(), (entry.digest, entry.size_bytes.get()));
        }
        for package in &lock.packages {
            for file in package_files(package) {
                declared.insert(
                    format!("{}/{}", package.directory, file.path),
                    (file.digest, file.size_bytes.get()),
                );
            }
        }
        for (path, (digest, size)) in &declared {
            let bytes = files
                .get(path)
                .ok_or_else(|| integrity(format!("the bundle does not carry {path}")))?;
            if bytes.len() as u64 != *size || PayloadDigest::of(bytes) != *digest {
                return Err(integrity(format!(
                    "{path} is not what the bundled lock names"
                )));
            }
        }
        if let Some(extra) = files.keys().find(|path| !declared.contains_key(*path)) {
            return Err(integrity(format!(
                "the bundle carries {extra}, which its lock does not name"
            )));
        }

        // The roots run from 1 to the highest, which is the one the lock names and the one
        // `root.json` is.
        let mut roots = BTreeMap::new();
        for path in files.keys() {
            if let Some(version) = path
                .strip_prefix("metadata/")
                .and_then(|name| name.strip_suffix(".root.json"))
                .and_then(|number| number.parse::<u64>().ok())
            {
                roots.insert(version, path.clone());
            }
        }
        let highest = roots.keys().next_back().copied().unwrap_or(0);
        if highest == 0 || (1..=highest).any(|version| !roots.contains_key(&version)) {
            return Err(integrity(
                "the bundled roots do not run from version 1 without a gap".to_owned(),
            ));
        }
        let top = &files[&roots[&highest]];
        if files.get("metadata/root.json") != Some(top) {
            return Err(integrity(
                "metadata/root.json is not the highest numbered root".to_owned(),
            ));
        }
        if u64::from(lock.trust_root.version) != highest
            || lock.trust_root.digest != PayloadDigest::of(top)
        {
            return Err(integrity(
                "the lock does not name the highest root the bundle ships".to_owned(),
            ));
        }

        // A package's manifest is the document its payloads' names come from, so the lock and the
        // manifest have to say the same about it.
        for package in &lock.packages {
            let path = format!("{}/{}", package.directory, package.manifest.path);
            let manifest: kr_plugin_sdk::plugin::PluginManifest =
                serde_json::from_slice(&files[&path])
                    .map_err(|source| integrity(format!("{path} is not a manifest: {source}")))?;
            let disagreements = package.disagreements(&manifest);
            if !disagreements.is_empty() {
                return Err(integrity(format!(
                    "the lock and the manifest of {} disagree: {}",
                    package.plugin_id,
                    disagreements.join("; ")
                )));
            }
        }

        // The index is held to the default metadata budget, and carries each package at the
        // digest the lock names.
        let index_bytes = files
            .get("targets/index.json")
            .ok_or_else(|| integrity("the bundle carries no index".to_owned()))?;
        let budgets = RepositoryBudgets::defaults();
        if index_bytes.len() as u64 > budgets.metadata_bytes.get() {
            return Err(integrity(
                "the bundled index is over the default metadata budget".to_owned(),
            ));
        }
        let index: CatalogueIndex = serde_json::from_slice(index_bytes)
            .map_err(|source| integrity(format!("the bundled index cannot be read: {source}")))?;
        if index.entries.len() as u64 > budgets.metadata_entries.get() {
            return Err(integrity(
                "the bundled index is over the default entry budget".to_owned(),
            ));
        }
        // The generation the lock names is the one the seed compares with what a store holds, so
        // it has to be the index's own.
        if index.generation != lock.source.generation
            || index.produced_at != lock.source.produced_at
        {
            return Err(integrity(format!(
                "the bundled index is generation {} built at {}, and the lock names generation {} \
                 built at {}",
                index.generation,
                index.produced_at.get(),
                lock.source.generation,
                lock.source.produced_at.get()
            )));
        }
        for package in &lock.packages {
            let entry = index.find(&package.plugin_id, &package.version);
            if entry.is_none_or(|entry| entry.manifest_digest != package.manifest.digest) {
                return Err(integrity(format!(
                    "the bundled index does not carry {} {} at the digest the lock names",
                    package.plugin_id, package.version
                )));
            }
        }

        let index_digest = PayloadDigest::of(
            index
                .canonical_json()
                .map_err(|source| {
                    integrity(format!("the bundled index cannot be rendered: {source}"))
                })?
                .as_bytes(),
        );

        let mut by_digest = BTreeMap::new();
        for (path, bytes) in &files {
            by_digest
                .entry(PayloadDigest::of(bytes))
                .or_insert_with(|| path.clone());
        }
        Ok(Self {
            lock,
            files: Arc::new(files),
            by_digest: Arc::new(by_digest),
            trust,
            roots,
            index_digest,
        })
    }

    /// The generation the bundle carries.
    #[must_use]
    pub fn generation(&self) -> RepositoryGeneration {
        self.lock.source.generation
    }

    /// The digest of the bundled index's canonical rendering, the one a store that activated this
    /// generation records for it.
    #[must_use]
    pub const fn index_digest(&self) -> PayloadDigest {
        self.index_digest
    }

    /// The highest root the bundle ships, which a new enrolment adopts.
    #[must_use]
    pub fn highest_root(&self) -> &[u8] {
        let highest = self.roots.keys().next_back().copied().unwrap_or_default();
        &self.files[&self.roots[&highest]]
    }

    /// Every root the bundle ships, by version.
    pub fn roots(&self) -> impl Iterator<Item = (u64, &[u8])> {
        self.roots
            .iter()
            .map(|(version, path)| (*version, self.files[path].as_slice()))
    }

    /// The packages the bundle carries, in the order its lock gives.
    #[must_use]
    pub fn packages(&self) -> &[BundledPackage] {
        &self.lock.packages
    }

    /// What the bundle says about where it came from.
    #[must_use]
    pub fn lock(&self) -> &BundleLock {
        &self.lock
    }

    /// The files of the bundle, by path, shared with the transport that serves them.
    pub(crate) fn shared_files(&self) -> Arc<BTreeMap<String, Vec<u8>>> {
        Arc::clone(&self.files)
    }

    /// The bytes of one file of the bundle, by its path relative to the bundle directory.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    /// The bytes that hash to `digest`, when they are one file of the bundle and have exactly
    /// `length`.
    #[must_use]
    pub fn payload(&self, digest: PayloadDigest, length: u64) -> Option<&[u8]> {
        let bytes = self.files.get(self.by_digest.get(&digest)?)?;
        (bytes.len() as u64 == length && PayloadDigest::of(bytes) == digest)
            .then_some(bytes.as_slice())
    }

    /// What this bundle's build trusts.
    #[must_use]
    pub const fn trust(&self) -> &SeedTrust {
        &self.trust
    }

    /// The earliest time one of the bundled metadata documents expires, as each states it: the
    /// highest root, the timestamp, the snapshot and the targets. The update client waives the
    /// root's expiry along with the others for the bundled generation, so this reports it too.
    #[must_use]
    pub fn earliest_expiry(&self) -> Option<jiff::Timestamp> {
        [
            "root.json",
            "timestamp.json",
            "snapshot.json",
            "targets.json",
        ]
        .into_iter()
        .filter_map(|name| {
            let bytes = self.files.get(&format!("metadata/{name}"))?;
            let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
            document["signed"]["expires"].as_str()?.parse().ok()
        })
        .min()
    }
}

/// A package's manifest and payloads as one list.
fn package_files(package: &BundledPackage) -> Vec<BundledFile> {
    package.files()
}

/// A point in a seeding a test stops it at, as an interruption would.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedPoint {
    /// After the initial checks and before taking the enrolment write lock.
    BeforeEnrolment,
    /// After the enrolment commits and before the generation is activated.
    AfterEnrolment,
    /// After the generation is activated and before any package is installed.
    AfterActivation,
    /// After writing the installation but before committing it.
    BeforeInstallCommit,
    /// After a tester enrolment of a root this build does not trust is disabled, before it is
    /// removed.
    AfterTesterRootDisabled,
    /// After that enrolment is removed, before the new bundle is seeded.
    AfterTesterRootRemoved,
}

/// Run one other writer at a seed boundary on the calling thread.
#[cfg(feature = "testing")]
pub mod interleave {
    use super::SeedPoint;
    use std::cell::RefCell;

    type Step = (SeedPoint, Box<dyn FnOnce()>);

    thread_local! {
        static NEXT: RefCell<Option<Step>> = const { RefCell::new(None) };
    }

    /// Arrange for the next seed on this thread to call `then` once at `point`.
    pub fn once(point: SeedPoint, then: impl FnOnce() + 'static) {
        NEXT.with(|next| *next.borrow_mut() = Some((point, Box::new(then))));
    }

    pub(super) fn reached(point: SeedPoint) {
        if let Some((_, then)) = NEXT.with(|next| next.borrow_mut().take_if(|(at, _)| *at == point))
        {
            then();
        }
    }
}

/// What one seeding did, for the daemon to report.
#[derive(Clone, Debug, Default)]
pub struct SeedOutcome {
    /// Whether this run enrolled the repository.
    pub enrolled: bool,
    /// The generation this run activated, where it did.
    pub activated: Option<RepositoryGeneration>,
    /// The packages this run installed.
    pub installed: Vec<PluginId>,
    /// The packages this run left as they were, because an installation was already there.
    pub left: Vec<PluginId>,
    /// The packages this run could not install, and why; nothing is recorded for them, so the
    /// next start tries them again.
    pub skipped: Vec<(PluginId, String)>,
    /// Why the seed did less than a full run for a reason the host should report: a bundle this
    /// build does not trust, a seeded repository it will not move, or a bundle that carries another
    /// index under a generation number the store already holds.
    pub notes: Vec<String>,
    /// What the owner's own choices left alone: a pin that holds back a newer bundle, a removed
    /// seeded repository, a repository of the owner's that holds the bundled root. These are
    /// supported choices and no warning.
    pub choices: Vec<String>,
    /// The time the bundled metadata expired, where it had.
    pub expired: Option<String>,
    /// What stopped the run, where something did.
    pub failure: Option<CatalogueError>,
    /// Whether the run committed anything to the catalogue's records.
    pub committed: bool,
}

impl SeedOutcome {
    /// One line for a log or a diagnostic.
    #[must_use]
    pub fn report(&self) -> String {
        let mut parts = Vec::new();
        if self.enrolled {
            parts.push("enrolled the official repository".to_owned());
        }
        if let Some(generation) = self.activated {
            parts.push(format!("activated generation {generation}"));
        }
        if !self.installed.is_empty() {
            parts.push(format!("installed {} package(s)", self.installed.len()));
        }
        if !self.left.is_empty() {
            parts.push(format!(
                "left {} installation(s) as they were",
                self.left.len()
            ));
        }
        for (plugin, reason) in &self.skipped {
            parts.push(format!("did not install {plugin}: {reason}"));
        }
        parts.extend(self.notes.iter().cloned());
        parts.extend(self.choices.iter().cloned());
        if let Some(expired) = &self.expired {
            parts.push(format!("the bundled metadata expired at {expired}"));
        }
        if let Some(failure) = &self.failure {
            parts.push(format!("stopped: {failure}"));
        }
        if parts.is_empty() {
            "nothing to seed".to_owned()
        } else {
            parts.join("; ")
        }
    }
}

/// The authority a seed runs under: its own, with no admission window to lapse and no owner's
/// confirmation, so nothing it commits can be one the owner confirmed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SeedAuthority;

impl Authority for SeedAuthority {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        _effect: &crate::authority::Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        commit()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

/// What seeding one package came to.
enum Seeded {
    /// Installed, enabled, with an empty grant.
    Installed,
    /// An installation was there, and is as it was.
    Left,
    /// Already settled by an earlier run.
    Settled,
    /// The controller recovered the owner's decision from the removal receipt.
    Recovered,
    /// Not installed this run, for a reason that may pass.
    Skipped(String),
}

/// Where the generation a bundle activates came from: the repository, commit and generation the
/// copy was made from, and the root it was verified against.
pub(crate) fn provenance_of(bundle: &SeedBundle) -> String {
    let source = &bundle.lock().source;
    serde_json::json!({
        "repository": source.repository,
        "commit": source.commit,
        "generation": source.generation.get(),
        "root": bundle.lock().trust_root.digest.to_string(),
    })
    .to_string()
}

/// The digest that names a root's key set, which a decline is recorded under.
fn key_set_digest(keys: &[String]) -> String {
    PayloadDigest::of(keys.join(",").as_bytes()).to_string()
}

// A removal still occupies its key if the mark or value is damaged. A root
// replacement writes tester_left instead and can enrol its successor.
fn previous_choice(records: &Records<'_>, declined: &str) -> CatalogueResult<Option<&'static str>> {
    if !records.removed_seed_keys()?.is_empty() {
        return Ok(Some("a removal record prevents automatic enrolment"));
    }
    // Only a recorded rotation permits a successor. A lone origin cannot
    // distinguish an interrupted rotation from a damaged owner removal.
    for (prefix, paired) in [(TESTER_ORIGIN, LEFT_TESTER), (LEFT_TESTER, TESTER_ORIGIN)] {
        for name in records.setting_names(prefix)? {
            let key = &name[prefix.len()..];
            if records.setting(&name)?.as_deref() != Some("1")
                || records.setting(&format!("{paired}{key}"))?.as_deref() != Some("1")
            {
                return Ok(Some("the previous tester origin is unresolved"));
            }
        }
    }
    if !records.setting_names(PROVENANCE)?.is_empty() {
        return Ok(Some("an earlier bundle already activated a repository"));
    }
    if records.has_setting(declined)? {
        return Ok(Some("the seed previously declined this root"));
    }
    Ok(None)
}

/// Says why this root is the owner's, where an enrolment of theirs holds it.
fn owners_enrolment(
    records: &Records<'_>,
    bundled: &[Vec<String>],
) -> CatalogueResult<Option<String>> {
    for enrolled in records.enrolments()? {
        let held = enrolled.enrolment;
        if let Ok(keys) = held.root_key_ids().map(|mut keys| {
            keys.sort();
            keys
        }) && bundled.contains(&keys)
        {
            return Ok(Some(format!(
                "{} already trusts a root of the bundled lineage",
                held.id
            )));
        }
        if held.id.as_str() == OFFICIAL {
            return Ok(Some(format!(
                "a repository named {OFFICIAL} is already enrolled with other keys"
            )));
        }
    }
    Ok(None)
}

// A mark can move to another key. It cannot by itself authorise a seed
// to edit an owner's repository, even one with the official name.
pub(crate) fn consistent_seed(records: &Records<'_>, enrolled: &Enrolled) -> CatalogueResult<bool> {
    let key = &enrolled.key;
    let repository = &enrolled.enrolment;
    let provenance = format!("{PROVENANCE}{key}");
    if repository.id.as_str() != OFFICIAL
        || !records.setting_names(REMOVED)?.is_empty()
        || records.tester_departed(key)?
        || records
            .setting_names(PROVENANCE)?
            .iter()
            .any(|name| name != &provenance)
    {
        return Ok(false);
    }
    let marks = records.settings_with_prefix(SEEDED)?;
    let [(name, value)] = marks.as_slice() else {
        return Ok(false);
    };
    if name != &format!("{SEEDED}{key}") {
        return Ok(false);
    }
    match value.as_str() {
        crate::tester::MARK => {
            // A tester root cannot sync independently of its bundle. The
            // generation and its provenance therefore change together.
            let original = records.tester_lineage()?.as_ref() == Some(key);
            let as_enrolled = repository.kind == RepositoryKind::Official
                && repository.metadata_url.as_str() == crate::tester::UNSERVED_METADATA_URL
                && repository.targets_url.as_str() == crate::tester::UNSERVED_TARGETS_URL;
            if !original && !as_enrolled {
                return Ok(false);
            }
            let Some(active) = enrolled.active else {
                return Ok(!records.has_setting(&provenance)?);
            };
            Ok(records
                .setting(&provenance)?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some_and(|source| source["generation"].as_u64() == Some(active.generation)))
        }
        "1" | "development" => {
            Ok(crate::tester::origin(records, key)? == crate::tester::Origin::Seeded)
        }
        _ => Ok(false),
    }
}

fn inconsistent_seed() -> CatalogueError {
    CatalogueError::Untrusted {
        detail: "the seed records disagree with the enrolled repository".to_owned(),
    }
}

fn check_replacement(
    records: &Records<'_>,
    key: &EnrolmentKey,
    trust: &SeedTrust,
) -> CatalogueResult<Enrolled> {
    let current = records
        .enrolment_by_key(key)?
        .ok_or_else(inconsistent_seed)?;
    if !consistent_seed(records, &current)?
        || records.setting(&format!("{SEEDED}{key}"))?.as_deref() != Some(crate::tester::MARK)
        || trust.permits_tester(&current.enrolment.root)
    {
        return Err(inconsistent_seed());
    }
    Ok(current)
}

// Both root-change transactions must account for the installations and
// retirements visible under their own write lock.
fn disable_tester_releases(
    changes: &Changes<'_>,
    key: &EnrolmentKey,
    installations: &mut [Installation],
) -> CatalogueResult<bool> {
    let mut changed = false;
    for installation in installations {
        if installation.enrolment == *key && installation.enabled {
            installation.enabled = false;
            changes.install(installation)?;
            changed = true;
        }
    }
    changed |= changes.empty_retired_of(key)?;
    Ok(changed)
}

impl Catalogue {
    /// Reads the history for one exact release without granting authority.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the catalogue cannot be read.
    pub fn setup_history(
        &self,
        environment: EnvironmentId,
        plugin: &PluginId,
        key: &EnrolmentKey,
        digest: PayloadDigest,
    ) -> CatalogueResult<Option<crate::db::SetupHistory>> {
        self.db
            .read(|records| records.setup_history(environment, plugin, key, digest))
    }

    /// Seeds this catalogue from `bundle`, in `environment_id`, enrolling with `budgets`.
    ///
    /// Always keeps the bundle for the payloads it carries: a payload an accepted generation pins
    /// by digest is served from the bundle's bytes when it is not cached, whatever the bundle's
    /// root, because those bytes are checked against the digest and length that generation signed.
    ///
    /// The run never fails the caller: what it did, what it left and what stopped it are in the
    /// outcome. A run that is not permitted by this build, that finds an enrolment of the owner's,
    /// or that finds the seed already made does nothing durable beyond the one record each kind of
    /// decline keeps.
    pub async fn seed(
        &mut self,
        bundle: &SeedBundle,
        environment_id: EnvironmentId,
        budgets: RepositoryBudgets,
    ) -> SeedOutcome {
        self.embedded = Some(bundle.clone());
        let mut outcome = SeedOutcome::default();
        if let Err(error) = self
            .seed_run(bundle, environment_id, budgets, &mut outcome)
            .await
        {
            outcome.failure = Some(error);
        }
        outcome
    }

    async fn seed_run(
        &mut self,
        bundle: &SeedBundle,
        environment_id: EnvironmentId,
        budgets: RepositoryBudgets,
        outcome: &mut SeedOutcome,
    ) -> CatalogueResult<()> {
        if self
            .environment
            .is_some_and(|owner| owner != environment_id)
        {
            return Err(CatalogueError::InvalidArgument {
                detail: "the catalogue belongs to another environment".to_owned(),
            });
        }
        // A bundle this build does not trust is not seeded, and nothing is written for it: a
        // later build, or the release made after the production root exists, can still seed.
        let permitted = match bundle.trust.permit(bundle.highest_root()) {
            Ok(permitted) => permitted,
            Err(error) => {
                outcome.notes.push(format!("did not seed: {error}"));
                return Ok(());
            }
        };
        let (bundle_keys, _) = root_role(bundle.highest_root(), Met::Bundle)?;
        let seeded = self
            .db
            .read(|records| records.settings_with_prefix(SEEDED))?;
        let mut resume = None;
        if let Some((name, value)) = seeded.first() {
            let key = EnrolmentKey::parse(&name[SEEDED.len()..])?;
            let Some(enrolled) = self.db.read(|records| records.enrolment_by_key(&key))? else {
                outcome
                    .choices
                    .push("the repository the seed enrolled is no longer enrolled".to_owned());
                return Ok(());
            };
            let tester = value == crate::tester::MARK;
            if !self
                .db
                .read(|records| consistent_seed(records, &enrolled))?
                || (!tester && bundle.trust.permits_tester(&enrolled.enrolment.root))
            {
                outcome.notes.push(inconsistent_seed().to_string());
                return Ok(());
            }
            if tester != (permitted == Permitted::Tester) {
                outcome.notes.push("did not resume the seeded repository: the bundle belongs to a different root set".to_owned());
                return Ok(());
            }
            if tester && !bundle.trust.permits_tester(&enrolled.enrolment.root) {
                self.leave_tester_root(bundle, &key, outcome)?;
            } else {
                resume = Some(enrolled);
            }
        }
        let enrolled = if let Some(enrolled) = resume {
            // The root the enrolment trusts now has to be one this build trusts too, or the seed
            // does nothing to it: a build never moves a seeded enrolment under a root it does not
            // name.
            if let Err(error) = bundle
                .trust
                .permit_met(&enrolled.enrolment.root, Met::Rotation)
            {
                outcome.notes.push(format!(
                    "did not resume the seeded repository: its current root is not one this \
                     build trusts: {error}"
                ));
                return Ok(());
            }
            enrolled
        } else {
            let declined = format!("{DECLINED}{}", key_set_digest(&bundle_keys));
            if let Some(reason) = self
                .db
                .read(|records| previous_choice(records, &declined))?
            {
                outcome.choices.push(reason.to_owned());
                return Ok(());
            }
            let Some(enrolled) =
                self.enrol_seed(environment_id, bundle, budgets, &declined, outcome)?
            else {
                return Ok(());
            };
            #[cfg(any(test, feature = "testing"))]
            self.stop_if(SeedPoint::AfterEnrolment)?;
            enrolled
        };

        let id = enrolled.enrolment.id.clone();
        if self.db.read(|records| {
            records.needs_tracking(environment_id, &enrolled.key, bundle.packages())
        })? {
            committing(
                &mut self.db,
                &*self.broker,
                &mut Change::new(&SeedAuthority),
                |changes| {
                    crate::require_seeded_in(changes, &enrolled.key)?;
                    changes.track_packages(environment_id, &enrolled.key, bundle.packages())?;
                    Ok(((), Transition::SeedRecorded))
                },
            )?;
            outcome.committed = true;
        }

        // A generation number names one index. A store that holds the bundle's number with another
        // index keeps the one it holds, whether or not a pin is there, and says so: the end state is
        // right, but the host's owner should be able to read why the bundle was not taken.
        if let Some(held) = enrolled.active
            && held.generation == bundle.generation().get()
            && held.index_digest != bundle.index_digest()
        {
            outcome.notes.push(format!(
                "the bundled generation {} was not taken: this host holds generation {} with the \
                 index {} and the bundle carries the index {}, and a generation number names one \
                 index",
                held.generation,
                held.generation,
                held.index_digest,
                bundle.index_digest()
            ));
        }

        // Only the sync is skipped by a pin, and by a generation that is already as high: the
        // packages the bundle carries are still installed against whatever is active.
        let active = enrolled.active.map(|active| active.generation);
        if let Some(pinned) = enrolled.enrolment.pinned_generation {
            if pinned < bundle.generation() {
                outcome.choices.push(format!(
                    "the seeded repository is pinned to generation {pinned}, so the bundled \
                     generation {} was not activated",
                    bundle.generation()
                ));
            }
        } else if active.is_some_and(|active| active >= bundle.generation().get()) {
            // Nothing to activate: the generation in use is the bundle's or a later one.
        } else {
            let mut change = Change::new(&SeedAuthority);
            let synced = self
                .sync_from(&id, &mut change, Via::Bundle(bundle))
                .await?;
            outcome.activated = Some(synced.generation);
            outcome.committed = true;
        }

        #[cfg(any(test, feature = "testing"))]
        self.stop_if(SeedPoint::AfterActivation)?;
        let Some(enrolled) = self
            .db
            .read(|records| records.enrolment_by_key(&enrolled.key))?
        else {
            return Ok(());
        };
        let Some(in_use) = enrolled.active else {
            return Ok(());
        };
        // The bundled metadata's expiry is the host's to report only while the bundled generation
        // is the one in use: once a synchronisation has moved the store past it, what the bundle
        // says about itself no longer says anything about what the host runs.
        if in_use.generation == bundle.generation().get()
            && let Some(expired) = bundle
                .earliest_expiry()
                .filter(|at| *at <= jiff::Timestamp::now())
        {
            outcome.expired = Some(expired.to_string());
        }
        let packages: Vec<BundledPackage> = bundle.packages().to_vec();
        for package in &packages {
            match self
                .seed_package(
                    &enrolled,
                    environment_id,
                    package,
                    bundle,
                    !outcome.enrolled,
                )
                .await
            {
                Ok(Seeded::Installed) => {
                    outcome.committed = true;
                    outcome.installed.push(package.plugin_id.clone());
                }
                Ok(Seeded::Left) => {
                    outcome.committed = true;
                    outcome.left.push(package.plugin_id.clone());
                }
                Ok(Seeded::Settled) => {}
                Ok(Seeded::Recovered) => outcome.committed = true,
                Ok(Seeded::Skipped(reason)) => {
                    outcome.skipped.push((package.plugin_id.clone(), reason));
                }
                Err(
                    error @ (CatalogueError::StorageUnavailable { .. }
                    | CatalogueError::PublicationUncertain { .. }),
                ) => return Err(error),
                Err(error) => outcome
                    .skipped
                    .push((package.plugin_id.clone(), error.to_string())),
            }
        }
        Ok(())
    }

    /// Retires a tester enrolment whose root this build no longer trusts, in two
    /// commits that are each safe to find at a restart.
    ///
    /// The first disables every installation of the enrolment, in every environment, keeps its
    /// grants in the disabled record, empties the cap of the releases those installations left and
    /// raises the admission revision. The second removes the enrolment, the seed's records of it
    /// and the seed's record of each package it had installed, so that the seed that follows enrols
    /// the bundle's own root afresh, and it leaves the record of the key's tester origin: the old
    /// installations and retired releases keep reading as the tester catalogue's, and this build
    /// honours nothing of them, for as long as one of them exists. Both commits disable any
    /// installations they find, including those another writer added between commits. A restart
    /// after the second finds no enrolment of that root. The owner must confirm the grants
    /// again when installing from the new root. The replacement stays disabled
    /// until the owner enables it, even if the owner enabled the old copy.
    ///
    /// An enrolment that the owner removed is not touched: it has no root to compare, and admission
    /// already leaves out what came through it.
    fn leave_tester_root(
        &mut self,
        bundle: &SeedBundle,
        key: &EnrolmentKey,
        outcome: &mut SeedOutcome,
    ) -> CatalogueResult<()> {
        let disabled = committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(&SeedAuthority),
            |changes| {
                check_replacement(changes, key, &bundle.trust)?;
                let changed = disable_tester_releases(changes, key, &mut changes.installations()?)?;
                if changed {
                    changes.raise_admission_revision()?;
                }
                Ok((changed, Transition::SeedRecorded))
            },
        )?;
        outcome.committed |= disabled;
        #[cfg(any(test, feature = "testing"))]
        self.stop_if(SeedPoint::AfterTesterRootDisabled)?;
        let removed = committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(&SeedAuthority),
            |changes| {
                let current = check_replacement(changes, key, &bundle.trust)?;
                // An installation can arrive or be enabled between the
                // commits. Removal itself raises the admission revision.
                let mut installations = changes.installations()?;
                disable_tester_releases(changes, key, &mut installations)?;
                let mut installed = Vec::new();
                for installation in installations {
                    if installation.enrolment != *key {
                        continue;
                    }
                    let plugin = installation.plugin_id;
                    // A global decision in a shared store can belong to another
                    // environment. Only clear this installation's own seed record.
                    let name = match self.environment {
                        Some(owner) if owner == installation.environment_id => {
                            format!("{SEED_INSTALLED}{plugin}")
                        }
                        _ => scoped_decision(installation.environment_id, &plugin),
                    };
                    changes.clear_seed_installation(&name)?;
                    installed.push(plugin);
                }
                changes.remove_enrolment(key)?;
                changes.delete_setting(&format!("{SEEDED}{key}"))?;
                changes.put_setting(&format!("{LEFT_TESTER}{key}"), "1")?;
                changes.keep_tester_origin(key)?;
                changes.delete_setting(&format!("{PROVENANCE}{key}"))?;
                Ok((
                    installed.clone(),
                    Transition::Removed {
                        enrolment: current.enrolment,
                        installed,
                    },
                ))
            },
        )?;
        outcome.committed = true;
        let names: Vec<String> = removed.iter().map(ToString::to_string).collect();
        outcome.notes.push(if names.is_empty() {
            "the tester catalogue changed its root: the enrolment of the old root was removed"
                .to_owned()
        } else {
            format!(
                "the tester catalogue changed its root: {} disabled; installing each again \
                     from the new catalogue, with the owner's confirmation, and then enabling \
                     it, restores it",
                names.join(", ")
            )
        });
        #[cfg(any(test, feature = "testing"))]
        self.stop_if(SeedPoint::AfterTesterRootRemoved)?;
        Ok(())
    }

    /// Stops the run here when a test asked it to.
    #[cfg(any(test, feature = "testing"))]
    fn stop_if(&self, point: SeedPoint) -> CatalogueResult<()> {
        #[cfg(feature = "testing")]
        interleave::reached(point);
        if self.seed_stop == Some(point) {
            return Err(CatalogueError::InvalidArgument {
                detail: format!("the seed was stopped {point:?}"),
            });
        }
        Ok(())
    }

    /// Makes the next seed stop at `point`, as an interruption would, or none.
    #[cfg(any(test, feature = "testing"))]
    pub fn stop_seed_at(&mut self, point: Option<SeedPoint>) {
        self.seed_stop = point;
    }

    /// Enrols the official repository against the bundle's highest root, and records that the
    /// seed did.
    fn enrol_seed(
        &mut self,
        environment_id: EnvironmentId,
        bundle: &SeedBundle,
        budgets: RepositoryBudgets,
        declined: &str,
        outcome: &mut SeedOutcome,
    ) -> CatalogueResult<Option<crate::db::Enrolled>> {
        let root = bundle.highest_root().to_vec();
        // The root's own signatures are checked as the client checks them when it loads one, so a
        // root that could never start a load leaves no record that holds the store.
        let signed: Signed<Root> =
            serde_json::from_slice(&root).map_err(|source| CatalogueError::Untrusted {
                detail: format!("the bundled root could not be read: {source}"),
            })?;
        signed
            .signed
            .verify_role(&signed)
            .map_err(|source| CatalogueError::Untrusted {
                detail: format!("the bundled root does not verify against itself: {source}"),
            })?;
        let parse = |text: &str| {
            url::Url::parse(text).map_err(|source| CatalogueError::InvalidArgument {
                detail: format!("{text} is not an address: {source}"),
            })
        };
        let mut budgets = budgets;
        budgets.full_offline_mirror = false;
        // A tester root is enrolled at an address that nobody serves: the generation comes with
        // the release that carries it, and nothing is ever asked of a server for it.
        let tester = matches!(
            bundle.trust.permit_met(&root, Met::Bundle),
            Ok(Permitted::Tester)
        );
        let (metadata_url, targets_url) = if tester {
            (
                crate::tester::UNSERVED_METADATA_URL,
                crate::tester::UNSERVED_TARGETS_URL,
            )
        } else {
            (
                crate::seed_trust::OFFICIAL_METADATA_URL,
                crate::seed_trust::OFFICIAL_TARGETS_URL,
            )
        };
        let enrolment = Enrolment::new(
            RepositoryId::new(OFFICIAL)?,
            RepositoryKind::Official,
            parse(metadata_url)?,
            parse(targets_url)?,
            root,
            budgets,
            CapabilityCeiling::default_ceiling(),
        )?;
        let bundled = bundle
            .roots()
            .map(|(_, root)| root_role(root, Met::Bundle).map(|(keys, _)| keys))
            .collect::<CatalogueResult<Vec<_>>>()?;
        let owner = self
            .db
            .read(|records| owners_enrolment(records, &bundled))?;
        let key = EnrolmentKey::generate()?;
        // Prepare the store before taking the database lock.
        if owner.is_none() {
            crate::Store::open(&self.root, &key)?;
        }
        #[cfg(any(test, feature = "testing"))]
        self.stop_if(SeedPoint::BeforeEnrolment)?;
        // A second writer can seed and remove the repository before this
        // transaction starts. Its decision outlives the repository name.
        let pending = self.db.begin()?;
        if let Some(reason) = pending.read(|records| {
            if !records.settings_with_prefix(SEEDED)?.is_empty() {
                return Ok(Some("another seed already enrolled the repository"));
            }
            previous_choice(records, declined)
        })? {
            outcome.choices.push(reason.to_owned());
            return Ok(None);
        }
        // Either observation of an owner's enrolment rules out a seed.
        let owner = pending
            .read(|records| owners_enrolment(records, &bundled))?
            .or(owner);
        committed(&SeedAuthority, &Effect::Records, |permit| {
            pending.run(permit, |changes| {
                if let Some(reason) = &owner {
                    return changes.put_setting(declined, reason);
                }
                let created = changes.start_history(environment_id)?;
                changes.enrol(&key, &enrolment)?;
                if let Some(environment) = self.environment {
                    changes.recover_removal_receipts(environment, None)?;
                }
                if tester {
                    // The first mark raises the catalogue's format in this same commit, so a
                    // release from before the mark does not open the state it is written to.
                    changes.put_tester_mark(&format!("{SEEDED}{key}"))?;
                } else {
                    changes.put_setting(&format!("{SEEDED}{key}"), "1")?;
                }
                if created {
                    changes.put_setting("setup:origin", &environment_id.to_string())?;
                    changes.put_setting("setup:key", key.as_str())?;
                    changes.put_setting(
                        "setup:lineage",
                        if tester { crate::tester::MARK } else { "1" },
                    )?;
                    changes.track_packages(environment_id, &key, bundle.packages())?;
                }
                Ok(())
            })
        })?;
        outcome.committed = true;
        if let Some(reason) = owner {
            outcome.choices.push(format!("did not seed: {reason}"));
            return Ok(None);
        }
        outcome.enrolled = true;
        self.db.read(|records| records.enrolment_by_key(&key))
    }

    /// Installs one bundled package once: enabled, with an empty grant, and only where this
    /// environment has no installation of the plugin and no record of an earlier decision.
    async fn seed_package(
        &mut self,
        enrolled: &crate::db::Enrolled,
        environment_id: EnvironmentId,
        package: &BundledPackage,
        bundle: &SeedBundle,
        resuming: bool,
    ) -> CatalogueResult<Seeded> {
        let plugin_id = &package.plugin_id;
        let (existing, recorded) = self.db.read(|records| {
            let existing = records.installation(environment_id, plugin_id)?.is_some();
            // A retained installation is never replaced. Its decision can stay
            // opaque without interrupting seeding of other packages.
            let recorded = if existing {
                records.has_seed_decision(environment_id, plugin_id)?
            } else {
                records.seed_decided(environment_id, plugin_id)?
            };
            Ok((existing, recorded))
        })?;
        if recorded {
            return Ok(Seeded::Settled);
        }
        if existing {
            self.record_left(environment_id, plugin_id)?;
            return Ok(Seeded::Left);
        }
        let (store, _lock, enrolled) = self.locked(enrolled)?;
        let Some(active) = enrolled.active else {
            return Ok(Seeded::Skipped(
                "the repository has no active generation".to_owned(),
            ));
        };
        let index = store.index(&active)?;
        let Some(entry) = index.find(plugin_id, &package.version).cloned() else {
            return Ok(Seeded::Skipped(format!(
                "the active generation does not list {} {}",
                plugin_id, package.version
            )));
        };
        if entry.manifest_digest != package.manifest.digest {
            return Ok(Seeded::Skipped(format!(
                "the active generation lists {} {} at another digest than the bundle's",
                plugin_id, package.version
            )));
        }
        if entry.revocation.0.is_some() {
            return Ok(Seeded::Skipped(format!(
                "{} {} is revoked in the active generation",
                plugin_id, package.version
            )));
        }
        // A package of the tester catalogue is the one the build's pin holds, whole, or the seed
        // does not install it: what the bundle's index says is checked against what the build says.
        if let Err(refusal) = self.db.read(|records| {
            crate::tester::refuse_unpinned(&bundle.trust, records, &enrolled.key, &entry)
        }) {
            return Ok(Seeded::Skipped(refusal.to_string()));
        }
        crate::check_seeded_installation(&entry, &enrolled.enrolment.ceiling)?;
        let ready = self
            .activate_locked(
                &enrolled,
                &store,
                Some(environment_id),
                plugin_id,
                &package.version,
                Some(entry.manifest_digest),
                crate::Why::Seed(bundle),
                &SeedAuthority,
            )
            .await?;
        extract::reconcile(
            &entry,
            ready.manifest(),
            &format!("{plugin_id} {}", package.version),
        )?;
        let root = self.root.clone();
        let key = enrolled.key.clone();
        let id = enrolled.enrolment.id.clone();
        #[cfg(any(test, feature = "testing"))]
        let stop = self.seed_stop;
        let ceiling = enrolled.enrolment.ceiling.clone();
        #[cfg(test)]
        if let Some(before) = self.before_seed_commit.take() {
            before(&root, environment_id, plugin_id);
        }
        committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(&SeedAuthority),
            |changes| {
                // Read again, inside the commit: what an owner did meanwhile decides.
                crate::require_seeded_in(changes, &key)?;
                crate::tester::refuse_unpinned(&bundle.trust, changes, &key, &entry)?;
                if changes.seed_decided(environment_id, plugin_id)? {
                    return Ok((Seeded::Settled, Transition::SeedRecorded));
                }
                if let Some(existing) = changes.installation(environment_id, plugin_id)? {
                    changes.record_seed_decision(
                        self.environment,
                        environment_id,
                        plugin_id,
                        "left",
                    )?;
                    let view = crate::installation_view(&root, changes, existing)?;
                    return Ok((Seeded::Left, Transition::Changed(view)));
                }
                // Enrolment already checked the receipts. On a later run a missing decision
                // warrants a search only when this transaction would otherwise install.
                if resuming && self.environment.is_some() {
                    changes.recover_removal_receipts(environment_id, Some(plugin_id))?;
                    if changes.seed_decided(environment_id, plugin_id)? {
                        return Ok((Seeded::Recovered, Transition::SeedRecorded));
                    }
                }
                let mut installation = Installation::from_package(
                    &ready,
                    key.clone(),
                    id.clone(),
                    environment_id,
                    InstallationGrant::none(),
                    ceiling.clone(),
                );
                installation.enabled = true;
                changes.forget_retired(
                    environment_id,
                    plugin_id,
                    installation.package_digest,
                    &crate::admission::ReleaseOrigin::of(&installation),
                )?;
                changes.install_seed(&installation)?;
                #[cfg(any(test, feature = "testing"))]
                if stop == Some(SeedPoint::BeforeInstallCommit) {
                    return Err(CatalogueError::StorageUnavailable {
                        detail: "interrupted seed".to_owned(),
                    });
                }
                changes.record_seed_decision(
                    self.environment,
                    environment_id,
                    plugin_id,
                    "installed",
                )?;
                let view = crate::installation_view(&root, changes, installation)?;
                Ok((Seeded::Installed, Transition::Installed(view)))
            },
        )
    }

    /// Whether the seed made this enrolment, from its permanent record: true from the enrolment on,
    /// whether or not a generation was ever activated.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn was_seeded(&self, id: &RepositoryId) -> CatalogueResult<bool> {
        let Some(enrolled) = self.db.read(|records| records.enrolment(id))? else {
            return Ok(false);
        };
        let name = format!("{SEEDED}{}", enrolled.key);
        Ok(self.db.read(|records| records.setting(&name))?.is_some())
    }

    /// Records that the seed found an installation of this plugin and left it.
    fn record_left(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<()> {
        committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(&SeedAuthority),
            |changes| {
                if !changes.has_seed_decision(environment_id, plugin_id)? {
                    changes.record_seed_decision(
                        self.environment,
                        environment_id,
                        plugin_id,
                        "left",
                    )?;
                }
                Ok(((), Transition::SeedRecorded))
            },
        )
    }

    /// Where the generation the seed activated for `id` came from, as the seed recorded it, where
    /// the seed made that enrolment and its owner has not removed it: the repository and commit
    /// the bundle was copied at, the generation, and the root it was verified against.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn seed_provenance(&self, id: &RepositoryId) -> CatalogueResult<Option<serde_json::Value>> {
        let Some(enrolled) = self.db.read(|records| records.enrolment(id))? else {
            return Ok(None);
        };
        let name = format!("{PROVENANCE}{}", enrolled.key);
        Ok(self
            .db
            .read(|records| records.setting(&name))?
            .and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// What the seed has recorded, by record name: which enrolment it made, where the generation
    /// came from, what it did with each package and the owner's removals.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn seed_records(&self) -> CatalogueResult<Vec<(String, String)>> {
        self.db.read(|records| {
            let mut found = Vec::new();
            for prefix in [
                SEEDED,
                LEFT_TESTER,
                TESTER_ORIGIN,
                REMOVED,
                DECLINED,
                SEED_INSTALLED,
                PROVENANCE,
            ] {
                found.extend(records.settings_with_prefix(prefix)?);
            }
            Ok(found)
        })
    }
}
