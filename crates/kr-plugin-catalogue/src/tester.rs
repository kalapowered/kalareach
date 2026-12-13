//! The tester catalogue: what a build knows of it, the mark an enrolment of it carries, and the
//! rules every build applies to what the mark names.
//!
//! A tester build trusts one signing root beside the production and development sets, for two
//! packages. What a build with the feature knows is a set of root key identifiers and a pin of the
//! packages the root may sign; a build without the feature compiles no tester key at all. The
//! reader of the mark below stands in every build: a store that a tester build marked is read by a
//! release without the set, and that release has to know what it holds.
//!
//! The seed writes the mark: the record that names the enrolment it made takes the value
//! [`MARK`] where the bundle's root was trusted as a tester root, and keeps today's value
//! everywhere else. An enrolment that the owner made, one the development seed made and one the
//! seed made under the production root carry no mark and are read exactly as before. One
//! exception stands: a build that has a tester set changes the standing of a store the
//! development seed made, whose root that build does not trust.

use std::collections::BTreeSet;

use kr_plugin_sdk::catalogue::{CatalogueIndex, IndexEntry, QualifiedBuild};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::version::PackageVersion;

use crate::db::Records;
use crate::error::{CatalogueError, CatalogueResult};
use crate::repository::EnrolmentKey;
use crate::seed::{LEFT_TESTER, PROVENANCE, Permitted, SEEDED, SeedTrust, root_role};
use crate::trust::Met;

/// The value of the seed's record for an enrolment whose root the build trusted as a tester root.
pub const MARK: &str = "tester";

/// What every refusal of the tester catalogue says it is for.
pub const REFUSAL: &str = "the tester catalogue changes only with a new KalaReach release";

/// What the doctor says of a tester package that a build leaves out.
pub const NOT_TRUSTED: &str = "this build does not trust the tester catalogue";

/// Where the enrolment of the tester catalogue says its metadata is. The name ends in `.invalid`,
/// which RFC 6761 reserves so that resolvers refuse it. A local override or a proxy can still
/// answer for it, so the name is no barrier: the refusal of every sync and fetch of the tester
/// catalogue in this crate is.
pub const UNSERVED_METADATA_URL: &str = "https://tester-catalogue.invalid/metadata/";

/// Where the enrolment of the tester catalogue says its targets are, under the same reserved name.
pub const UNSERVED_TARGETS_URL: &str = "https://tester-catalogue.invalid/targets/";

/// What a build with the feature knows of the tester catalogue, or nothing.
///
/// The root key identifiers and their threshold are the generated trust file's. The pin reads one
/// source: the entries of the tester bundle's signed index, by [`TesterPin::from_index`], which is
/// the index the bundle serves, so the pin cannot name a package or a build record that the index
/// does not hold. The bundle's lock has to name exactly those entries, each at the index's version
/// and manifest digest, and neither the lock nor the index names a package identifier twice. Where
/// it does not, where the index has no entry or where the file names no key, the build knows no
/// tester set: it has no tester key and no pin. The owner's enrolments and, in a debug build, the
/// development lineage stay as they are.
#[cfg(feature = "tester-trust")]
pub(crate) fn compiled() -> Option<TesterSet> {
    let index = crate::bundled_files_tester::FILES
        .iter()
        .find(|(path, _)| *path == "targets/index.json")
        .map(|(_, bytes)| *bytes)?;
    pinned_set(
        crate::seed_trust_tester::TESTER_ROOT_KEYS,
        crate::seed_trust_tester::TESTER_ROOT_THRESHOLD,
        crate::bundled_files_tester::LOCK,
        index,
    )
}

/// The set that `keys` and `threshold` name, with the pin of the entries of `index`, where the
/// bundle's `lock` names exactly the index's entries and no other package, and neither the lock nor
/// the index names a package identifier twice; otherwise nothing.
#[cfg(feature = "tester-trust")]
fn pinned_set(keys: &[&str], threshold: u64, lock: &[u8], index: &[u8]) -> Option<TesterSet> {
    if keys.is_empty() {
        return None;
    }
    let lock =
        kr_plugin_sdk::bundle::BundleLock::from_slice(lock, "the tester bundle's lock").ok()?;
    let index: CatalogueIndex = serde_json::from_slice(index).ok()?;
    let mut locked_ids = BTreeSet::new();
    let mut indexed_ids = BTreeSet::new();
    if !lock
        .packages
        .iter()
        .all(|package| locked_ids.insert(&package.plugin_id))
        || !index
            .entries
            .iter()
            .all(|entry| indexed_ids.insert(&entry.plugin_id))
    {
        return None;
    }
    let entries_are_locked = index.entries.iter().all(|entry| {
        lock.package(&entry.plugin_id).is_some_and(|package| {
            package.version == entry.version && package.manifest.digest == entry.manifest_digest
        })
    });
    let locked_are_entries = lock.packages.iter().all(|package| {
        index
            .find(&package.plugin_id, &package.version)
            .is_some_and(|entry| entry.manifest_digest == package.manifest.digest)
    });
    (!index.entries.is_empty()
        && entries_are_locked
        && locked_are_entries
        && lock.packages.len() == index.entries.len())
    .then(|| {
        TesterSet::new(
            keys.iter().map(|key| (*key).to_owned()).collect(),
            threshold,
            TesterPin::from_index(&index),
        )
    })
}

/// What a build without the feature knows of the tester catalogue: nothing.
#[cfg(not(feature = "tester-trust"))]
pub(crate) const fn compiled() -> Option<TesterSet> {
    None
}

/// The root keys a build trusts as the tester root, with the signatures they have to carry, and
/// the packages that root may sign.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TesterSet {
    keys: Vec<String>,
    threshold: u64,
    pin: TesterPin,
}

impl TesterSet {
    /// A tester set: the root key identifiers, the signatures they need and the pin.
    #[must_use]
    pub const fn new(keys: Vec<String>, threshold: u64, pin: TesterPin) -> Self {
        Self {
            keys,
            threshold,
            pin,
        }
    }

    /// The root key identifiers this set trusts.
    #[must_use]
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// The signatures those keys have to carry.
    #[must_use]
    pub const fn threshold(&self) -> u64 {
        self.threshold
    }

    /// The pin of the packages this set's root may sign.
    #[must_use]
    pub const fn pin(&self) -> &TesterPin {
        &self.pin
    }
}

/// One package the tester root may sign: its identifier, its version, the digest of its manifest
/// and every build record the signed index names for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedPackage {
    /// The package.
    pub plugin_id: PluginId,
    /// Its version.
    pub version: PackageVersion,
    /// The digest of its manifest, which names the package.
    pub manifest_digest: PayloadDigest,
    /// Every build record of the package, as the signed index holds them.
    pub builds: Vec<QualifiedBuild>,
}

/// Why an index entry is not the one the pin holds.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PinRefusal {
    /// The pin does not name this package.
    #[error("{plugin_id} is not a package the tester catalogue may carry")]
    NotPinned {
        /// The package.
        plugin_id: PluginId,
    },
    /// The package is another version than the pin names.
    #[error("{plugin_id} {found} is not the version {pinned} the tester catalogue pins")]
    Version {
        /// The package.
        plugin_id: PluginId,
        /// The version the entry names.
        found: PackageVersion,
        /// The version the pin names.
        pinned: PackageVersion,
    },
    /// The package's manifest is another one than the pin names.
    #[error("{plugin_id} is at {found}, and the tester catalogue pins {pinned}")]
    Digest {
        /// The package.
        plugin_id: PluginId,
        /// The digest the entry names.
        found: PayloadDigest,
        /// The digest the pin names.
        pinned: PayloadDigest,
    },
    /// A build record that the pin requires is not in the entry.
    #[error("{plugin_id} lacks a build record that the tester catalogue requires")]
    BuildAbsent {
        /// The package.
        plugin_id: PluginId,
    },
    /// The entry holds a build record that the pin does not hold.
    #[error("{plugin_id} holds a build record that the tester catalogue does not pin")]
    BuildUnpinned {
        /// The package.
        plugin_id: PluginId,
    },
}

/// The packages a tester root may sign, with the complete build records of each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TesterPin {
    packages: Vec<PinnedPackage>,
}

impl TesterPin {
    /// A pin of these packages.
    #[must_use]
    pub const fn new(packages: Vec<PinnedPackage>) -> Self {
        Self { packages }
    }

    /// The pin that names every package of `index`, as the index holds it: for each entry its
    /// identifier, its version, the digest of its manifest and every build record it lists. A
    /// build that pins the index it compiles in has one source for both, so the pin cannot name
    /// a record the index does not hold or lack one that it does.
    #[must_use]
    pub fn from_index(index: &CatalogueIndex) -> Self {
        Self::new(
            index
                .entries
                .iter()
                .map(|entry| PinnedPackage {
                    plugin_id: entry.plugin_id.clone(),
                    version: entry.version.clone(),
                    manifest_digest: entry.manifest_digest,
                    builds: entry.builds.clone(),
                })
                .collect(),
        )
    }

    /// The packages the pin names.
    #[must_use]
    pub fn packages(&self) -> &[PinnedPackage] {
        &self.packages
    }

    /// Checks one index entry against the pin: its identifier, its version, its manifest digest,
    /// and then every build record it names, as an unordered set of typed values and before any
    /// filter by platform. A required record that is absent refuses, and so does a record the pin
    /// does not hold; the order of a list never decides.
    ///
    /// # Errors
    ///
    /// Returns what differs from the pin.
    pub fn check(&self, entry: &IndexEntry) -> Result<(), PinRefusal> {
        let plugin_id = entry.plugin_id.clone();
        let pinned = self.named(&entry.plugin_id, &entry.version, entry.manifest_digest)?;
        if pinned
            .builds
            .iter()
            .any(|required| !entry.builds.contains(required))
        {
            return Err(PinRefusal::BuildAbsent { plugin_id });
        }
        if entry.builds.len() != pinned.builds.len()
            || entry
                .builds
                .iter()
                .any(|held| !pinned.builds.contains(held))
        {
            return Err(PinRefusal::BuildUnpinned { plugin_id });
        }
        Ok(())
    }

    /// Checks a release that no entry of the current generation describes: an installation whose
    /// identity may be the pinned one, but whose build records the generation no longer carries.
    /// What the pin requires of its records cannot be shown, so it refuses.
    ///
    /// # Errors
    ///
    /// Returns what differs from the pin, and [`PinRefusal::BuildAbsent`] where the identity is the
    /// pinned one.
    pub fn check_without_entry(
        &self,
        plugin_id: &PluginId,
        version: &PackageVersion,
        manifest_digest: PayloadDigest,
    ) -> Result<(), PinRefusal> {
        self.named(plugin_id, version, manifest_digest)?;
        Err(PinRefusal::BuildAbsent {
            plugin_id: plugin_id.clone(),
        })
    }

    /// The pinned package of this identifier, version and manifest digest, or what differs.
    pub(crate) fn named(
        &self,
        plugin_id: &PluginId,
        version: &PackageVersion,
        manifest_digest: PayloadDigest,
    ) -> Result<&PinnedPackage, PinRefusal> {
        let Some(pinned) = self
            .packages
            .iter()
            .find(|pinned| &pinned.plugin_id == plugin_id)
        else {
            return Err(PinRefusal::NotPinned {
                plugin_id: plugin_id.clone(),
            });
        };
        if &pinned.version != version {
            return Err(PinRefusal::Version {
                plugin_id: plugin_id.clone(),
                found: version.clone(),
                pinned: pinned.version.clone(),
            });
        }
        if pinned.manifest_digest != manifest_digest {
            return Err(PinRefusal::Digest {
                plugin_id: plugin_id.clone(),
                found: manifest_digest,
                pinned: pinned.manifest_digest,
            });
        }
        Ok(pinned)
    }
}

/// How an enrolment came to be: the seed's record of it, where there is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// No seed or removal record identifies this enrolment.
    Owner,
    /// The seed made it under a root of the production or development set.
    Seeded,
    /// The tester restrictions apply. An unreadable mark cannot confer standing.
    Tester,
}

/// Reads how an enrolment came to be, from the seed's record that the host writes in the commit
/// that enrols it. The record outlives a removal of its enrolment. A key whose enrolment the seed
/// took off a root this build does not trust has no such record, and keeps the tester origin in a
/// record of its own while an installation or a retired release of the key exists.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn origin(records: &Records<'_>, key: &EnrolmentKey) -> CatalogueResult<Origin> {
    if records.tester_lineage()?.as_ref() == Some(key)
        || records.has_setting(&format!("{LEFT_TESTER}{key}"))?
    {
        return Ok(Origin::Tester);
    }
    Ok(
        match records.setting(&format!("{SEEDED}{key}"))?.as_deref() {
            // Either record rules out an owner enrolment, even if the mark
            // disappeared before removal. Neither record grants standing.
            None if records.has_seed_removal(key)?
                || records.has_setting(&format!("{PROVENANCE}{key}"))? =>
            {
                Origin::Tester
            }
            None => Origin::Owner,
            Some("1" | "development") if !records.tester_address(key)? => Origin::Seeded,
            Some(_) => Origin::Tester,
        },
    )
}

impl SeedTrust {
    /// Whether the root's own role names a key of the tester set this build knows. A root that
    /// cannot be read names none.
    pub(crate) fn names_a_tester_key(&self, root: &[u8]) -> bool {
        let Some(set) = self.tester() else {
            return false;
        };
        root_role(root, Met::Rotation)
            .is_ok_and(|(keys, _)| keys.iter().any(|key| set.keys().contains(key)))
    }

    /// Whether this build trusts the root as the tester root.
    pub(crate) fn permits_tester(&self, root: &[u8]) -> bool {
        matches!(self.permit_met(root, Met::Rotation), Ok(Permitted::Tester))
    }
}

/// Whether this build honours the enrolment: false for one whose releases admission leaves out
/// with an empty cap.
///
/// A marked enrolment stands only where this build trusts its present root as the tester root; a
/// marked enrolment that has been removed, and one whose old root the seed left, has no root to
/// test and does not stand. A marked enrolment does not stand in a build with no tester set,
/// whatever its record holds, and none is read for it. Where the build has the set and the record
/// cannot be read, it does not stand either: that answer fails closed. Once the record can be
/// read, the next settle, at the daemon's start, corrects the standing it records, and later plans
/// read it again; a release retired under that answer keeps its empty cap. In a build WITH
/// the tester set, an enrolment the seed made under another set stands only where this build
/// trusts its root: a kept development store gives no tester Allow and Deny. Everything else
/// stands, as it did before the mark: the owner's enrolments and, in a build without the set,
/// every seed with a consistent non-tester mark.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn honours(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
) -> CatalogueResult<bool> {
    let origin = origin(records, key)?;
    // Owner enrolments and builds without tester keys need no root check.
    if origin == Origin::Owner || (origin == Origin::Seeded && trust.tester().is_none()) {
        return Ok(true);
    }
    // Independent lineage can deny authority, but cannot stand in for a valid mark.
    if origin == Origin::Tester
        && (trust.tester().is_none()
            || records.setting(&format!("{SEEDED}{key}"))?.as_deref() != Some(MARK))
    {
        return Ok(false);
    }
    // A tester enrolment whose record cannot be read is not honoured: it fails closed.
    let enrolled = match records.enrolment_by_key(key) {
        Ok(enrolled) => enrolled,
        Err(_) if origin == Origin::Tester => return Ok(false),
        Err(error) => return Err(error),
    };
    let Some(enrolled) = enrolled else {
        return Ok(origin != Origin::Tester);
    };
    let root = &enrolled.enrolment.root;
    Ok(match origin {
        Origin::Owner => true,
        Origin::Tester => {
            trust.permits_tester(root)
                && !records.has_setting(&format!("{LEFT_TESTER}{key}"))?
                && records.setting_names(crate::seed::REMOVED)?.is_empty()
        }
        Origin::Seeded => matches!(
            trust.permit_met(root, Met::Rotation),
            Ok(Permitted::Development | Permitted::Production)
        ),
    })
}

/// The keys of every enrolment the seed made, and of every one it took off a root this build does
/// not trust, that this build does not honour, in order: what the admission revision has to
/// follow.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn dishonoured(
    trust: &SeedTrust,
    records: &Records<'_>,
) -> CatalogueResult<Vec<String>> {
    let mut keys = BTreeSet::new();
    if let Some(key) = records.tester_lineage()? {
        keys.insert(key);
    }
    keys.extend(records.removed_seed_keys()?);
    for prefix in [SEEDED, LEFT_TESTER, PROVENANCE] {
        for name in records.setting_names(prefix)? {
            keys.insert(EnrolmentKey::parse(&name[prefix.len()..])?);
        }
    }
    let mut found = Vec::new();
    for key in keys {
        if !honours(trust, records, &key)? {
            found.push(key.to_string());
        }
    }
    Ok(found)
}

/// Whether the enrolment is the tester catalogue's: it has the mark, or its present root names a
/// key of the tester set this build knows.
pub(crate) fn bound_to_the_tester_catalogue(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
) -> CatalogueResult<bool> {
    if origin(records, key)? == Origin::Tester {
        return Ok(true);
    }
    Ok(records
        .enrolment_by_key(key)?
        .is_some_and(|enrolled| trust.names_a_tester_key(&enrolled.enrolment.root)))
}

/// Refuses what `what` names for an enrolment that is the tester catalogue's: a repository sync,
/// or a fetch from outside the build's own cut. Nothing of the enrolment but its key and its root
/// is read for it: its name, kind, addresses and pin cannot turn the refusal off.
///
/// # Errors
///
/// Returns [`CatalogueError::Untrusted`] with the words of the refusal, and
/// [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn refuse(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
    what: &str,
) -> CatalogueResult<()> {
    if bound_to_the_tester_catalogue(trust, records, key)? {
        return Err(refusal(what));
    }
    Ok(())
}

/// Why a release of an enrolment this build honours is not the one its pin holds, for a release
/// that came through the tester catalogue, installed or only held by a binding; nothing else is
/// held to the pin. The release is the package `plugin_id` at `version` and `package_digest`, of
/// the enrolment `key`; `entry` is the current generation's entry for it, `None` where the
/// generation no longer carries it, as after a cut that changed the package's version.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn unpinned(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
    plugin_id: &PluginId,
    version: &PackageVersion,
    package_digest: PayloadDigest,
    entry: Option<&IndexEntry>,
) -> CatalogueResult<Option<PinRefusal>> {
    let Some(set) = trust.tester() else {
        return Ok(None);
    };
    if origin(records, key)? != Origin::Tester {
        return Ok(None);
    }
    Ok(match entry {
        Some(entry) => set.pin().check(entry).err(),
        None => set
            .pin()
            .check_without_entry(plugin_id, version, package_digest)
            .err(),
    })
}

/// Why the build's pin does not hold a release of an enrolment this build honours, decided from the
/// release's identity alone: its package, its version and its manifest digest. It is for a release
/// whose index cannot be read, so that no entry shows what the pin compares besides.
///
/// `None` where the pin holds the identity, and so where only the build's records cannot be shown
/// ([`PinRefusal::BuildAbsent`]): that release is the pinned one, and is held back with its index,
/// not ended.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn unpinned_by_identity(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
    plugin_id: &PluginId,
    version: &PackageVersion,
    package_digest: PayloadDigest,
) -> CatalogueResult<Option<PinRefusal>> {
    Ok(unpinned(
        trust,
        records,
        key,
        plugin_id,
        version,
        package_digest,
        None,
    )?
    .filter(|refusal| !matches!(refusal, PinRefusal::BuildAbsent { .. })))
}

/// Refuses an install of a release of the tester catalogue that is not the one the build's pin
/// holds. An enrolment that is not the tester catalogue's, and a build with no tester set (which
/// leaves such a release out at admission), are not held to a pin here.
///
/// # Errors
///
/// Returns [`CatalogueError::Untrusted`] with what differs from the pin, and
/// [`CatalogueError::StorageUnavailable`] when the records cannot be read.
pub(crate) fn refuse_unpinned(
    trust: &SeedTrust,
    records: &Records<'_>,
    key: &EnrolmentKey,
    entry: &IndexEntry,
) -> CatalogueResult<()> {
    let Some(set) = trust.tester() else {
        return Ok(());
    };
    match origin(records, key)? {
        Origin::Owner => return Ok(()),
        Origin::Seeded
            if !records
                .enrolment_by_key(key)?
                .is_some_and(|held| trust.permits_tester(&held.enrolment.root)) =>
        {
            return Ok(());
        }
        Origin::Tester if honours(trust, records, key)? => {}
        _ => return Err(refusal("an installation with conflicting seed records")),
    }
    set.pin()
        .check(entry)
        .map_err(|refusal| CatalogueError::Untrusted {
            detail: refusal.to_string(),
        })
}

/// What the doctor adds to the reason a release is left out because it is not the pinned one.
pub const INSTALL_AGAIN: &str = "install it again to use the release this build carries";

/// The refusal of `what`, with the reason that holds for every one of them.
pub(crate) fn refusal(what: &str) -> CatalogueError {
    CatalogueError::Untrusted {
        detail: format!("{what} is refused: {REFUSAL}"),
    }
}

#[cfg(all(test, feature = "tester-trust"))]
mod tests {
    use super::{CatalogueIndex, TesterPin, compiled, pinned_set};

    /// The bytes of the index that the tester bundle compiled in carries.
    fn compiled_index() -> &'static [u8] {
        crate::bundled_files_tester::FILES
            .iter()
            .find(|(path, _)| *path == "targets/index.json")
            .map(|(_, bytes)| *bytes)
            .expect("the tester bundle carries its index")
    }

    /// The tester bundle's lock with `edit` applied to its document.
    fn edited_lock(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut document: serde_json::Value =
            serde_json::from_slice(crate::bundled_files_tester::LOCK)
                .expect("the compiled lock is a document");
        edit(&mut document);
        serde_json::to_vec(&document).expect("a document renders")
    }

    /// A cut that compiles tester keys compiles the pin of the packages they may sign with them: a
    /// set with keys and no packages refuses every tester package.
    #[test]
    fn a_compiled_tester_set_with_keys_names_the_packages_its_root_may_sign() {
        let set = compiled().expect("a build with the feature compiles a tester set");
        assert!(!set.keys().is_empty());
        assert!(
            !set.pin().packages().is_empty(),
            "the compiled keys come with the compiled pin"
        );
    }

    /// The set stands only where the tester bundle's lock names exactly the entries of its index,
    /// each at the index's version and manifest digest, and the pin is made from those entries. A
    /// lock that lacks an entry's package, names one that the index does not hold, names one twice,
    /// or differs in a version or a digest, an index with no entry, and a file that names no key all
    /// give the build no tester set.
    #[test]
    fn a_lock_that_does_not_name_exactly_the_entries_of_the_index_gives_no_tester_set() {
        let keys = crate::seed_trust_tester::TESTER_ROOT_KEYS;
        let threshold = crate::seed_trust_tester::TESTER_ROOT_THRESHOLD;
        let lock = crate::bundled_files_tester::LOCK;
        let index = compiled_index();
        let entries: CatalogueIndex =
            serde_json::from_slice(index).expect("the compiled index is readable");

        let whole = pinned_set(keys, threshold, lock, index);
        assert!(
            whole.is_some(),
            "the control: the compiled lock and index make a set"
        );
        let whole = whole.expect("a set");
        assert_eq!(
            whole.pin(),
            &TesterPin::from_index(&entries),
            "the pin is made from the entries of the index"
        );
        assert_eq!(
            whole.keys().len(),
            keys.len(),
            "the set holds the file's keys"
        );
        assert_eq!(
            whole.threshold(),
            threshold,
            "the set holds the file's threshold"
        );

        let without_a_package = edited_lock(|lock| {
            lock["packages"]
                .as_array_mut()
                .expect("the lock's packages")
                .pop();
        });
        assert!(
            pinned_set(keys, threshold, &without_a_package, index).is_none(),
            "a lock that lacks the package of an entry gives the build no tester set"
        );
        let with_another_package = edited_lock(|lock| {
            let packages = lock["packages"]
                .as_array_mut()
                .expect("the lock's packages");
            let mut other = packages[0].clone();
            other["plugin_id"] = "kalareach/other".into();
            packages.push(other);
        });
        assert!(
            pinned_set(keys, threshold, &with_another_package, index).is_none(),
            "a lock that names a package the index does not hold gives the build no tester set"
        );
        let with_a_package_twice = edited_lock(|lock| {
            let packages = lock["packages"]
                .as_array_mut()
                .expect("the lock's packages");
            let again = packages[0].clone();
            packages.push(again);
        });
        assert!(
            pinned_set(keys, threshold, &with_a_package_twice, index).is_none(),
            "a lock that names a package twice gives the build no tester set"
        );
        let with_one_package_twice_and_the_other_lacking = edited_lock(|lock| {
            let packages = lock["packages"]
                .as_array_mut()
                .expect("the lock's packages");
            packages[1] = packages[0].clone();
        });
        assert!(
            pinned_set(
                keys,
                threshold,
                &with_one_package_twice_and_the_other_lacking,
                index
            )
            .is_none(),
            "a lock that names one package twice and lacks the other gives the build no tester set"
        );
        let another_version = edited_lock(|lock| {
            lock["packages"][0]["version"] = "9.9.9".into();
        });
        assert!(
            pinned_set(keys, threshold, &another_version, index).is_none(),
            "a lock at another version than the index's gives the build no tester set"
        );
        let another_digest = edited_lock(|lock| {
            let first = lock["packages"][0]["manifest"]["digest"].clone();
            lock["packages"][1]["manifest"]["digest"] = first;
        });
        assert!(
            pinned_set(keys, threshold, &another_digest, index).is_none(),
            "a lock at another manifest digest than the index's gives the build no tester set"
        );
        assert!(
            pinned_set(keys, threshold, b"{}", index).is_none(),
            "a lock that cannot be read gives the build no tester set"
        );
        assert!(
            pinned_set(keys, threshold, lock, b"{}").is_none(),
            "an index that cannot be read gives the build no tester set"
        );
        assert!(
            pinned_set(&[], threshold, lock, index).is_none(),
            "a file that names no key gives the build no tester set"
        );

        let mut empty: serde_json::Value =
            serde_json::from_slice(index).expect("the compiled index is a document");
        empty["entries"] = serde_json::Value::Array(Vec::new());
        let empty = serde_json::to_vec(&empty).expect("a document renders");
        let unlocked = edited_lock(|lock| {
            lock["packages"] = serde_json::Value::Array(Vec::new());
        });
        assert!(
            pinned_set(keys, threshold, &unlocked, &empty).is_none(),
            "an index with no entry pins nothing, so the build has no tester set"
        );
    }

    /// The compiled index's bytes with `edit` applied to its document.
    fn edited_index(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut document: serde_json::Value =
            serde_json::from_slice(compiled_index()).expect("the compiled index is a document");
        edit(&mut document);
        serde_json::to_vec(&document).expect("a document renders")
    }

    /// Adds a second copy of the member `at` of the array `field` of `document`.
    fn name_twice(document: &mut serde_json::Value, field: &str, at: usize) {
        let members = document[field]
            .as_array_mut()
            .expect("the document's array");
        let copy = members[at].clone();
        members.push(copy);
    }

    /// Whether the lock and the index are both documents that the product reads, each with three
    /// members.
    fn both_read_with_three(lock: &[u8], index: &[u8]) -> bool {
        let lock = kr_plugin_sdk::bundle::BundleLock::from_slice(lock, "a lock under test");
        let index = serde_json::from_slice::<CatalogueIndex>(index);
        matches!(
            (lock, index),
            (Ok(lock), Ok(index)) if lock.packages.len() == 3 && index.entries.len() == 3
        )
    }

    /// A package that the lock names twice gives no set, though an index that holds a package twice
    /// as well meets the count of the lock and every comparison of the lock with the index.
    #[test]
    fn a_lock_that_names_a_package_twice_gives_no_tester_set_beside_an_index_that_does_too() {
        let keys = crate::seed_trust_tester::TESTER_ROOT_KEYS;
        let threshold = crate::seed_trust_tester::TESTER_ROOT_THRESHOLD;
        assert!(
            pinned_set(
                keys,
                threshold,
                crate::bundled_files_tester::LOCK,
                compiled_index()
            )
            .is_some(),
            "the control: the compiled lock and index make a set"
        );

        let lock = edited_lock(|lock| name_twice(lock, "packages", 1));
        let index = edited_index(|index| name_twice(index, "entries", 1));
        assert!(
            both_read_with_three(&lock, &index),
            "the doubled lock and the doubled index are documents that the product reads"
        );
        assert!(
            pinned_set(keys, threshold, &lock, &index).is_none(),
            "a lock that names a package twice gives the build no tester set, whatever the index holds"
        );
    }

    /// An entry that the index holds twice gives no set, though a lock that names a package twice as
    /// well meets the count of the index and every comparison of the index with the lock.
    #[test]
    fn an_index_with_an_entry_twice_gives_no_tester_set_beside_a_lock_that_names_it_twice_too() {
        let keys = crate::seed_trust_tester::TESTER_ROOT_KEYS;
        let threshold = crate::seed_trust_tester::TESTER_ROOT_THRESHOLD;
        assert!(
            pinned_set(
                keys,
                threshold,
                crate::bundled_files_tester::LOCK,
                compiled_index()
            )
            .is_some(),
            "the control: the compiled lock and index make a set"
        );

        let lock = edited_lock(|lock| name_twice(lock, "packages", 0));
        let index = edited_index(|index| name_twice(index, "entries", 0));
        assert!(
            both_read_with_three(&lock, &index),
            "the doubled lock and the doubled index are documents that the product reads"
        );
        assert!(
            pinned_set(keys, threshold, &lock, &index).is_none(),
            "an index that holds an entry twice gives the build no tester set, whatever the lock names"
        );
    }

    /// An index that holds one package twice and a lock that names the other twice have the same
    /// count, and each of them names the packages of the other: the comparisons that take the first
    /// match on each side pass them, and the build trusts a lock and an index that are not one set.
    #[test]
    fn an_index_and_a_lock_that_double_different_packages_give_no_tester_set() {
        let keys = crate::seed_trust_tester::TESTER_ROOT_KEYS;
        let threshold = crate::seed_trust_tester::TESTER_ROOT_THRESHOLD;
        assert!(
            pinned_set(
                keys,
                threshold,
                crate::bundled_files_tester::LOCK,
                compiled_index()
            )
            .is_some(),
            "the control: the compiled lock and index make a set"
        );

        let lock = edited_lock(|lock| name_twice(lock, "packages", 1));
        let index = edited_index(|index| name_twice(index, "entries", 0));
        assert!(
            both_read_with_three(&lock, &index),
            "the crossed lock and index are documents that the product reads"
        );
        assert!(
            pinned_set(keys, threshold, &lock, &index).is_none(),
            "a lock and an index that each hold another package twice give the build no tester set"
        );
    }
}
