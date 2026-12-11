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
use crate::seed::{LEFT_TESTER, Permitted, SEEDED, SeedTrust, root_role};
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

/// The root key identifiers a build with the feature trusts as the tester root. Empty until the
/// tester root exists; a build without the feature has no such list.
#[cfg(feature = "tester-trust")]
const TESTER_ROOT_KEYS: &[&str] = &[];

/// The signatures of those keys a tester root has to carry.
#[cfg(feature = "tester-trust")]
const TESTER_ROOT_THRESHOLD: u64 = 1;

/// What a build with the feature knows of the tester catalogue, or nothing.
#[cfg(feature = "tester-trust")]
pub(crate) fn compiled() -> Option<TesterSet> {
    let keys: Vec<String> = TESTER_ROOT_KEYS
        .iter()
        .map(|key| (*key).to_owned())
        .collect();
    (!keys.is_empty())
        .then(|| TesterSet::new(keys, TESTER_ROOT_THRESHOLD, TesterPin::new(Vec::new())))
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
    fn named(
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
    /// The seed made no record of it: the owner's own enrolment, or one whose record is gone.
    Owner,
    /// The seed made it under a root of the production or development set.
    Seeded,
    /// The seed made it under the tester root, and the record says so.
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
    Ok(
        match records.setting(&format!("{SEEDED}{key}"))?.as_deref() {
            None if records.setting(&format!("{LEFT_TESTER}{key}"))?.is_some() => Origin::Tester,
            None => Origin::Owner,
            Some(MARK) => Origin::Tester,
            Some(_) => Origin::Seeded,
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
/// every seeded one, neither of which reads the enrolment's own record to say so.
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
    // Nothing of the enrolment's own record is read where the answer does not depend on its root:
    // the owner's enrolment, and a seeded one in a build with no tester set, as before the mark;
    // and a tester one in a build with no tester set, which no record makes honoured.
    if origin == Origin::Owner || (origin == Origin::Seeded && trust.tester().is_none()) {
        return Ok(true);
    }
    if origin == Origin::Tester && trust.tester().is_none() {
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
        Origin::Tester => trust.permits_tester(root),
        Origin::Seeded => trust.permit_met(root, Met::Rotation).is_ok(),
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
    for prefix in [SEEDED, LEFT_TESTER] {
        for (name, _) in records.settings_with_prefix(prefix)? {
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
    if origin(records, key)? != Origin::Tester {
        return Ok(());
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
    use super::compiled;

    /// A cut that compiles tester keys compiles the pin of the packages they may sign with them: a
    /// set with keys and no packages refuses every tester package. This holds while no key is
    /// compiled, and fails the day a cut adds keys without the pin.
    #[test]
    fn a_compiled_tester_set_with_keys_names_the_packages_its_root_may_sign() {
        if let Some(set) = compiled() {
            assert!(!set.keys().is_empty());
            assert!(
                !set.pin().packages().is_empty(),
                "the compiled keys come with the compiled pin"
            );
        }
    }
}
