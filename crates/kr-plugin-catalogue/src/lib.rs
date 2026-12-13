//! Repository sync, the catalogue and what a host installs from it.
//!
//! The host synchronises the **complete signed catalogue metadata snapshot**: compact
//! descriptions, declarative match rules, capability declarations and immutable payload hashes and
//! sizes. Everything a person searches, everything a rule matches against and everything a
//! decision needs is in that snapshot, so catalogue search works with no network at all. Payloads
//! stay behind their content hashes until something explicitly asks for them.
//!
//! This crate verifies, stores and fetches, and it hosts no component. The control daemon links it
//! to serve the catalogue and plugin methods, and neither the daemon nor a session's worker links a
//! Wasm engine, so a component runs only in the plugin runtime's own process.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`repository`] | Enrolment: the adopted root, the budgets, the ceiling and what needs the owner's confirmation |
//! | [`trust`] | The Update Framework client, delegation scope and depth, rollback and expiry |
//! | [`budget`] | The declared and actual accounting, and the refusal that names its resource |
//! | [`db`] | The catalogue's records and receipts, and the one place they change |
//! | [`authority`] | The admission a change runs under, asked again where the change becomes durable |
//! | [`store`] | The files: indexes, payloads and packages, each named by what it holds |
//! | [`extract`] | What a package may contain, checked before a fetch and again before an activation |
//! | [`ceiling`] | Which decision each capability needs, and what an upgrade may not widen |
//! | [`search`] | Offline search and the match index activation reads |
//! | [`install`] | Installed packages, and what a reclaim keeps for them |
//! | [`admission`] | What new bindings may use, and what each live release is now |
//! | [`platform`] | Which platform this host is, as a package names platforms |
//! | [`evidence`] | The capability evidence a catalogue contributes, and what a qualification may not do |
//! | [`broker`] | What the catalogue needs from the trusted broker, as a trait |
//!
//! # When a payload is fetched
//!
//! Three reasons, and no others: an explicit install, an explicit enable, and an activation for a
//! package that is already installed and enabled here. Anything else reading an uncached payload
//! gets `PACKAGE_UNAVAILABLE_OFFLINE`, which is the answer section 11 asks for. A host that
//! invented an enabled capability instead would be telling somebody an action will work when the
//! bytes that would perform it are not here.
//!
//! The full-offline-mirror setting is the one way to fetch everything: it is explicit, it runs
//! inside the repository's approved budget, and it replaces unconditional executable and asset
//! download as a sync strategy rather than replacing the complete-catalogue rule.
//!
//! # How a change becomes durable
//!
//! Every change is one transaction of the catalogue's database, and it reads what it changes inside
//! that transaction, so two catalogues on one directory, or two requests on one catalogue, never
//! overwrite each other's work. The transaction runs inside the admitting [`Authority`]'s commit,
//! so the admission is standing at the moment the change becomes durable rather than only when the
//! request arrived. Where the caller keeps a receipt for the action, the same transaction records
//! the result the action answered with.
//!
//! # What survives an interruption
//!
//! Index activation is atomic after the metadata verifies, and each package's activation is
//! atomic after all of its payloads verify, independently of the index. An interrupted index or
//! payload fetch therefore leaves the previous valid index and the installed package usable.

pub mod admission;
pub mod authority;
pub mod broker;
pub mod budget;
pub mod ceiling;
pub mod db;
pub mod error;
pub mod evidence;
pub mod extract;
pub mod install;
pub mod platform;
pub mod repository;
pub mod search;
pub mod seed;
pub mod setup;
pub mod store;
pub mod tester;
pub mod transport;
pub mod trust;

// The generated files are written by `scripts/sync-bundled-plugins.sh`, which `--verify` checks
// them against, so the formatter leaves them as the script wrote them. A build with the feature
// `tester-trust` compiles the tester flavour's two and not the development generation, and any
// other build compiles the development generation and holds neither the tester root's key
// identifier nor the tester bundle.
/// The development generation compiled into the host.
#[cfg(not(feature = "tester-trust"))]
#[rustfmt::skip]
mod bundled_files;
/// The tester generation, compiled in wherever the feature is on, with a tester set or without.
#[cfg(feature = "tester-trust")]
#[rustfmt::skip]
mod bundled_files_tester;
mod publisher;
/// The trust a build commits.
#[rustfmt::skip]
mod seed_trust;
/// The trust of the tester set, compiled in wherever the feature is on, with a tester set or
/// without.
#[cfg(feature = "tester-trust")]
#[rustfmt::skip]
mod seed_trust_tester;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::catalogue::{CatalogueIndex, IndexEntry};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::package::MANIFEST_FILE;
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::ids::{EnvironmentId, RepositoryGeneration};

pub use crate::admission::{
    AdmissionPlan, Admissions, AdmittedComponent, AdmittedPackage, LiveRelease, NotAdmitted,
    NotAdmittedReason, PACKAGES_ROOT, ReleaseOrigin, ReleaseState, UnreadIndex,
};
pub use crate::authority::{Authority, Committed, Effect, Failure, Owner, Recording};
pub use crate::broker::{BrokerBridge, LivePackages, UnboundBroker};
pub use crate::budget::{
    BudgetLedger, Limits, LimitsInForce, PackageLimits, Resource, ResourceLimit, Retained, Stage,
};
pub use crate::ceiling::{
    CapabilityDecision, GrantRequirement, InstallationGrant, capability_from_str,
};
pub use crate::db::{
    ActiveGeneration, Claimed, Durability, Enrolled, KeptGeneration, ReceiptClaim, ReceiptKey,
    ReceiptRecord,
};
pub use crate::error::{CatalogueError, CatalogueResult};
pub use crate::install::{DisablePolicy, Installation};
pub use crate::platform::{HostPlatform, Unsupported, this_host};
pub use crate::repository::{
    CapabilityCeiling, Enrolment, EnrolmentKey, RepositoryId, RepositoryKind,
};
pub use crate::search::{MatchIndex, Observation};
#[cfg(any(test, feature = "testing"))]
pub use crate::seed::SeedPoint;
pub use crate::seed::{
    Permitted, Refusal, SeedBundle, SeedOutcome, SeedTrust, permitted as permitted_root,
};
pub use crate::store::{HeldPackage, PackageCheck, ReadyPackage, Store};
pub use crate::trust::{MetadataVersions, VerifiedGeneration};

use crate::authority::committed;

/// The suite's own generations, signed in memory, for the tests that reach inside a publication.
///
/// These tests use a few of the suite's helpers; the suite itself uses the rest, and is where a
/// helper nothing calls is reported.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod test_support;

/// The suite names this crate by its name, as every other user of it does.
#[cfg(test)]
extern crate self as kr_plugin_catalogue;
use crate::db::{Changes, Db, Records};
use crate::store::StoreLock;
use crate::trust::{PACKAGE_PREFIX, TargetRecord};

/// How many times a read that met a sync is made before its failure is the answer.
const READ_ATTEMPTS: u32 = 4;

/// Why a payload is being fetched.
///
/// Section 11 names the three reasons that fetch a payload by content hash. They are an
/// enumeration rather than a boolean because the refusal has to say which one was missing: a
/// caller that asked for an activation of something not installed here is told that, not told the
/// repository is unreachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchReason {
    /// The owner asked for this package to be installed.
    ExplicitInstall,
    /// The owner asked for an installed package to be enabled.
    ExplicitEnable,
    /// A matching application started and the package is already installed and enabled here.
    AuthorisedActivation,
    /// The repository's full-offline-mirror setting is on.
    FullOfflineMirror,
}

impl FetchReason {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitInstall => "explicit_install",
            Self::ExplicitEnable => "explicit_enable",
            Self::AuthorisedActivation => "authorised_activation",
            Self::FullOfflineMirror => "full_offline_mirror",
        }
    }
}

/// Where a sync reads a generation from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Via<'a> {
    /// The repository, over the transport its host built: expiry is enforced and an address that
    /// cannot be reached is a refusal.
    Repository,
    /// The generation compiled into the host, over a transport made of its bytes: no network is
    /// asked, the metadata's expiry is waived (the host reports it by its own reading), and only
    /// the enrolment the seed made is synchronised.
    Bundle(&'a SeedBundle),
}

/// Why a payload is being fetched: one of the reasons section 11 names, or the seed's own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Why<'a> {
    /// One of the three reasons section 11 names, and the mirror.
    Reason(FetchReason),
    /// The seed installs a package it carries, from the bytes it carries.
    Seed(&'a SeedBundle),
}

impl Why<'_> {
    const fn as_str(&self) -> &'static str {
        match self {
            Self::Reason(reason) => reason.as_str(),
            Self::Seed(_) => "bundled_seed",
        }
    }
}

/// What one sync did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncOutcome {
    /// The generation now active.
    pub generation: RepositoryGeneration,
    /// How many entries its index carries.
    pub entries: usize,
    /// How many bytes the index is.
    pub index_bytes: u64,
    /// How many payloads a full mirror fetched, where the setting is on.
    pub mirrored_payloads: usize,
    /// The delegations the generation carries, by role and publisher.
    pub delegations: Vec<(String, String)>,
}

/// One enrolled repository, as a caller is told about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryView {
    /// What was enrolled.
    pub enrolment: Enrolment,
    /// Which generation it is on, where it has one.
    pub active: Option<ActiveGeneration>,
}

/// One installed package, as a caller is told about it.
///
/// How many bindings hold it is not the catalogue's to say: the workers' own records are the one
/// account of what is bound, and a caller that counts asks them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallationView {
    /// What the catalogue holds for it.
    pub installation: Installation,
    /// Whether the release it is on is revoked in its repository's current generation. False where
    /// that index cannot be read: nothing is known of it then.
    pub revoked: bool,
    /// What each capability it asks for needs, and whether it has it.
    pub decisions: Vec<CapabilityDecision>,
    /// Why this host cannot say whether the release is revoked, in words that name the cause, where
    /// the index of its repository's current generation cannot be read.
    pub index_unreadable: Option<String>,
}

/// What one change did, handed to the caller's settlement inside the change's own transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transition {
    /// A repository was enrolled.
    Enrolled(RepositoryView),
    /// An enrolment's settings changed.
    Updated(RepositoryView),
    /// A repository verified and activated a generation.
    Synced {
        /// The repository as it now is.
        repository: RepositoryView,
        /// What the sync did.
        outcome: SyncOutcome,
    },
    /// A repository was pinned to a generation, or unpinned.
    Pinned(RepositoryView),
    /// A repository was removed.
    Removed {
        /// The repository that was removed.
        enrolment: Enrolment,
        /// The packages installed from it, which stay installed.
        installed: Vec<PluginId>,
    },
    /// A package was installed.
    Installed(InstallationView),
    /// An installation was enabled, disabled, pinned, unpinned or granted.
    Changed(InstallationView),
    /// An installation was removed.
    Uninstalled {
        /// The package.
        plugin_id: PluginId,
        /// How many live bindings the workers reported holding it at the admission revision the
        /// removal committed after, which are the bindings told to end; `None` when that is not
        /// known, because a worker had not answered or another change committed in between.
        affected_bindings: Option<u64>,
    },
    /// The administrator's disable policy changed.
    PolicyChanged(DisablePolicy),
    /// The seed recorded a decision of its own and changed nothing a binding can see.
    SeedRecorded,
}

impl Transition {
    /// Returns true when a change of this kind can alter what is admitted: which packages new
    /// bindings may use, or the state of a release a live binding holds.
    ///
    /// Enrolling a repository and changing an enrolment's settings do neither: an installation
    /// keeps the ceiling it was installed under, and a generation is what a sync activates.
    #[must_use]
    pub const fn alters_admissions(&self) -> bool {
        match self {
            Self::Enrolled(_) | Self::Updated(_) | Self::SeedRecorded => false,
            Self::Synced { .. }
            | Self::Pinned(_)
            | Self::Removed { .. }
            | Self::Installed(_)
            | Self::Changed(_)
            | Self::Uninstalled { .. }
            | Self::PolicyChanged(_) => true,
        }
    }
}

/// How a caller that keeps a receipt settles it in the change's own transaction.
pub struct Settlement<'a> {
    key: ReceiptKey,
    now_ms: u64,
    render: &'a mut (dyn FnMut(&Transition) -> CatalogueResult<Vec<u8>> + Send),
}

/// What one catalogue change carries: the admission it runs under and, where the caller keeps
/// one, the receipt it settles.
pub struct Change<'a> {
    authority: &'a dyn Authority,
    settlement: Option<Settlement<'a>>,
}

impl<'a> Change<'a> {
    /// A change under `authority`, with no receipt to settle.
    #[must_use]
    pub fn new(authority: &'a dyn Authority) -> Self {
        Self {
            authority,
            settlement: None,
        }
    }

    /// A change under `authority` that settles the claimed receipt `key` as applied, with the
    /// result `render` makes from what the change did.
    ///
    /// The result is made inside the change's transaction and recorded there, so the effect and
    /// the answer it gave commit together or not at all.
    #[must_use]
    pub fn settling(
        authority: &'a dyn Authority,
        key: ReceiptKey,
        now_ms: u64,
        render: &'a mut (dyn FnMut(&Transition) -> CatalogueResult<Vec<u8>> + Send),
    ) -> Self {
        Self {
            authority,
            settlement: Some(Settlement {
                key,
                now_ms,
                render,
            }),
        }
    }

    /// Returns the authority this change runs under.
    #[must_use]
    pub fn authority(&self) -> &'a dyn Authority {
        self.authority
    }
}

/// The host's catalogue.
#[derive(Debug)]
pub struct Catalogue {
    root: PathBuf,
    // Only the controller knows which environment owns the whole database and its receipts.
    environment: Option<EnvironmentId>,
    db: Db,
    fetches_network: bool,
    broker: Arc<dyn BrokerBridge>,
    transport: Arc<dyn tough::Transport + Send + Sync>,
    /// The limits in force, read at every use: every package's, and what one synchronisation may
    /// transfer.
    limits: LimitsInForce,
    /// The adapters an organisation's policy allows, where one applies; every adapter the host
    /// qualifies where none does. It is not kept in the records: the host that holds the policy
    /// puts it in force again when it starts, before the first admission round.
    allowed_adapters: Option<BTreeSet<PluginId>>,
    /// The generation compiled into the host, where the host has given it: payloads an accepted
    /// generation pins by digest are served from its bytes when they are not cached.
    embedded: Option<SeedBundle>,
    /// What this build trusts, which decides what stands of an enrolment the seed made and which
    /// repositories are never synchronised.
    trust: SeedTrust,
    /// Where a test stops the next seed.
    #[cfg(any(test, feature = "testing"))]
    seed_stop: Option<seed::SeedPoint>,
    #[cfg(test)]
    before_seed_commit: Option<fn(&Path, EnvironmentId, &PluginId)>,
}

impl Catalogue {
    /// Opens the catalogue under `root`, with no broker bound, fetching its repositories through
    /// `transport`.
    ///
    /// The transport is its host's: a host builds it with its own trust and the proxy its
    /// configuration selects ([`transport::RepositoryTransport`]), and a test hands in one of its
    /// own.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the directory or its database cannot be
    /// opened, or an earlier removal cannot be recorded. Returns
    /// [`CatalogueError::PublicationUncertain`] if the recovery commit cannot be confirmed.
    pub fn open(
        root: &Path,
        transport: Arc<dyn tough::Transport + Send + Sync>,
    ) -> CatalogueResult<Self> {
        Self::with_broker(root, Arc::new(UnboundBroker), transport)
    }

    /// Opens the catalogue under `root`, against one broker, fetching its repositories through
    /// `transport`.
    ///
    /// What an earlier daemon enrolled and installed is still enrolled and installed: it is in the
    /// database, which is read where it is needed rather than copied into memory here.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the directory or its database cannot be
    /// opened, an earlier removal cannot be recorded, or `root` is a link or not a directory.
    /// Returns [`CatalogueError::PublicationUncertain`] if the recovery commit cannot be confirmed.
    pub fn with_broker(
        root: &Path,
        broker: Arc<dyn BrokerBridge>,
        transport: Arc<dyn tough::Transport + Send + Sync>,
    ) -> CatalogueResult<Self> {
        Self::open_store(root, broker, transport, None)
    }

    /// Opens the environment's catalogue while the controller holds the singleton lock.
    ///
    /// # Errors
    ///
    /// Returns the same storage errors as [Self::with_broker].
    pub fn open_environment(
        root: &Path,
        broker: Arc<dyn BrokerBridge>,
        transport: Arc<dyn tough::Transport + Send + Sync>,
        environment: EnvironmentId,
        state_root: &Path,
    ) -> CatalogueResult<Self> {
        Self::open_store(root, broker, transport, Some((environment, state_root)))
    }

    fn open_store(
        root: &Path,
        broker: Arc<dyn BrokerBridge>,
        transport: Arc<dyn tough::Transport + Send + Sync>,
        allocation: Option<(EnvironmentId, &Path)>,
    ) -> CatalogueResult<Self> {
        let root = store::normal(root);
        std::fs::create_dir_all(&root).map_err(|source| CatalogueError::storage(&root, &source))?;
        // The records are written here and every repository's files under here, so a directory
        // that is a link is refused before anything is written through it.
        store::check_own(&root)?;
        let environment = allocation.map(|(id, _)| id);
        let mut db = Db::open_reading_through(&root, db::SCHEMA_VERSION, allocation)?;
        db.recover_uninstalls(environment)?;
        Ok(Self {
            db,
            environment,
            root,
            fetches_network: true,
            broker,
            transport,
            limits: LimitsInForce::default(),
            allowed_adapters: None,
            embedded: None,
            trust: SeedTrust::compiled(),
            #[cfg(any(test, feature = "testing"))]
            seed_stop: None,
            #[cfg(test)]
            before_seed_commit: None,
        })
    }

    /// Makes this catalogue read the trust a test names where it reads this build's own.
    #[cfg(any(test, feature = "testing"))]
    pub fn trust_as(&mut self, trust: SeedTrust) {
        self.trust = trust;
    }

    /// Refuses what `what` names where the enrolment is the tester catalogue's, before anything
    /// else of it is decided.
    fn refuse_for_tester(&self, key: &EnrolmentKey, what: &str) -> CatalogueResult<()> {
        self.db
            .read(|records| tester::refuse(&self.trust, records, key, what))
    }

    /// Makes the admission revision follow what this build honours. The enrolments the seed made
    /// that this build does not honour are recorded as a list; where the list differs from the one
    /// recorded, the new one is recorded and the revision rises in the same commit, so that a
    /// worker that outlived the last daemon is sent the admissions again. Where no enrolment is
    /// left out and none was, nothing is written.
    ///
    /// Runs before the first admission and before any seed, because a seed can end before it reads
    /// the old state.
    ///
    /// # Errors
    ///
    /// Returns what the authority refused, and [`CatalogueError::StorageUnavailable`] when the
    /// records cannot be read or written.
    pub fn settle_tester_standing(&mut self, authority: &dyn Authority) -> CatalogueResult<bool> {
        const RECORD: &str = "tester_standing";
        let trust = self.trust.clone();
        let (now, recorded) = self.db.read(|records| {
            Ok((
                tester::dishonoured(&trust, records)?.join(","),
                records.setting(RECORD)?.unwrap_or_default(),
            ))
        })?;
        if now == recorded {
            return Ok(false);
        }
        committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(authority),
            |changes| {
                if now.is_empty() {
                    changes.delete_setting(RECORD)?;
                } else {
                    changes.put_setting(RECORD, &now)?;
                }
                changes.raise_admission_revision()?;
                Ok(((), Transition::SeedRecorded))
            },
        )?;
        Ok(true)
    }

    /// A build without a tester set can continue after a failed settlement only
    /// when the store rules out tester standing, including orphaned records.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the format cannot be read.
    pub fn holds_no_tester_standing(&self) -> CatalogueResult<bool> {
        if self.trust.tester().is_some() {
            return Ok(false);
        }
        self.db.read(|records| {
            let unmarked = match records.format()? {
                db::SCHEMA_VERSION => records.unmarked_history()?,
                version => version < db::MARKED_SCHEMA_VERSION,
            };
            if !unmarked
                || !records.setting_names(seed::TESTER_ORIGIN)?.is_empty()
                || !records.setting_names(seed::LEFT_TESTER)?.is_empty()
            {
                return Ok(false);
            }
            for prefix in [seed::REMOVED, seed::PROVENANCE] {
                for name in records.setting_names(prefix)? {
                    let key = &name[prefix.len()..];
                    if !records.has_setting(&format!("{}{key}", seed::SEEDED))? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })
    }

    /// Whether the seed made the enrolment under the tester root: the mark, read in every build.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn is_tester_enrolment(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.db
            .read(|records| Ok(tester::origin(records, key)? == tester::Origin::Tester))
    }

    /// Whether this build honours the enrolment named `id`: false where admission leaves out every
    /// release that came through it (the tester catalogue read by a build that does not trust it).
    /// True for an enrolment the owner made and for one that is not enrolled.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn honours_enrolment(&self, id: &RepositoryId) -> CatalogueResult<bool> {
        self.db.read(|records| {
            let Some(enrolled) = records.enrolment(id)? else {
                return Ok(true);
            };
            tester::honours(&self.trust, records, &enrolled.key)
        })
    }

    /// Whether the enrolment named `id` is the tester catalogue's, the one whose repository sync is
    /// refused: it has the tester mark, or its present root names a key of the tester set this
    /// build knows. False for an enrolment that has neither (the owner's own, the shipped
    /// catalogue) and for one that is not enrolled; an enrolment the owner made whose root names
    /// such a key is the tester catalogue's.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn is_the_tester_catalogue(&self, id: &RepositoryId) -> CatalogueResult<bool> {
        self.db.read(|records| {
            let Some(enrolled) = records.enrolment(id)? else {
                return Ok(false);
            };
            tester::bound_to_the_tester_catalogue(&self.trust, records, &enrolled.key)
        })
    }

    /// Whether a start of a newer build, which carries a newer generation of the tester catalogue,
    /// replaces the generation of the enrolment named `id`: the seed made the enrolment under the
    /// tester root (it has the mark) and nothing pins it to a generation. False for an enrolment
    /// the owner made, even where its root names a key of the tester set, which the seed does not
    /// manage; false for a pinned one, whose newer bundle the seed skips; false for one that is not
    /// enrolled.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn is_updated_by_the_seed(&self, id: &RepositoryId) -> CatalogueResult<bool> {
        self.db.read(|records| {
            let Some(enrolled) = records.enrolment(id)? else {
                return Ok(false);
            };
            Ok(enrolled.enrolment.pinned_generation.is_none()
                && tester::origin(records, &enrolled.key)? == tester::Origin::Tester
                && seed::consistent_seed(records, &enrolled)?)
        })
    }

    /// Replaces the transport repositories are fetched through.
    pub fn set_transport(&mut self, transport: Arc<dyn tough::Transport + Send + Sync>) {
        self.transport = transport;
        self.fetches_network = true;
    }

    /// Sets whether this host may fetch a repository over the network.
    pub fn set_fetches_network(&mut self, fetches_network: bool) {
        self.fetches_network = fetches_network;
    }

    /// Returns true when this host can fetch a repository over the network.
    #[must_use]
    pub const fn fetches_network(&self) -> bool {
        self.fetches_network
    }

    /// Returns this host's root directory for the catalogue.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the durability the catalogue's records are written with.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the settings cannot be read.
    pub fn durability(&self) -> CatalogueResult<Durability> {
        self.db.durability()
    }

    /// Refuses a repository this host's transport cannot fetch.
    fn check_reachable(&self, enrolment: &Enrolment) -> CatalogueResult<()> {
        let scheme = enrolment.metadata_url.scheme();
        if scheme == "file" {
            return Ok(());
        }
        if self.fetches_network && (scheme == "http" || scheme == "https") {
            return Ok(());
        }
        Err(CatalogueError::UnavailableOffline {
            detail: format!(
                "{} is at {}, and this host has no network transport for a repository; enrol a \
                 local mirror of it instead",
                enrolment.id, enrolment.metadata_url
            ),
        })
    }

    /// Refuses a read of the bundled generation for an enrolment the seed did not make.
    fn require_seeded(&self, key: &EnrolmentKey) -> CatalogueResult<()> {
        self.db.read(|records| require_seeded_in(records, key))
    }

    // -----------------------------------------------------------------------------------------
    // Reads
    // -----------------------------------------------------------------------------------------

    /// Returns one enrolled repository with its identity and generation.
    fn enrolled(&self, id: &RepositoryId) -> CatalogueResult<Enrolled> {
        self.db
            .read(|records| records.enrolment(id))?
            .ok_or_else(|| not_enrolled(id))
    }

    /// Takes one enrolment's store lock, then reads the enrolment again under it.
    ///
    /// An enrolment read before the wait can be out of date once the lock is held: a sync in
    /// another process may have moved the repository on to a generation that no longer keeps the
    /// one read before, or removed it. What an operation relies on is read as it is once the lock
    /// is held.
    fn locked(&self, enrolled: &Enrolled) -> CatalogueResult<(Store, StoreLock, Enrolled)> {
        let store = Store::open(&self.root, &enrolled.key)?;
        let lock = store.lock()?;
        let current = self
            .db
            .read(|records| records.enrolment_by_key(&enrolled.key))?
            .ok_or_else(|| CatalogueError::NotFound {
                detail: format!(
                    "{} was removed while this waited for it",
                    enrolled.enrolment.id
                ),
            })?;
        Ok((store, lock, current))
    }

    /// Returns every enrolled repository, in a stable order.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn repositories(&self) -> CatalogueResult<Vec<Enrolment>> {
        Ok(self
            .db
            .read(|records| records.enrolments())?
            .into_iter()
            .map(|enrolled| enrolled.enrolment)
            .collect())
    }

    /// Returns every enrolled repository with the generation it is on.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn repository_views(&self) -> CatalogueResult<Vec<RepositoryView>> {
        Ok(self
            .db
            .read(|records| records.enrolments())?
            .into_iter()
            .map(repository_view)
            .collect())
    }

    /// Returns one enrolled repository, where it is enrolled.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn repository(&self, id: &RepositoryId) -> CatalogueResult<Option<Enrolment>> {
        Ok(self
            .db
            .read(|records| records.enrolment(id))?
            .map(|enrolled| enrolled.enrolment))
    }

    /// Returns which generation one repository is on, where it has one.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled, and
    /// [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn active(&self, id: &RepositoryId) -> CatalogueResult<Option<ActiveGeneration>> {
        Ok(self.enrolled(id)?.active)
    }

    /// Returns the directory of one enrolled repository.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled.
    pub fn store(&self, id: &RepositoryId) -> CatalogueResult<Store> {
        Ok(Store::at(&self.root, &self.enrolled(id)?.key))
    }

    /// Returns the directory an installed package's files live in, enrolled or not.
    #[must_use]
    pub fn store_of(&self, installation: &Installation) -> Store {
        Store::at(&self.root, &installation.enrolment)
    }

    /// Reads one repository's active index, offline.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled or has no
    /// activated generation.
    pub fn index(&self, id: &RepositoryId) -> CatalogueResult<CatalogueIndex> {
        self.current_index(id)?
            .ok_or_else(|| CatalogueError::NotFound {
                detail: format!("{id} has no activated generation yet"),
            })
    }

    /// Reads one repository's active index where it has one, offline.
    ///
    /// `None` is an answer: the repository is not enrolled, or it has no activated generation
    /// yet. A record or an index this host cannot read is not that answer, and is returned as
    /// the failure it is, so nobody concludes from a disk error that a catalogue is empty.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record or the index cannot be read,
    /// and [`CatalogueError::Integrity`] when the index is not the one its generation names.
    pub fn current_index(&self, id: &RepositoryId) -> CatalogueResult<Option<CatalogueIndex>> {
        self.read_kept(|records| {
            let Some(enrolled) = records.enrolment(id)? else {
                return Ok(None);
            };
            let Some(active) = enrolled.active else {
                return Ok(None);
            };
            Store::at(&self.root, &enrolled.key)
                .index(&active)
                .map(Some)
        })
    }

    /// Reads what depends on the index documents repositories keep, and reads again where the read
    /// failed while a repository stopped keeping a generation.
    ///
    /// A sync removes an index document only after the commit that stops naming it, and a read
    /// takes its records from one moment: records read just before that commit can name a document
    /// the sync then removes before the read opens it. The records read again name what is kept
    /// now. A read that fails while nothing it could have named was removed fails as it is, and one
    /// that keeps meeting syncs gives up after a few attempts rather than chasing them.
    fn read_kept<T>(
        &self,
        read: impl Fn(&Records<'_>) -> CatalogueResult<T>,
    ) -> CatalogueResult<T> {
        self.read_kept_again(read, |_| false)
    }

    /// Reads as [`Self::read_kept`] does, and reads again, on the same bound, while `again` says
    /// that what was read is not whole and a sync has moved on since: a read that stays not whole
    /// is returned as it is.
    fn read_kept_again<T>(
        &self,
        read: impl Fn(&Records<'_>) -> CatalogueResult<T>,
        again: impl Fn(&T) -> bool,
    ) -> CatalogueResult<T> {
        let mut attempts = 0;
        loop {
            let before = self.db.read(|records| records.kept_everywhere())?;
            match self.db.read(&read) {
                Ok(value) if !again(&value) => return Ok(value),
                Ok(value) => {
                    attempts += 1;
                    if attempts >= READ_ATTEMPTS
                        || self.db.read(|records| records.kept_everywhere())? == before
                    {
                        return Ok(value);
                    }
                }
                Err(error) => {
                    attempts += 1;
                    if attempts >= READ_ATTEMPTS
                        || self.db.read(|records| records.kept_everywhere())? == before
                    {
                        return Err(error);
                    }
                }
            }
        }
    }

    /// Searches one repository's active index, offline.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled or has no
    /// activated generation.
    pub fn search(
        &self,
        id: &RepositoryId,
        query: &str,
        limit: usize,
    ) -> CatalogueResult<Vec<IndexEntry>> {
        let index = self.index(id)?;
        Ok(search::search(&index, query, limit)
            .into_iter()
            .cloned()
            .collect())
    }

    /// Returns every installation, in a stable order.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the records cannot be read.
    pub fn installations(&self) -> CatalogueResult<Vec<Installation>> {
        self.db.read(|records| records.installations())
    }

    /// Returns one package's installation in one environment.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn installation(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<Option<Installation>> {
        self.db
            .read(|records| records.installation(environment_id, plugin_id))
    }

    /// Returns every installation in one environment, as a caller is told about it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record or an index cannot be read.
    pub fn installation_views(
        &self,
        environment_id: EnvironmentId,
    ) -> CatalogueResult<Vec<InstallationView>> {
        self.read_kept(|records| {
            records
                .installations()?
                .into_iter()
                .filter(|installation| installation.environment_id == environment_id)
                .map(|installation| installation_view(&self.root, records, installation))
                .collect()
        })
    }

    /// Returns one installed package, as a caller is told about it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the package is not installed here.
    pub fn installation_view(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<InstallationView> {
        self.read_kept(|records| {
            let installation = records
                .installation(environment_id, plugin_id)?
                .ok_or_else(|| not_installed(plugin_id))?;
            installation_view(&self.root, records, installation)
        })
    }

    /// Returns what one installed package may currently do.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the package is not installed here.
    pub fn capabilities(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<Vec<CapabilityDecision>> {
        let installation = self
            .installation(environment_id, plugin_id)?
            .ok_or_else(|| not_installed(plugin_id))?;
        // The ceiling is the one the package was installed under, taken from the installation
        // rather than from the caller. A caller that could name the repository could name a wider
        // one and be told this package may do what that other repository permits.
        //
        // What the installed package asks for was recorded when it was installed. Reading the
        // current index instead would make an answer about an installed package depend on a
        // generation that may no longer carry it, which is the opposite of usable offline.
        Ok(ceiling::decide(
            &installation.requested,
            &installation.ceiling,
            &installation.grant,
        ))
    }

    /// Returns the capabilities one installed package may actually use.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::capabilities`] returns.
    pub fn effective_capabilities(
        &self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<BTreeSet<PluginCapability>> {
        Ok(self
            .capabilities(environment_id, plugin_id)?
            .into_iter()
            .filter(|decision| decision.permitted)
            .map(|decision| decision.capability)
            .collect())
    }

    /// Returns the administrator's disable policy.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the setting cannot be read.
    pub fn disable_policy(&self) -> CatalogueResult<DisablePolicy> {
        self.db.read(|records| records.disable_policy())
    }

    // -----------------------------------------------------------------------------------------
    // Admissions
    // -----------------------------------------------------------------------------------------

    /// Returns the admission revision: every committed change that can alter what is admitted
    /// raises it, in the change's own transaction.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the setting cannot be read.
    pub fn admission_revision(&self) -> CatalogueResult<u64> {
        self.db.read(|records| records.admission_revision())
    }

    /// Returns one environment's admissions on `host`, from the records as they are now, in one
    /// read: what new bindings may use, the state of each admitted release and of each release in
    /// `live`, and every installation left out, with why.
    ///
    /// Nothing a caller supplies decides an admission. `live` is what the workers reported
    /// holding, and it only adds releases whose state the answer carries.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record, an index or a package cannot
    /// be read.
    pub fn admissions(
        &self,
        environment_id: EnvironmentId,
        live: &[LiveRelease],
        host: &HostPlatform,
    ) -> CatalogueResult<Admissions> {
        self.admission_plan(environment_id, live, host)?.complete()
    }

    /// Reads the limits in force from `limits` from now on, at every use: whoever holds the same
    /// handle puts limits in force for every check that follows, a package's and a
    /// synchronisation's alike. A catalogue given none is held to [`Limits::default`].
    pub fn read_limits_from(&mut self, limits: LimitsInForce) {
        self.limits = limits;
    }

    /// Returns the limits in force this catalogue reads.
    #[must_use]
    pub const fn limits_in_force(&self) -> &LimitsInForce {
        &self.limits
    }

    /// Puts the adapters an organisation's policy allows in force from the next admission, or
    /// every adapter with `None`, and returns whether that changed what was in force.
    ///
    /// A set narrows admission to the adapters it names, never past what an installation, its
    /// grants and its package already allow. Admissions carry the set, so a change raises the
    /// admission revision first, and the set is in force only once that has committed: a revision
    /// that could not be raised leaves the set that was in force, and the same call again tries
    /// again. A set equal to the one in force changes nothing and raises nothing.
    ///
    /// # Errors
    ///
    /// Returns what the authority refused, and [`CatalogueError::StorageUnavailable`] when the
    /// revision cannot be raised.
    pub fn set_allowed_adapters(
        &mut self,
        allowed: Option<BTreeSet<PluginId>>,
        authority: &dyn Authority,
    ) -> CatalogueResult<bool> {
        if self.allowed_adapters == allowed {
            return Ok(false);
        }
        self.raise_admission_revision(authority)?;
        self.allowed_adapters = allowed;
        Ok(true)
    }

    /// Raises the admission revision under `authority`, for something the admissions carry that
    /// moves with no record changing: the native bridges a change follows. Every snapshot of the
    /// admissions computed before it is then below every one computed after it, and every worker
    /// is sent a round.
    ///
    /// # Errors
    ///
    /// Returns what the authority refused, and [`CatalogueError::StorageUnavailable`] when the
    /// record cannot be read or written.
    pub fn raise_admission_revision(&mut self, authority: &dyn Authority) -> CatalogueResult<u64> {
        let pending = self.db.begin()?;
        committed(authority, &Effect::Records, move |permit| {
            pending.run(permit, |changes| changes.raise_admission_revision())
        })
    }

    /// Reads what the records and the current indexes say about one environment's admissions on
    /// `host`, leaving the package checks to [`AdmissionPlan::complete`], which needs no catalogue.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when a record or an index cannot be read.
    pub fn admission_plan(
        &self,
        environment_id: EnvironmentId,
        live: &[LiveRelease],
        host: &HostPlatform,
    ) -> CatalogueResult<AdmissionPlan> {
        let limits = self.limits.get().package;
        let allowed = self.allowed_adapters.as_ref();
        // An index that cannot be read is asked for again while a sync has moved on since, as a
        // failed read is: the sync may have replaced the document that was named a moment before.
        // One that stays unreadable leaves its releases held back in the plan.
        self.read_kept_again(
            |records| {
                admission::plan(
                    &self.root,
                    records,
                    environment_id,
                    live,
                    host,
                    limits,
                    allowed,
                    &self.trust,
                )
            },
            |plan| !plan.unread().is_empty(),
        )
    }

    /// Returns the current generation's entry for an installation's exact release, read once: the
    /// revocation and the signed builds the release carries. `None` where its origin publishes
    /// nothing about it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record or the index cannot be read.
    pub fn release_entry(
        &self,
        installation: &Installation,
    ) -> CatalogueResult<Option<IndexEntry>> {
        self.read_kept(|records| {
            admission::current_entry(
                &self.root,
                records,
                &installation.enrolment,
                &installation.plugin_id,
                installation.package_digest,
            )
        })
    }

    /// Says why an installation does not stand, before anything about its package is read, or
    /// `None` where it does: it is disabled, the current generation of its origin revoked its exact
    /// package hash (`entry`, from [`Self::release_entry`]; `None` says nothing is known to be
    /// revoked), or the organisation's allowlist does not name it.
    ///
    /// It is the decision the admissions make first, so whatever acts on an installation in an
    /// application's name follows the same one.
    #[must_use]
    pub fn standing(
        &self,
        installation: &Installation,
        entry: Option<&IndexEntry>,
    ) -> Option<NotAdmittedReason> {
        // A record that cannot be read does not stand: what cannot be read cannot be honoured. A
        // store without a mark also needs readable settings.
        let honoured = self
            .db
            .read(|records| tester::honours(&self.trust, records, &installation.enrolment))
            .unwrap_or(false);
        // Where `entry` is read, a release of the tester catalogue is held to the build's pin; a
        // caller that has read no entry asks only the standing the records alone give.
        let unpinned = entry.and_then(|entry| {
            self.db
                .read(|records| {
                    tester::unpinned(
                        &self.trust,
                        records,
                        &installation.enrolment,
                        &installation.plugin_id,
                        &installation.version,
                        installation.package_digest,
                        Some(entry),
                    )
                })
                .unwrap_or(None)
        });
        admission::left_out_by_standing(
            installation,
            entry.and_then(|entry| entry.revocation.0.clone()),
            self.allowed_adapters.as_ref(),
            honoured,
            unpinned,
        )
    }

    // -----------------------------------------------------------------------------------------
    // Receipts
    // -----------------------------------------------------------------------------------------

    /// Claims an action before it is performed, or returns the receipt it already has.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the claim cannot be recorded, in which
    /// case nothing may be performed under it.
    pub fn claim(&mut self, claim: &ReceiptClaim, now_ms: u64) -> CatalogueResult<Claimed> {
        self.db.receipts(|receipts| receipts.claim(claim, now_ms))
    }

    /// Settles a claimed action that stopped, as its [`Failure`] says.
    ///
    /// A failure is made only by [`Recording::failure`], from what the action committed before it
    /// stopped, so an action that left anything behind is never recorded as refused.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be recorded.
    pub fn settle_failure(
        &mut self,
        claim: &ReceiptClaim,
        failure: &Failure,
        now_ms: u64,
    ) -> CatalogueResult<()> {
        self.db
            .receipts(|receipts| receipts.settle_failure(claim, failure, now_ms))
    }

    /// Returns one action's receipt.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when the record cannot be read.
    pub fn receipt(&self, key: &ReceiptKey) -> CatalogueResult<Option<ReceiptRecord>> {
        self.db.read(|records| records.receipt(key))
    }

    /// Settles as unknown every action a previous daemon left mid-dispatch.
    ///
    /// Called once when the daemon that owns this catalogue opens it, before it serves anything.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be recorded.
    pub fn recover_interrupted(&mut self, now_ms: u64) -> CatalogueResult<usize> {
        self.db
            .receipts(|receipts| receipts.recover_interrupted(now_ms))
    }

    // -----------------------------------------------------------------------------------------
    // Repository changes
    // -----------------------------------------------------------------------------------------

    /// Enrols a repository, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::enrol_with`] returns.
    pub fn enrol(&mut self, enrolment: Enrolment, confirmed: bool) -> CatalogueResult<()> {
        let owner = if confirmed {
            Owner::confirming()
        } else {
            Owner::acting()
        };
        self.enrol_with(enrolment, &mut Change::new(&owner))
            .map(|_| ())
    }

    /// Enrols a repository.
    ///
    /// A new root is always the owner's decision, so enrolment asks the change's authority whether
    /// it carries the owner's confirmation rather than inferring one from the caller's rights.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::OwnerConfirmationRequired`] when the owner has not confirmed the
    /// root, [`CatalogueError::InvalidArgument`] when the repository is already enrolled, and
    /// [`CatalogueError::StorageUnavailable`] when its directory cannot be made.
    pub fn enrol_with(
        &mut self,
        enrolment: Enrolment,
        change: &mut Change<'_>,
    ) -> CatalogueResult<RepositoryView> {
        change.authority.check()?;
        if !change.authority.owner_confirmed() {
            return Err(CatalogueError::OwnerConfirmationRequired {
                detail: format!(
                    "{} would be trusted against a root this host has not accepted before; \
                     adopting a root is the owner's decision",
                    enrolment.id
                ),
            });
        }
        // A fresh identity for this enrolment, whatever it is called. Its directory is made
        // before the row that names it, so a row never names a directory that is not there.
        let key = EnrolmentKey::generate()?;
        Store::open(&self.root, &key)?;
        committing(&mut self.db, &*self.broker, change, |changes| {
            changes.enrol(&key, &enrolment)?;
            let view = RepositoryView {
                enrolment,
                active: None,
            };
            Ok((view.clone(), Transition::Enrolled(view)))
        })
    }

    /// Changes an enrolment, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::update_enrolment_with`] returns.
    pub fn update_enrolment(
        &mut self,
        proposed: Enrolment,
        confirmed: bool,
    ) -> CatalogueResult<()> {
        let owner = if confirmed {
            Owner::confirming()
        } else {
            Owner::acting()
        };
        self.update_enrolment_with(proposed, &mut Change::new(&owner))
            .map(|_| ())
    }

    /// Changes an enrolment's budgets or ceiling, asking the owner for wider trust.
    ///
    /// A different root is refused rather than adopted here: replacing a root is two deliberate
    /// acts, removing the repository and enrolling it again, so a root never changes underneath a
    /// repository somebody is using.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled,
    /// [`CatalogueError::OwnerConfirmationRequired`] when the change needs confirming, and
    /// [`CatalogueError::InvalidArgument`] for a different root.
    pub fn update_enrolment_with(
        &mut self,
        proposed: Enrolment,
        change: &mut Change<'_>,
    ) -> CatalogueResult<RepositoryView> {
        change.authority.check()?;
        let confirmed = change.authority.owner_confirmed();
        committing(&mut self.db, &*self.broker, change, |changes| {
            let current = changes
                .enrolment(&proposed.id)?
                .ok_or_else(|| not_enrolled(&proposed.id))?;
            current.enrolment.check_change(&proposed, confirmed)?;
            if current.enrolment.root != proposed.root {
                return Err(CatalogueError::InvalidArgument {
                    detail: format!(
                        "{} is enrolled against another root; remove it and enrol it again \
                             to adopt a different one",
                        proposed.id
                    ),
                });
            }
            let mut enrolment = proposed;
            // The pin is the pin's own decision, made through `pin`.
            enrolment.pinned_generation = current.enrolment.pinned_generation;
            changes.update_enrolment(&current.key, &enrolment)?;
            let view = RepositoryView {
                enrolment,
                active: current.active,
            };
            Ok((view.clone(), Transition::Updated(view)))
        })
    }

    /// Pins a repository to one generation, or removes its pin, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::pin_with`] returns.
    pub fn pin(
        &mut self,
        id: &RepositoryId,
        generation: Option<RepositoryGeneration>,
    ) -> CatalogueResult<()> {
        self.pin_with(id, generation, &mut Change::new(&Owner::acting()))
            .map(|_| ())
    }

    /// Pins a repository to one generation, or removes its pin.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled, and
    /// [`CatalogueError::InvalidArgument`] when the pin names a generation that is not the one
    /// this repository is on.
    pub fn pin_with(
        &mut self,
        id: &RepositoryId,
        generation: Option<RepositoryGeneration>,
        change: &mut Change<'_>,
    ) -> CatalogueResult<RepositoryView> {
        change.authority.check()?;
        committing(&mut self.db, &*self.broker, change, |changes| {
            let current = changes.enrolment(id)?.ok_or_else(|| not_enrolled(id))?;
            if let Some(generation) = generation {
                let active = current
                    .active
                    .ok_or_else(|| CatalogueError::InvalidArgument {
                        detail: format!("{id} has no activated generation to pin"),
                    })?;
                if active.generation != generation.get() {
                    return Err(CatalogueError::InvalidArgument {
                        detail: format!(
                            "{id} is on generation {} and the pin names {}; pinning operates \
                                 on the generation that is active",
                            active.generation,
                            generation.get()
                        ),
                    });
                }
            }
            let mut enrolment = current.enrolment;
            enrolment.pinned_generation = generation;
            changes.update_enrolment(&current.key, &enrolment)?;
            let view = RepositoryView {
                enrolment,
                active: current.active,
            };
            Ok((view.clone(), Transition::Pinned(view)))
        })
    }

    /// Removes a repository and stops trusting its root, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::remove_repository_with`] returns.
    pub fn remove_repository(&mut self, id: &RepositoryId) -> CatalogueResult<Enrolment> {
        self.remove_repository_with(id, &mut Change::new(&Owner::acting()))
            .map(|(enrolment, _)| enrolment)
    }

    /// Removes a repository and stops trusting its root.
    ///
    /// Its directory is left where it is. A package installed from it is still installed, on the
    /// hash it was installed at, and removing those is `plugin.remove`'s decision rather than
    /// something that happens to somebody while they are removing a repository.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository is not enrolled.
    pub fn remove_repository_with(
        &mut self,
        id: &RepositoryId,
        change: &mut Change<'_>,
    ) -> CatalogueResult<(Enrolment, Vec<PluginId>)> {
        change.authority.check()?;
        committing(&mut self.db, &*self.broker, change, |changes| {
            let current = changes.enrolment(id)?.ok_or_else(|| not_enrolled(id))?;
            let installed: Vec<PluginId> = changes
                .installations()?
                .into_iter()
                .filter(|installation| installation.enrolment == current.key)
                .map(|installation| installation.plugin_id)
                .collect();
            let mark = format!("{}{}", seed::SEEDED, current.key);
            let provenance = format!("{}{}", seed::PROVENANCE, current.key);
            let seeded = changes.has_setting(&mark)?
                || changes.has_setting(&provenance)?
                || changes.seeded_key(&current.key)?;
            // Record the origin before deletion takes away the root and addresses.
            if seeded
                && (tester::origin(changes, &current.key)? == tester::Origin::Tester
                    || self.trust.permits_tester(&current.enrolment.root))
            {
                changes.keep_tester_origin(&current.key)?;
                if matches!(
                    changes.setting(&mark)?.as_deref(),
                    Some("1" | "development")
                ) {
                    changes.delete_setting(&mark)?;
                }
            }
            changes.remove_enrolment(&current.key)?;
            // Keep the owner's decision even when the mark was already missing.
            if seeded {
                changes.put_setting(&format!("{}{}", seed::REMOVED, current.key), "1")?;
                changes.delete_setting(&provenance)?;
            }
            Ok((
                (current.enrolment.clone(), installed.clone()),
                Transition::Removed {
                    enrolment: current.enrolment,
                    installed,
                },
            ))
        })
    }

    /// Records the administrator's disable policy, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::StorageUnavailable`] when it cannot be recorded.
    pub fn set_disable_policy(&mut self, policy: DisablePolicy) -> CatalogueResult<()> {
        committing(
            &mut self.db,
            &*self.broker,
            &mut Change::new(&Owner::acting()),
            |changes| {
                changes.set_disable_policy(policy)?;
                Ok(((), Transition::PolicyChanged(policy)))
            },
        )
    }

    // -----------------------------------------------------------------------------------------
    // Sync
    // -----------------------------------------------------------------------------------------

    /// Synchronises one repository's complete signed metadata snapshot, as the owner acting
    /// directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::sync_with`] returns.
    pub async fn sync(&mut self, id: &RepositoryId) -> CatalogueResult<SyncOutcome> {
        self.sync_with(id, &mut Change::new(&Owner::acting())).await
    }

    /// Synchronises one repository's complete signed metadata snapshot.
    ///
    /// # Errors
    ///
    /// Returns the refusal verification, the budgets, the admission or the generation check
    /// decided. Nothing is activated when it does, so the previous generation stays usable.
    pub async fn sync_with(
        &mut self,
        id: &RepositoryId,
        change: &mut Change<'_>,
    ) -> CatalogueResult<SyncOutcome> {
        self.sync_from(id, change, Via::Repository).await
    }

    /// Synchronises one repository's snapshot from where `via` says.
    ///
    /// Reading the bundle is the seed's, and only for the enrolment the seed made: every commit
    /// this makes under it is for that enrolment, whose record is permanent, and each root the
    /// client reaches along the way is one this build trusts before it is kept.
    pub(crate) async fn sync_from(
        &mut self,
        id: &RepositoryId,
        change: &mut Change<'_>,
        via: Via<'_>,
    ) -> CatalogueResult<SyncOutcome> {
        let authority = change.authority;
        authority.check()?;
        let enrolled = self.enrolled(id)?;
        // The tester catalogue changes only with a release: no repository sync of it, over the
        // network, from a file address or for a second enrolment of its root, whatever its name,
        // kind, addresses or pin say. Decided before the store is held, reachability is asked or a
        // transport is chosen, and again where the sync commits.
        if matches!(via, Via::Repository) {
            self.refuse_for_tester(&enrolled.key, "a repository sync")?;
        }
        #[cfg(test)]
        sync_pause::run();
        // What the sync verifies from is read once the store is held: a sync that waited may find
        // the repository on a newer root and generation than it read before the wait, and trust
        // that a newer root withdrew is not where a load starts.
        let (store, _lock, enrolled) = self.locked(&enrolled)?;
        let seeded = matches!(via, Via::Bundle(_));
        if seeded {
            self.require_seeded(&enrolled.key)?;
        } else {
            self.refuse_for_tester(&enrolled.key, "a repository sync")?;
            self.check_reachable(&enrolled.enrolment)?;
        }
        let build_trust = self.trust.clone();
        // The limits in force are read once, so every check this synchronisation makes is held to
        // the same ones.
        let limits = self.limits.get();
        let ledger = ledger_of(&store, &enrolled, limits.package)?;

        let transport: Arc<dyn tough::Transport + Send + Sync> = match via {
            Via::Repository => Arc::clone(&self.transport),
            Via::Bundle(bundle) => Arc::new(transport::EmbeddedTransport::new(
                bundle,
                &enrolled.enrolment,
            )),
        };
        let expiry = if seeded {
            trust::Expiry::Waived
        } else {
            trust::Expiry::Enforced
        };
        // The client works in a private copy of the accepted trust checkpoint, never in the
        // checkpoint itself: a load that fails, is interrupted or is refused at its commit leaves
        // the accepted checkpoint exactly as it was. A reset a kept root advance still owes is
        // applied to the copy. The copy lives until this sync is over, because the client keeps
        // its time checkpoint there while it fetches the generation's payloads.
        let reset = self.db.read(|records| records.trust_reset(&enrolled.key))?;
        let working = store.working_datastore(reset)?;
        let verified = {
            let db = &mut self.db;
            let key = &enrolled.key;
            let accepted_root = &enrolled.enrolment.root;
            let rotated = Effect::Root(id.clone());
            trust::verify(
                &enrolled.enrolment,
                working.path(),
                &ledger,
                limits.transfer_bytes,
                &transport,
                expiry,
                &mut |new_root| {
                    // A rotation is kept the moment verification arrives at it, before anything
                    // that follows can fail: a host that went back to the old root could have old
                    // trust restored by a repository that withheld the new one. Whether it resets
                    // the timestamp and snapshot floors is kept with it, so the next load applies
                    // the reset even though it starts from the new root.
                    //
                    // Under the bundle every root the client arrives at is one this build trusts
                    // before it is kept, an intermediate one included: the client hands one over
                    // after a load that failed part way along a chain.
                    if let Via::Bundle(bundle) = via {
                        bundle.trust().permit(&new_root)?;
                    }
                    // A successor root is never followed from a repository where it names a key of
                    // the tester set: such a root is carried by a release or not at all.
                    if matches!(via, Via::Repository) && build_trust.names_a_tester_key(&new_root) {
                        return Err(tester::refusal("a root that names a tester key"));
                    }
                    let reset = trust::resets_floors(accepted_root, &new_root)?;
                    let pending = db.begin()?;
                    committed(authority, &rotated, move |permit| {
                        pending.run(permit, |changes| {
                            if seeded {
                                require_seeded_in(changes, key)?;
                            }
                            changes.set_root(key, &new_root, reset)
                        })
                    })
                },
            )
            .await?
        };
        authority.check()?;

        let rendered = &verified.rendered;
        let index_digest = verified.rendered_digest;
        let arriving = Retained {
            generation: verified.generation.get(),
            index_bytes: rendered.len() as u64,
        };

        // What the repository keeps is decided before anything this sync verified is kept. The
        // checkpoint, at the most it counts while it is published, has to fit beside the new
        // generation, which is what stays if the sync succeeds, and beside the generation in use,
        // which is what stays if it goes no further; generations it is not on make room for the
        // second first. A sync that cannot fit either way is refused here, with the accepted
        // checkpoint and the generation in use as they were.
        // A publisher's name is held by one root. What this generation lists is held to that
        // before anything of it is kept, against the root the repository was on and the one the
        // load ended on, which the client verified a chain between.
        let publishers: BTreeSet<String> = verified
            .index
            .entries
            .iter()
            .map(|entry| entry.publisher_id.to_string())
            .collect();
        self.db.read(|records| {
            publisher::check(
                records,
                &self.root,
                &enrolled.key,
                &[&enrolled.enrolment.root, &verified.root],
                &publishers,
                publisher::Doing::Synchronising,
            )
        })?;

        let checkpoint = store.publication_peak(&working)?;
        self.retain_before_publication(&store, &enrolled.key, id, checkpoint, arriving, authority)?;

        // The metadata verified, so it becomes the accepted checkpoint now, in a commit of its
        // own: trust progress is kept whatever the generation checks, the mirror or the index
        // activation that follow decide, and the reset the checkpoint carries is no longer owed.
        {
            let key = &enrolled.key;
            let pending = self.db.begin()?;
            committed(authority, &Effect::Checkpoint(id.clone()), |permit| {
                store.publish_checkpoint(permit, &working)?;
                pending
                    .run(permit, |changes| {
                        #[cfg(test)]
                        if crate::store::publish_fault::reset_fails() {
                            return Err(CatalogueError::StorageUnavailable {
                                detail: "the reset was made not to settle".to_owned(),
                            });
                        }
                        if seeded {
                            require_seeded_in(changes, key)?;
                        }
                        changes.clear_trust_reset(key)
                    })
                    .map_err(|error| match error {
                        uncertain @ CatalogueError::PublicationUncertain { .. } => uncertain,
                        other => CatalogueError::PublicationUncertain {
                            detail: format!(
                                "the trust checkpoint was published and its reset could not be \
                                 cleared: {other}"
                            ),
                        },
                    })
            })?;
        }

        trust::check_generation(
            verified.generation,
            index_digest,
            accepted_of(enrolled.active),
            enrolled.enrolment.pinned_generation,
        )?;

        // A full mirror runs before the index is activated. Section 11 asks for the whole
        // generation inside the approved budget, so a mirror that cannot be completed leaves the
        // previous generation in place rather than activating a new index it has no payloads for.
        let mut mirrored = 0usize;
        // The bundle carries the packages of the adapters and nothing a mirror would read.
        if enrolled.enrolment.budgets.full_offline_mirror && !seeded {
            let fetched = self
                .mirror(&enrolled, &store, &verified, limits.package, authority)
                .await;
            // The client moved its time checkpoint on while it fetched. That is kept whatever the
            // mirror did, so a clock later set back to a time in between is refused.
            let kept = committed(authority, &Effect::Checkpoint(id.clone()), |permit| {
                store.publish_time_checkpoint(permit, &working)
            });
            mirrored = fetched?;
            kept?;
            authority.check()?;
        }

        let outcome = SyncOutcome {
            generation: verified.generation,
            entries: verified.index.entries.len(),
            index_bytes: verified.index_bytes,
            mirrored_payloads: mirrored,
            delegations: verified
                .delegations
                .iter()
                .map(|scope| (scope.role.clone(), scope.publisher.clone()))
                .collect(),
        };
        let entries = verified.index.entries.len() as u64;
        let versions = verified.versions;
        let key = enrolled.key.clone();
        let home = self.root.clone();
        let began_on = enrolled.enrolment.root.clone();
        let accepted_targets = verified.accepted_targets(&enrolled.enrolment.targets_url)?;
        // The index is written whole and flushed before the row that names it commits, in a
        // commit of its own: a document nothing names yet is what a later failure leaves behind,
        // and the receipt says so.
        let (digest, bytes) = committed(authority, &Effect::Index(id.clone()), |permit| {
            store.write_index(permit, rendered)
        })?;
        let checkpoint = store.checkpoint_bytes()?;
        let synced =
            committing_checked(
                &mut self.db,
                &*self.broker,
                change,
                // Decided again where the generation becomes the active one: another process can
                // have synchronised a repository under another root since the check above.
                |records| {
                    // The admission is asked first, so a sync whose admission lapsed is refused for
                    // that and not for what the check finds.
                    authority.check()?;
                    if matches!(via, Via::Repository) {
                        tester::refuse(&build_trust, records, &key, "a repository sync")?;
                    }
                    let current = records.enrolment_by_key(&key)?.ok_or_else(|| {
                        CatalogueError::NotFound {
                            detail: format!("{id} was removed while it synchronised"),
                        }
                    })?;
                    publisher::check(
                        records,
                        &home,
                        &key,
                        &[&began_on, &current.enrolment.root, &verified.root],
                        &publishers,
                        publisher::Doing::Synchronising,
                    )
                },
                |changes| {
                    // Read again: the repository may have been removed, enrolled again or moved to
                    // another generation while this sync fetched. Only the enrolment this sync
                    // verified is changed, and only forward from the generation it holds now.
                    let current = changes.enrolment_by_key(&key)?.ok_or_else(|| {
                        CatalogueError::NotFound {
                            detail: format!("{id} was removed while it synchronised"),
                        }
                    })?;
                    trust::check_generation(
                        verified.generation,
                        digest,
                        accepted_of(current.active),
                        current.enrolment.pinned_generation,
                    )?;
                    let active = ActiveGeneration {
                        generation: verified.generation.get(),
                        index_digest: digest,
                        index_bytes: bytes,
                        entries,
                        versions,
                    };
                    if let Via::Bundle(bundle) = via {
                        require_seeded_in(changes, &key)?;
                        // Where the bundled generation came from is kept with the commit that
                        // activates it, so the record names the last bundle this store took a
                        // generation from; a later synchronisation from the repository itself
                        // leaves it, and the doctor shows both generation numbers.
                        changes.put_setting(
                            &format!("{}{key}", seed::PROVENANCE),
                            &seed::provenance_of(bundle),
                        )?;
                    }
                    changes.activate(&key, &active, &accepted_targets)?;
                    // The generations it no longer keeps go in the same commit that moves it on,
                    // the oldest first, decided from the records and the budgets as they are now.
                    let forgotten = BudgetLedger::new(current.enrolment.budgets).plan_retention(
                        checkpoint,
                        &retained(&changes.kept_generations(&key)?),
                        Some(Retained {
                            generation: active.generation,
                            index_bytes: active.index_bytes,
                        }),
                    )?;
                    for generation in forgotten {
                        changes.forget_generation(&key, generation)?;
                    }
                    let repository = RepositoryView {
                        enrolment: current.enrolment,
                        active: Some(active),
                    };
                    Ok((
                        outcome.clone(),
                        Transition::Synced {
                            repository,
                            outcome,
                        },
                    ))
                },
            )?;
        // Best effort: the sync has happened whatever this does. A document it cannot remove is
        // removed by the next sync before it keeps anything, or stops that sync.
        let _ = self.remove_unnamed_indexes(&store, &enrolled.key, id, authority);
        Ok(synced)
    }

    /// Checks what a repository keeps before a sync publishes the checkpoint it verified, and makes
    /// room for it beside the generation in use.
    ///
    /// Both outcomes are decided from the records as they are under the store's lock: the
    /// checkpoint beside the new generation, and the checkpoint beside the generation in use, which
    /// is what stays if the sync goes no further. The generations the second needs gone are
    /// removed in a commit of their own, decided again inside it, and their index documents after
    /// it, before the checkpoint is published into the room they held. Nothing is written when
    /// nothing has to go.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::ResourceLimit`] naming the retained metadata when either outcome
    /// is past the budget, and [`CatalogueError::NotFound`] when the repository was removed.
    fn retain_before_publication(
        &mut self,
        store: &Store,
        key: &EnrolmentKey,
        id: &RepositoryId,
        checkpoint: u64,
        arriving: Retained,
        authority: &dyn Authority,
    ) -> CatalogueResult<()> {
        let removed = || CatalogueError::NotFound {
            detail: format!("{id} was removed while it synchronised"),
        };
        let in_use = |current: &Enrolled| {
            current.active.map(|active| Retained {
                generation: active.generation,
                index_bytes: active.index_bytes,
            })
        };
        // An index document no kept generation names, left by a sync that stopped, is removed
        // before anything is decided. The records no longer count it, so one that cannot be removed
        // stops this sync rather than holding room the budget cannot see.
        self.remove_unnamed_indexes(store, key, id, authority)?;
        let forget = self.db.read(|records| {
            let current = records.enrolment_by_key(key)?.ok_or_else(removed)?;
            let kept = retained(&records.kept_generations(key)?);
            let ledger = BudgetLedger::new(current.enrolment.budgets);
            ledger.plan_retention(checkpoint, &kept, Some(arriving))?;
            Ok(ledger.plan_retention(checkpoint, &kept, in_use(&current))?)
        })?;
        if forget.is_empty() {
            return Ok(());
        }
        let pending = self.db.begin()?;
        committed(authority, &Effect::Records, |permit| {
            pending.run(permit, |changes| {
                let current = changes.enrolment_by_key(key)?.ok_or_else(removed)?;
                let kept = retained(&changes.kept_generations(key)?);
                let forget = BudgetLedger::new(current.enrolment.budgets).plan_retention(
                    checkpoint,
                    &kept,
                    in_use(&current),
                )?;
                for generation in forget {
                    changes.forget_generation(key, generation)?;
                }
                Ok(())
            })
        })?;
        // The room those generations held is what the checkpoint is published into, so their
        // documents have to be gone before it is.
        self.remove_unnamed_indexes(store, key, id, authority)
    }

    /// Removes every index document no generation this repository keeps names.
    ///
    /// The records that named a generation it stopped keeping are already gone, so no reader is
    /// left holding a generation whose index has disappeared, and a document a sync wrote before
    /// it stopped is removed the same way.
    ///
    /// # Errors
    ///
    /// Returns what reading the records or the directory, or removing a document, returns.
    fn remove_unnamed_indexes(
        &self,
        store: &Store,
        key: &EnrolmentKey,
        id: &RepositoryId,
        authority: &dyn Authority,
    ) -> CatalogueResult<()> {
        let kept = self.db.read(|records| records.kept_generations(key))?;
        let unnamed: Vec<PayloadDigest> = store
            .index_documents()?
            .into_keys()
            .filter(|digest| !kept.iter().any(|kept| kept.index_digest == *digest))
            .collect();
        if unnamed.is_empty() {
            return Ok(());
        }
        committed(authority, &Effect::Forgotten(id.clone()), |permit| {
            store.remove_index_documents(permit, &unnamed)
        })
    }

    /// Fetches every payload the index references, inside the approved budget.
    ///
    /// The whole set is measured first. Fetching one object at a time and making room for each in
    /// turn would evict the ones already fetched, and the loop could finish "successfully" with
    /// part of a generation cached, which is not a mirror.
    async fn mirror(
        &mut self,
        enrolled: &Enrolled,
        store: &Store,
        verified: &VerifiedGeneration,
        limits: PackageLimits,
        authority: &dyn Authority,
    ) -> CatalogueResult<usize> {
        let mut wanted: BTreeMap<PayloadDigest, (String, u64)> = BTreeMap::new();
        for entry in &verified.index.entries {
            let prefix = format!(
                "{PACKAGE_PREFIX}{}/{}/{}",
                entry.publisher_id, entry.plugin_name, entry.version
            );
            wanted.insert(
                entry.manifest_digest,
                (
                    format!("{prefix}/{MANIFEST_FILE}"),
                    entry.manifest_size_bytes.get(),
                ),
            );
            for payload in &entry.payloads {
                wanted.insert(
                    payload.digest,
                    (
                        format!("{prefix}/{}", payload.path.as_str()),
                        payload.size_bytes.get(),
                    ),
                );
            }
        }

        // What this pass has seen with its own eyes, verified where it lay, before anything is
        // counted: a copy under a payload's name is held only when its bytes are the payload's, so
        // one of the declared size and other bytes is fetched again and counted as such. Hashing
        // each object once a sync is the cost of the guarantee; hashing it twice is not, and the
        // store is locked for the whole pass.
        let mut verified_here: BTreeSet<PayloadDigest> = BTreeSet::new();
        for (digest, (_, length)) in &wanted {
            if store.holds_payload(*digest, *length)? {
                verified_here.insert(*digest);
            }
        }
        // Everything the mirror still has to fetch, by the sizes the generation signs: against
        // what this synchronisation may still transfer, and against the budget, before anything
        // is removed to make room for it.
        let needed: u64 = wanted
            .iter()
            .filter(|(digest, _)| !verified_here.contains(*digest))
            .fold(0u64, |total, (_, (_, size))| total.saturating_add(*size));
        verified.check_transfer(needed, "the full offline mirror")?;
        let mirror_set: BTreeSet<PayloadDigest> = wanted.keys().copied().collect();
        reclaim(
            &mut self.db,
            authority,
            &*self.broker,
            &enrolled.key,
            store,
            needed,
            "the full offline mirror",
            &mirror_set,
        )?;

        let mut fetched = 0usize;
        for (digest, (target, length)) in &wanted {
            if verified_here.contains(digest) {
                continue;
            }
            let ledger = ledger_of(store, enrolled, limits)?;
            let bytes = verified
                .read_target(
                    target,
                    TargetRecord {
                        digest: *digest,
                        length: *length,
                    },
                    &ledger,
                )
                .await?;
            committed(authority, &Effect::Payload(*digest), |permit| {
                store.cache_payload(permit, *digest, &bytes)
            })?;
            verified_here.insert(*digest);
            fetched += 1;
        }

        // A mirror reports success only when the whole set is here, in the bytes the generation
        // names. An object whose contents no longer hash to its name is a gap in the mirror, not
        // a payload, so it is reported the same way a missing one is.
        for (digest, (_, length)) in &wanted {
            if !verified_here.contains(digest) && !store.holds_payload(*digest, *length)? {
                return Err(CatalogueError::UnavailableOffline {
                    detail: format!(
                        "the full offline mirror is missing {digest}; the previous generation \
                         stays usable"
                    ),
                });
            }
        }
        Ok(fetched)
    }

    // -----------------------------------------------------------------------------------------
    // Packages
    // -----------------------------------------------------------------------------------------

    /// Fetches and verifies every payload of one package in one repository, as the owner acting
    /// directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::activate_package_scoped_with`] returns.
    pub async fn activate_package(
        &mut self,
        id: &RepositoryId,
        plugin_id: &PluginId,
        version: &PackageVersion,
        reason: FetchReason,
    ) -> CatalogueResult<PayloadDigest> {
        self.activate_package_scoped_with(
            id,
            None,
            plugin_id,
            version,
            None,
            reason,
            &Owner::acting(),
        )
        .await
    }

    /// Fetches and verifies every payload of one package, scoped to an installation, as the owner
    /// acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::activate_package_scoped_with`] returns.
    pub async fn activate_package_scoped(
        &mut self,
        id: &RepositoryId,
        environment_id: Option<EnvironmentId>,
        plugin_id: &PluginId,
        version: &PackageVersion,
        package_hash: Option<PayloadDigest>,
        reason: FetchReason,
    ) -> CatalogueResult<PayloadDigest> {
        self.activate_package_scoped_with(
            id,
            environment_id,
            plugin_id,
            version,
            package_hash,
            reason,
            &Owner::acting(),
        )
        .await
    }

    /// Activates one package: fetches every payload, verifies all of them, then makes it visible.
    ///
    /// Package activation is independent of index activation, and atomic on its own. A package
    /// whose payloads do not all verify is not activated, and whatever was installed before stays
    /// installed and usable.
    ///
    /// # Errors
    ///
    /// Returns the refusal verification, the budgets, the admission or the package rules decided.
    // Every argument names one part of the identity an activation is authorised against, and
    // folding them into a struct would hide which of them a caller left unset.
    #[allow(clippy::too_many_arguments)]
    pub async fn activate_package_scoped_with(
        &mut self,
        id: &RepositoryId,
        environment_id: Option<EnvironmentId>,
        plugin_id: &PluginId,
        version: &PackageVersion,
        package_hash: Option<PayloadDigest>,
        reason: FetchReason,
        authority: &dyn Authority,
    ) -> CatalogueResult<PayloadDigest> {
        authority.check()?;
        let (store, _lock, enrolled) = self.locked(&self.enrolled(id)?)?;
        self.activate_locked(
            &enrolled,
            &store,
            environment_id,
            plugin_id,
            version,
            package_hash,
            Why::Reason(reason),
            authority,
        )
        .await
        .map(|package| package.digest())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn activate_locked(
        &mut self,
        enrolled: &Enrolled,
        store: &Store,
        environment_id: Option<EnvironmentId>,
        plugin_id: &PluginId,
        version: &PackageVersion,
        package_hash: Option<PayloadDigest>,
        why: Why<'_>,
        authority: &dyn Authority,
    ) -> CatalogueResult<ReadyPackage> {
        authority.check()?;
        // Which of the three reasons section 11 names this is, and whether it holds. A package is
        // not fetched because something matched; it is fetched because somebody installed it,
        // enabled it, or already did both and an application it recognises started. The seed's
        // own reason holds only for the enrolment the seed made.
        self.check_reason(
            enrolled,
            environment_id,
            plugin_id,
            version,
            package_hash,
            why,
        )?;
        // The limits in force are read once, so every check this activation makes is held to the
        // same ones.
        let limits = self.limits.get().package;
        // A package already here is used only after every file its manifest declares is checked
        // where it lies. Its name is not the package: one that is incomplete or altered is fetched
        // again and replaced, and one this host cannot read is its disk's failure. The same check
        // holds it to the limits in force: a limit lowered since it was extracted refuses it here
        // rather than letting a kept copy through. The package check of its directory, which the
        // worker runs on an installed package, then holds it too: a package that the worker would
        // refuse is not given back as installable.
        if let Some(hash) = package_hash {
            match store.check_package(hash, limits)? {
                PackageCheck::Complete(package) => {
                    return admit_kept(store, *package, &format!("{plugin_id} {version}"));
                }
                PackageCheck::PastALimit(limit) => return Err(limit.into()),
                PackageCheck::Missing { .. } | PackageCheck::Corrupt { .. } => {}
            }
        }
        let active = enrolled.active.ok_or_else(|| CatalogueError::NotFound {
            detail: format!("{} has no activated generation yet", enrolled.enrolment.id),
        })?;
        let index = store.index(&active)?;
        let entry =
            index
                .find(plugin_id, version)
                .cloned()
                .ok_or_else(|| CatalogueError::NotFound {
                    detail: format!("{plugin_id} {version} is not in this repository's index"),
                })?;
        if let Some(expected_hash) = package_hash
            && entry.manifest_digest != expected_hash
        {
            return Err(CatalogueError::UnavailableOffline {
                detail: format!(
                    "the requested package hash {expected_hash} does not match {plugin_id} \
                     {version} ({}) in the active catalogue generation",
                    entry.manifest_digest
                ),
            });
        }
        let subject = format!("{} {}", entry.plugin_id, entry.version);
        // The same package reached through the entry: the entry is a signed statement about this
        // hash, and it has to agree with the manifest the hash names before anything relies on it.
        let ledger = ledger_of(store, enrolled, limits)?;
        extract::check_declared(&entry, &ledger)?;
        // A package that needs another SDK than this host implements is refused before it is read
        // from the store or fetched.
        extract::check_sdk_range(&entry)?;
        match store.check_package(entry.manifest_digest, limits)? {
            PackageCheck::Complete(package) => {
                extract::reconcile(&entry, package.manifest(), &subject)?;
                return admit_kept(store, *package, &subject);
            }
            PackageCheck::PastALimit(limit) => return Err(limit.into()),
            PackageCheck::Missing { .. } | PackageCheck::Corrupt { .. } => {}
        }

        // The package is staged whole, beside everything the cache and the packages already here
        // hold, and what it still has to fetch is cached on the way. Room for both is made before
        // anything is fetched, so the staging is counted at its largest rather than discovered
        // part way, and nothing this package consists of is what is removed to make it.
        let package: BTreeSet<PayloadDigest> = std::iter::once(entry.manifest_digest)
            .chain(entry.payloads.iter().map(|payload| payload.digest))
            .collect();
        let cached = store.cached_payloads()?;
        let mut fetching: BTreeSet<PayloadDigest> = BTreeSet::new();
        let (mut staging, mut fetched) = (0u64, 0u64);
        for (digest, size) in std::iter::once((entry.manifest_digest, entry.manifest_size_bytes))
            .chain(
                entry
                    .payloads
                    .iter()
                    .map(|payload| (payload.digest, payload.size_bytes)),
            )
        {
            staging = staging.saturating_add(size.get());
            // A payload counts as held only when its bytes are the ones its name says: a file of
            // the right length with other contents is fetched again, and where it comes from is
            // decided with the rest, before anything is made room for.
            let held = cached.get(&digest) == Some(&size.get())
                && store.holds_payload(digest, size.get())?;
            if !held && fetching.insert(digest) {
                fetched = fetched.saturating_add(size.get());
            }
        }
        // Where each payload still to be fetched comes from is decided before anything is made room
        // for. The seed fetches nothing from the network: a digest that is not in the bundle stops
        // it here, with nothing evicted, and never reaches an address.
        let mut needs_the_network = false;
        for digest in &fetching {
            let size = if *digest == entry.manifest_digest {
                entry.manifest_size_bytes.get()
            } else {
                entry
                    .payloads
                    .iter()
                    .find(|payload| payload.digest == *digest)
                    .map_or(0, |payload| payload.size_bytes.get())
            };
            let carried = match why {
                Why::Seed(bundle) => Some(bundle),
                Why::Reason(_) => self.embedded.as_ref(),
            }
            .is_some_and(|bundle| bundle.payload(*digest, size).is_some());
            if !carried {
                if matches!(why, Why::Seed(_)) {
                    return Err(CatalogueError::UnavailableOffline {
                        detail: format!(
                            "{digest} of {subject} is not in the bundle, and a seeded installation \
                             fetches nothing else"
                        ),
                    });
                }
                needs_the_network = true;
            }
        }
        // A host that cannot reach the repository is told so before it has made room for what it
        // could not fetch: nothing is evicted for a package that cannot arrive.
        if needs_the_network {
            // A tester package's payload comes from the store or from the release's own bundle,
            // or not at all: the request itself is refused, at an install, the preparation of a
            // confirmation, an enable and an application's start alike.
            self.refuse_for_tester(&enrolled.key, "a fetch from outside the release")?;
            self.check_reachable(&enrolled.enrolment)?;
        }
        reclaim(
            &mut self.db,
            authority,
            &*self.broker,
            &enrolled.key,
            store,
            staging.saturating_add(fetched),
            &subject,
            &package,
        )?;

        let prefix = format!(
            "{PACKAGE_PREFIX}{}/{}/{}",
            entry.publisher_id, entry.plugin_name, entry.version
        );

        // The staging directory is this attempt's own; dropping it on any early return removes it.
        let mut staged = store.stage_package(entry.manifest_digest)?;
        let manifest = self
            .fetch(
                enrolled,
                store,
                &format!("{prefix}/{MANIFEST_FILE}"),
                entry.manifest_digest,
                entry.manifest_size_bytes.get(),
                &package,
                why,
                authority,
            )
            .await?;
        let manifest_path =
            kr_plugin_sdk::paths::PackagePath::new(MANIFEST_FILE).map_err(|source| {
                CatalogueError::UnsafePackage {
                    detail: format!("{MANIFEST_FILE} is not a package path: {source}"),
                }
            })?;
        staged.write(&manifest_path, &manifest)?;
        for payload in &entry.payloads {
            let target = format!("{prefix}/{}", payload.path.as_str());
            let relative = extract::relative_target(&prefix, &target)?;
            let bytes = self
                .fetch(
                    enrolled,
                    store,
                    &target,
                    payload.digest,
                    payload.size_bytes.get(),
                    &package,
                    why,
                    authority,
                )
                .await?;
            staged.write(&relative, &bytes)?;
        }

        let staged_bytes = staged.staged_bytes();
        let staged_files = staged.staged_files();
        let checked = extract::check_staged(staged.path(), &subject)?;
        extract::check_actual(
            &entry,
            &checked,
            staged_bytes,
            staged_files,
            &ledger_of(store, enrolled, limits)?,
        )?;
        committed(
            authority,
            &Effect::Package(entry.manifest_digest),
            move |permit| staged.activate(permit),
        )?;
        // What was moved into place is read back and checked like any package already here, and
        // given back through the package check: a directory that was there before holds what the
        // repair left of it, and the only way to a ready package is through that check.
        match store.check_package(entry.manifest_digest, limits)? {
            PackageCheck::Complete(package) => admit_kept(store, *package, &subject),
            PackageCheck::PastALimit(limit) => Err(limit.into()),
            PackageCheck::Missing { detail } | PackageCheck::Corrupt { detail } => {
                Err(CatalogueError::PublicationUncertain {
                    detail: format!(
                        "{subject} was moved into place and does not read back whole: {detail}"
                    ),
                })
            }
        }
    }

    /// Fetches one payload by content hash, out of the generation this host accepted.
    ///
    /// `package` is everything the package being staged consists of, which room is never made by
    /// removing.
    #[allow(clippy::too_many_arguments)]
    async fn fetch(
        &mut self,
        enrolled: &Enrolled,
        store: &Store,
        target: &str,
        digest: PayloadDigest,
        length: u64,
        package: &BTreeSet<PayloadDigest>,
        why: Why<'_>,
        authority: &dyn Authority,
    ) -> CatalogueResult<Vec<u8>> {
        // A cached object that is not cached, or is not the length declared for it, or whose bytes
        // no longer hash to its name, is fetched again, bounded by the declared length. A store
        // that cannot be read is neither: it is a failure of this host's own disk, and reporting
        // it as an absent payload would send a person looking at their repository instead of
        // their filesystem.
        match store.read_payload(digest, length) {
            Ok(bytes) => return Ok(bytes),
            Err(CatalogueError::UnavailableOffline { .. } | CatalogueError::Integrity { .. }) => {}
            Err(other) => return Err(other),
        }
        let id = &enrolled.enrolment.id;
        let accepted = enrolled
            .active
            .ok_or_else(|| CatalogueError::UnavailableOffline {
                detail: format!(
                    "{target} is not cached here and {id} has no activated generation to fetch it \
                     from for an {}",
                    why.as_str()
                ),
            })?;

        // The payload is fetched as the accepted generation named it, from where that generation
        // said it is, and nothing the repository has published since is read. A generation this
        // host accepted, or pinned, stays installable while its bytes are there, and a newer one
        // never stands in for it: the newer generation is a sync's to verify and accept.
        let accepted_target = self
            .db
            .read(|records| records.accepted_target(&enrolled.key, accepted.generation, target))?
            .ok_or_else(|| CatalogueError::NotFound {
                detail: format!("{target} is not in {id}'s accepted generation"),
            })?;
        if accepted_target.record.digest != digest {
            return Err(CatalogueError::Integrity {
                detail: format!(
                    "{target} is pinned at {} and was asked for by {digest}; a payload is fetched \
                     by content hash",
                    accepted_target.record.digest
                ),
            });
        }
        // A payload the host carries is served from the bytes it carries, whatever generation
        // pins it, once the bytes are checked against the digest and length that generation
        // signed: the host's own copy is what an offline install is made from, and nothing is
        // asked of the network. The seed fetches from nowhere else, and a digest it does not carry
        // is a refusal and not an address.
        let embedded = match why {
            Why::Seed(bundle) => Some(bundle),
            Why::Reason(_) => self.embedded.as_ref(),
        }
        .and_then(|bundle| bundle.payload(digest, accepted_target.record.length))
        .map(<[u8]>::to_vec);
        if embedded.is_none() {
            if matches!(why, Why::Seed(_)) {
                return Err(CatalogueError::UnavailableOffline {
                    detail: format!(
                        "{target} is not in the bundle, and a seeded installation fetches nothing \
                         else"
                    ),
                });
            }
            self.refuse_for_tester(&enrolled.key, "a fetch from outside the release")?;
            self.check_reachable(&enrolled.enrolment)?;
        }
        reclaim(
            &mut self.db,
            authority,
            &*self.broker,
            &enrolled.key,
            store,
            accepted_target.record.length,
            target,
            package,
        )?;
        let ledger = ledger_of(store, enrolled, self.limits.get().package)?;
        let bytes = if let Some(bytes) = embedded {
            ledger.check_payload_bytes(bytes.len() as u64, Stage::Declared, target)?;
            ledger.check_payload_bytes(bytes.len() as u64, Stage::Actual, target)?;
            bytes
        } else {
            trust::fetch_accepted(&self.transport, &accepted_target, &ledger).await?
        };
        committed(authority, &Effect::Payload(digest), |permit| {
            store.cache_payload(permit, digest, &bytes)
        })?;
        Ok(bytes)
    }

    /// Checks that a fetch has one of the three reasons section 11 names, and that it holds.
    fn check_reason(
        &self,
        enrolled: &Enrolled,
        environment_id: Option<EnvironmentId>,
        plugin_id: &PluginId,
        version: &PackageVersion,
        package_hash: Option<PayloadDigest>,
        why: Why<'_>,
    ) -> CatalogueResult<()> {
        let id = &enrolled.enrolment.id;
        let reason = match why {
            Why::Reason(reason) => reason,
            // The seed's own reason holds only for the enrolment the seed made.
            Why::Seed(_) => return self.require_seeded(&enrolled.key),
        };
        match reason {
            // The owner asked for it. Whether they may is the ceiling's and the grant's decision,
            // which `install` makes before it gets here.
            FetchReason::ExplicitInstall | FetchReason::ExplicitEnable => Ok(()),
            FetchReason::FullOfflineMirror => {
                if enrolled.enrolment.budgets.full_offline_mirror {
                    Ok(())
                } else {
                    Err(CatalogueError::UnavailableOffline {
                        detail: format!(
                            "{id} does not keep a full offline mirror, so a payload is fetched on \
                             an explicit install or enable or an already-authorised activation"
                        ),
                    })
                }
            }
            // An activation fetches only what this environment already installed and enabled.
            // Anything else would make a matching application enough to pull bytes nobody asked
            // this host to hold.
            FetchReason::AuthorisedActivation => {
                // An unnamed environment or package hash would make this reason its own authority:
                // any enabled installation of the plugin anywhere would answer for the one the
                // caller has. The activation names the exact installation it claims, or it is not
                // an authorised activation at all.
                let (Some(environment), Some(hash)) = (environment_id, package_hash) else {
                    return Err(CatalogueError::InvalidArgument {
                        detail: format!(
                            "an already-authorised activation of {plugin_id} {version} names the \
                             environment and the exact package hash it was authorised for"
                        ),
                    });
                };
                let authorised =
                    self.installation(environment, plugin_id)?
                        .is_some_and(|installation| {
                            installation.enrolment == enrolled.key
                                && installation.version == *version
                                && installation.enabled
                                && installation.package_digest == hash
                        });
                if authorised {
                    Ok(())
                } else {
                    Err(CatalogueError::UnavailableOffline {
                        detail: format!(
                            "{plugin_id} {version} is not installed and enabled for {id} in the \
                             requested environment on this package hash, so a matching application \
                             does not authorise fetching its payloads"
                        ),
                    })
                }
            }
        }
    }

    /// Returns what an owner is shown of what `grant` would let this release do: the publisher's
    /// statement of a native bridge it installs, where the grant holds `native_bridge.install`, the
    /// publisher's own statement of a command integration it declares and the host's exact reading
    /// of it, where the grant holds `command_integration.launch`. All are taken from the manifest
    /// the signed index pins by hash for this exact release.
    ///
    /// The manifest is read from the cache when it is there and fetched by its hash, like the
    /// first thing an installation downloads, when it is not; either way it is held to the length
    /// and hash the index declares and has to agree with the index's own entry for the release. An
    /// owner confirms an installation against these words, so they come from the signed
    /// generation and from nothing a caller supplies.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the repository has no activated generation or its
    /// index does not carry the release, [`CatalogueError::Integrity`] when the hash is not the
    /// one the index declares or the manifest is not the document it names,
    /// [`CatalogueError::UnsafePackage`] when the bridge's or the integration's words hold a label
    /// the host writes before its readings or that reading is longer than an owner is shown whole,
    /// and the refusal a fetch decided when the manifest has to be fetched and cannot be.
    pub async fn grant_statement(
        &mut self,
        id: &RepositoryId,
        plugin_id: &PluginId,
        version: &PackageVersion,
        package_hash: PayloadDigest,
        grant: &InstallationGrant,
    ) -> CatalogueResult<Option<String>> {
        let (store, _lock, enrolled) = self.locked(&self.enrolled(id)?)?;
        let active = enrolled.active.ok_or_else(|| CatalogueError::NotFound {
            detail: format!("{id} has no activated generation yet"),
        })?;
        let index = store.index(&active)?;
        let entry =
            index
                .find(plugin_id, version)
                .cloned()
                .ok_or_else(|| CatalogueError::NotFound {
                    detail: format!("{plugin_id} {version} is not in this repository's index"),
                })?;
        if entry.manifest_digest != package_hash {
            return Err(CatalogueError::Integrity {
                detail: format!(
                    "{plugin_id} {version} is {} in this generation and the request names \
                     {package_hash}",
                    entry.manifest_digest
                ),
            });
        }
        let subject = format!("{} {}", entry.plugin_id, entry.version);
        let length = entry.manifest_size_bytes.get();
        // A release that is installed has its manifest where it is installed, whole and verified
        // against this hash; a host that cannot reach its repository, or has dropped the cached
        // copy, still describes what it asks an owner to confirm.
        let installed = store
            .installed_manifest(entry.manifest_digest)?
            .filter(|bytes| bytes.len() as u64 == length);
        let bytes = match installed
            .map_or_else(|| store.read_payload(entry.manifest_digest, length), Ok)
        {
            Ok(bytes) => bytes,
            Err(CatalogueError::UnavailableOffline { .. } | CatalogueError::Integrity { .. }) => {
                // A manifest of a package for another SDK is not fetched to describe it.
                extract::check_sdk_range(&entry)?;
                let prefix = format!(
                    "{PACKAGE_PREFIX}{}/{}/{}",
                    entry.publisher_id, entry.plugin_name, entry.version
                );
                let package: BTreeSet<PayloadDigest> =
                    std::iter::once(entry.manifest_digest).collect();
                self.fetch(
                    &enrolled,
                    &store,
                    &format!("{prefix}/{MANIFEST_FILE}"),
                    entry.manifest_digest,
                    length,
                    &package,
                    Why::Reason(FetchReason::ExplicitInstall),
                    &Owner::acting(),
                )
                .await?
            }
            Err(other) => return Err(other),
        };
        let manifest: kr_plugin_sdk::plugin::PluginManifest = serde_json::from_slice(&bytes)
            .map_err(|source| CatalogueError::Integrity {
                detail: format!("the manifest of {subject} is not a manifest: {source}"),
            })?;
        extract::reconcile(&entry, &manifest, &subject)?;
        let publisher = Self::publisher_statement(&manifest, grant, &subject)?;
        // A package that declares where its bridge is placed gets the host's reading of it, written
        // from the table the verified manifest pins, which is read only after the range test and
        // by the one function the controller reads it with. A table that cannot be fetched, read
        // or used is a refusal, never a statement without the reading.
        let placement = match manifest
            .native_bridge
            .0
            .as_ref()
            .filter(|_| grant.holds(PluginCapability::NativeBridgeInstall))
        {
            Some(recipe) => {
                self.placement_reading(&enrolled, &store, &entry, &manifest, recipe, &subject)
                    .await?
            }
            None => None,
        };
        Self::manifest_statement(
            &manifest,
            grant,
            publisher.as_deref(),
            placement.as_deref(),
            &subject,
        )
    }

    fn publisher_statement(
        manifest: &kr_plugin_sdk::plugin::PluginManifest,
        grant: &InstallationGrant,
        subject: &str,
    ) -> CatalogueResult<Option<String>> {
        let bridge = manifest
            .native_bridge
            .0
            .as_ref()
            .filter(|_| grant.holds(PluginCapability::NativeBridgeInstall))
            .map(|bridge| bridge.grant_statement.as_str());
        // The integration's own words are the publisher's too, and are shown only where the grant
        // holds the capability that applies the integration.
        let integration_words = manifest
            .command_integration
            .as_ref()
            .filter(|_| grant.holds(PluginCapability::CommandIntegrationLaunch))
            .map(|declared| declared.grant_statement.as_str());
        // The ACP launch's own words are the publisher's too, and are shown only where the grant
        // holds the capability the launch rides on.
        let acp_words = manifest
            .acp_launch
            .as_ref()
            .filter(|_| grant.holds(PluginCapability::CommandIntegrationLaunch))
            .map(|declared| declared.grant_statement.as_str());
        // The host's label tells its reading from the publisher's words, so words that hold it are
        // not shown: the package check refuses them, and a manifest kept from before does too.
        for (words, whose) in [
            (bridge, "the bridge's"),
            (integration_words, "the command integration's"),
            (acp_words, "the ACP launch's"),
        ] {
            if words.is_some_and(|words| {
                words.contains(kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL)
            }) {
                return Err(CatalogueError::UnsafePackage {
                    detail: format!(
                        "{subject} is not a package this host will install: {whose} statement \
                         holds the words the host writes before its own reading of a command \
                         integration"
                    ),
                });
            }
            // The words the host writes before its reading of a placement are the host's too.
            if words.is_some_and(|words| {
                words.contains(kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL)
            }) {
                return Err(CatalogueError::UnsafePackage {
                    detail: format!(
                        "{subject} is not a package this host will install: {whose} statement \
                         holds the words the host writes before its own reading of a placement"
                    ),
                });
            }
            // So are the words the host writes before its reading of an ACP launch.
            if words
                .is_some_and(|words| words.contains(kr_protocol::confirmation::ACP_STATEMENT_LABEL))
            {
                return Err(CatalogueError::UnsafePackage {
                    detail: format!(
                        "{subject} is not a package this host will install: {whose} statement \
                         holds the words the host writes before its own reading of an ACP launch"
                    ),
                });
            }
        }
        // None holds a label by itself. The three are shown as one run of the publisher's words,
        // and a label can still be formed where they join, which the owner would read as the host's.
        let integration_run =
            kr_protocol::confirmation::integration_words(integration_words, acp_words);
        let publisher =
            kr_protocol::confirmation::publisher_words(bridge, integration_run.as_deref());
        for (label, reading_of) in [
            (
                kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL,
                "a command integration",
            ),
            (
                kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL,
                "a placement",
            ),
            (
                kr_protocol::confirmation::ACP_STATEMENT_LABEL,
                "an ACP launch",
            ),
        ] {
            if publisher
                .as_deref()
                .is_some_and(|words| words.contains(label))
            {
                return Err(CatalogueError::UnsafePackage {
                    detail: format!(
                        "{subject} is not a package this host will install: the publisher's \
                         statements of the bridge, the command integration and the ACP launch, \
                         read together, hold the words the host writes before its own reading of \
                         {reading_of}"
                    ),
                });
            }
        }
        Ok(publisher)
    }

    fn manifest_statement(
        manifest: &kr_plugin_sdk::plugin::PluginManifest,
        grant: &InstallationGrant,
        publisher: Option<&str>,
        placement: Option<&str>,
        subject: &str,
    ) -> CatalogueResult<Option<String>> {
        // A release that asks for the integration and declares none is told so in the reading.
        let integration = grant
            .holds(PluginCapability::CommandIntegrationLaunch)
            .then(|| {
                manifest.command_integration.as_ref().map_or_else(
                    || kr_plugin_sdk::integration::NO_INTEGRATION_STATEMENT.to_owned(),
                    kr_plugin_sdk::integration::CommandIntegration::statement,
                )
            });
        if integration.as_ref().is_some_and(|text| {
            text.chars().count() > kr_plugin_sdk::integration::MAX_STATEMENT_CHARS
        }) {
            return Err(CatalogueError::UnsafePackage {
                detail: format!(
                    "{subject} is not a package this host will install: the statement of what \
                     its command integration does is longer than an owner is shown whole"
                ),
            });
        }
        // The reading of an ACP launch stands after the reading of the integration, in its part.
        let integration = integration.map(|reading| {
            kr_protocol::confirmation::integration_reading(
                &reading,
                manifest
                    .acp_launch
                    .as_ref()
                    .map(kr_plugin_sdk::acp_launch::AcpLaunch::statement)
                    .as_deref(),
            )
        });
        let statement = kr_protocol::confirmation::install_statement(
            publisher,
            placement,
            integration.as_deref(),
        );
        if statement
            .as_ref()
            .is_some_and(|text| text.chars().count() > kr_protocol::confirmation::STATEMENT_CHARS)
        {
            return Err(CatalogueError::UnsafePackage {
                detail: format!(
                    "{subject} is not a package this host will install: its whole statement is \
                     longer than an owner is shown whole"
                ),
            });
        }
        Ok(statement)
    }

    /// The host's reading of the placement a release's connector table declares for its bridge,
    /// or `None` for a release that declares none. A configuration key the recipe adds is the
    /// label's one enabling key or it is refused first, whether or not a placement is declared.
    async fn placement_reading(
        &mut self,
        enrolled: &Enrolled,
        store: &Store,
        entry: &IndexEntry,
        manifest: &kr_plugin_sdk::plugin::PluginManifest,
        recipe: &kr_plugin_sdk::plugin::NativeBridge,
        subject: &str,
    ) -> CatalogueResult<Option<String>> {
        use kr_plugin_sdk::plugin::PayloadRole;
        let unsafe_package = |why: String| CatalogueError::UnsafePackage {
            detail: format!(
                "{subject} is not a package this host will install: the placement its table \
                 declares cannot be read to describe it: {why}"
            ),
        };
        // The range test comes first: a table written for another SDK is not read.
        extract::check_sdk_range(entry)?;
        // Where no layout is declared the label's compiled one gives the area, and a label with
        // none gives no area; the key rule reads the same either way, so it runs before any
        // result that makes no statement.
        let compiled_area =
            kr_plugin_sdk::placement::Placement::for_label(recipe.application.as_str())
                .map(|placement| placement.area)
                .unwrap_or_default();
        let refuse_key = |area: &str| -> CatalogueResult<()> {
            match kr_plugin_sdk::placement::key_refusals(recipe, area)
                .into_iter()
                .next()
            {
                Some(refusal) => Err(CatalogueError::UnsafePackage {
                    detail: format!("{subject} is not a package this host will install: {refusal}"),
                }),
                None => Ok(()),
            }
        };
        let Some(payload) = manifest
            .payloads
            .iter()
            .find(|payload| payload.role == PayloadRole::Connector)
        else {
            refuse_key(&compiled_area)?;
            return Ok(None);
        };
        let length = payload.size_bytes.get();
        let bytes = match store.read_payload(payload.digest, length) {
            Ok(bytes) => bytes,
            Err(CatalogueError::UnavailableOffline { .. } | CatalogueError::Integrity { .. }) => {
                let prefix = format!(
                    "{PACKAGE_PREFIX}{}/{}/{}",
                    entry.publisher_id, entry.plugin_name, entry.version
                );
                let package: BTreeSet<PayloadDigest> = std::iter::once(payload.digest).collect();
                self.fetch(
                    enrolled,
                    store,
                    &format!("{prefix}/{}", payload.path),
                    payload.digest,
                    length,
                    &package,
                    Why::Reason(FetchReason::ExplicitInstall),
                    &Owner::acting(),
                )
                .await?
            }
            Err(other) => return Err(other),
        };
        let declared = kr_plugin_sdk::placement::declared_in(&bytes, recipe.application.as_str())
            .map_err(unsafe_package)?;
        match declared {
            Some(placement) => placement
                .statement(recipe)
                .map(Some)
                .map_err(|why| unsafe_package(why.to_string())),
            None => {
                refuse_key(&compiled_area)?;
                Ok(None)
            }
        }
    }

    /// Installs one verified package into one environment, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::install_with`] returns.
    pub async fn install(
        &mut self,
        id: &RepositoryId,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        version: &PackageVersion,
        expected_digest: PayloadDigest,
        grant: InstallationGrant,
    ) -> CatalogueResult<Installation> {
        self.install_with(
            id,
            environment_id,
            plugin_id,
            version,
            expected_digest,
            grant,
            None,
            &mut Change::new(&Owner::acting()),
        )
        .await
        .map(|view| view.installation)
    }

    /// Installs one verified package into one environment.
    ///
    /// The package's payloads are fetched by content hash, verified as a set and activated
    /// atomically before anything is recorded as installed, so a failed installation leaves
    /// whatever was installed before exactly as it was.
    ///
    /// An installation that may do more than the installation it replaces, or, with nothing to
    /// replace, more than its repository's ceiling permits by itself, and every release that
    /// installs a native bridge, needs the owner's confirmation, which the change's authority
    /// carries: it is asked before anything is fetched and again inside the commit.
    ///
    /// `decided_under` is the repository ceiling the caller's decision was made against, where one
    /// was: the ceiling an owner's confirmation was shown. What an installation may do depends on
    /// that ceiling, so an installation whose repository has another one by the time it is held,
    /// or by the time the installation commits, is refused rather than decided under a ceiling
    /// nobody was shown.
    ///
    /// # Errors
    ///
    /// Returns the refusal verification, the budgets, the admission, the package rules or the
    /// ceiling decided, [`CatalogueError::OwnerConfirmationRequired`] when the installation
    /// needs the owner's confirmation and the authority does not carry it, and
    /// [`CatalogueError::InvalidArgument`] when the repository's ceiling is not `decided_under`.
    // The package identity, the environment, the grant and the change each have to be named
    // separately here, because an installation is authorised against all four.
    #[allow(clippy::too_many_arguments)]
    pub async fn install_with(
        &mut self,
        id: &RepositoryId,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        version: &PackageVersion,
        expected_digest: PayloadDigest,
        grant: InstallationGrant,
        decided_under: Option<&CapabilityCeiling>,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        let authority = change.authority;
        authority.check()?;
        let (store, _lock, enrolled) = self.locked(&self.enrolled(id)?)?;
        check_decided_under(id, &enrolled.enrolment.ceiling, decided_under)?;
        let active = enrolled.active.ok_or_else(|| CatalogueError::NotFound {
            detail: format!("{id} has no activated generation yet"),
        })?;
        let index = store.index(&active)?;
        let entry =
            index
                .find(plugin_id, version)
                .cloned()
                .ok_or_else(|| CatalogueError::NotFound {
                    detail: format!("{plugin_id} {version} is not in this repository's index"),
                })?;
        // Pinning and rollback operate on immutable hashes, so the caller states the hash it read
        // and a repository that published something else in between is a refusal, not a surprise.
        if entry.manifest_digest != expected_digest {
            return Err(CatalogueError::Integrity {
                detail: format!(
                    "{plugin_id} {version} is {} in this generation and the request names {}",
                    entry.manifest_digest, expected_digest
                ),
            });
        }
        if let Some(record) = entry.revocation.0.as_ref() {
            return Err(CatalogueError::Untrusted {
                detail: format!(
                    "{plugin_id} {version} is revoked ({:?}): {}",
                    record.reason,
                    record.statement.as_str()
                ),
            });
        }
        // A release of the tester catalogue is the one this build's pin holds, or it is not
        // installed.
        self.db
            .read(|records| tester::refuse_unpinned(&self.trust, records, &enrolled.key, &entry))?;
        // The name this package lists is held by one root, and nothing is fetched for a package
        // under a name another root holds.
        let publishers = BTreeSet::from([entry.publisher_id.to_string()]);
        self.db.read(|records| {
            publisher::check(
                records,
                &self.root,
                &enrolled.key,
                &[&enrolled.enrolment.root],
                &publishers,
                publisher::Doing::Installing,
            )
        })?;
        let previous = self.installation(environment_id, plugin_id)?;
        let previous_honoured = self
            .db
            .read(|records| may_inherit(&self.trust, records, previous.as_ref(), &enrolled.key))?;
        let confirmed = authority.owner_confirmed();
        check_installation(
            &entry,
            &enrolled.enrolment.ceiling,
            &grant,
            previous.as_ref(),
            previous_honoured,
            confirmed,
        )?;

        let package = self
            .activate_locked(
                &enrolled,
                &store,
                Some(environment_id),
                plugin_id,
                version,
                Some(entry.manifest_digest),
                Why::Reason(FetchReason::ExplicitInstall),
                authority,
            )
            .await?;
        // The entry decided what to fetch. What is installed is what the package's own manifest
        // says, and the two have to agree, whether the package was fetched now or was already here.
        extract::reconcile(
            &entry,
            package.manifest(),
            &format!("{plugin_id} {version}"),
        )?;

        let root = self.root.clone();
        let key = enrolled.key.clone();
        let trust = &self.trust;
        committing_checked(
            &mut self.db,
            &*self.broker,
            change,
            // Decided again where the installation commits: another process can have synchronised
            // a repository under another root while the package was fetched.
            |records| {
                // The admission is asked first, so an installation whose admission lapsed is
                // refused for that and not for what the check finds.
                authority.check()?;
                let current =
                    records
                        .enrolment_by_key(&key)?
                        .ok_or_else(|| CatalogueError::NotFound {
                            detail: format!("{id} was removed while {plugin_id} was installed"),
                        })?;
                publisher::check(
                    records,
                    &root,
                    &key,
                    &[&current.enrolment.root],
                    &publishers,
                    publisher::Doing::Installing,
                )
            },
            |changes| {
                // Read again, inside the commit. The enrolment may have changed while the package
                // was fetched, and the installation it replaces may have been pinned or granted
                // in the meantime: the decision is made against what is there now.
                let current =
                    changes
                        .enrolment_by_key(&key)?
                        .ok_or_else(|| CatalogueError::NotFound {
                            detail: format!("{id} was removed while {plugin_id} was installed"),
                        })?;
                check_decided_under(id, &current.enrolment.ceiling, decided_under)?;
                tester::refuse_unpinned(trust, changes, &key, &entry)?;
                let previous = changes.installation(environment_id, plugin_id)?;
                let previous_honoured = may_inherit(trust, changes, previous.as_ref(), &key)?;
                check_installation(
                    &entry,
                    &current.enrolment.ceiling,
                    &grant,
                    previous.as_ref(),
                    previous_honoured,
                    confirmed,
                )?;
                // The ceiling travels with the installation. What this package may do was decided
                // against the repository's ceiling as it stood now, and that answer must not move
                // when the repository's enrolment changes or is removed.
                let mut installation = Installation::from_package(
                    &package,
                    key.clone(),
                    id.clone(),
                    environment_id,
                    grant.clone(),
                    current.enrolment.ceiling.clone(),
                );
                if let Some(previous) = &previous {
                    // Enabling the retained copy after a root change is not
                    // permission to enable a replacement, even at the same hash.
                    installation.enabled = previous.enabled && previous_honoured;
                    installation.pinned =
                        previous.pinned && previous.package_digest == entry.manifest_digest;
                    // The release the installation leaves may still be bound somewhere, and keeps
                    // what it held then as the most a binding on it may use.
                    let left = ReleaseOrigin::of(previous);
                    if previous.package_digest != installation.package_digest
                        || left != ReleaseOrigin::of(&installation)
                    {
                        changes.retire_release(&retired_from(previous, previous_honoured))?;
                    }
                }
                // A release installed again is described by its installation, whose grants the
                // owner confirmed, and no longer by what it held when it was left.
                changes.forget_retired(
                    environment_id,
                    plugin_id,
                    installation.package_digest,
                    &ReleaseOrigin::of(&installation),
                )?;
                changes.install(&installation)?;
                let view = installation_view(&root, changes, installation)?;
                Ok((view.clone(), Transition::Installed(view)))
            },
        )
    }

    /// Enables or disables an installed package, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::set_enabled_with`] returns.
    pub async fn set_enabled(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        enabled: bool,
    ) -> CatalogueResult<Installation> {
        self.set_enabled_with(
            environment_id,
            plugin_id,
            enabled,
            &mut Change::new(&Owner::acting()),
        )
        .await
        .map(|view| view.installation)
    }

    /// Enables or disables an installed package.
    ///
    /// Enabling fetches the package's payloads where they are not cached, which is one of the
    /// three reasons section 11 names. Disabling fetches nothing.
    ///
    /// # Errors
    ///
    /// Returns the refusal the installation, the admission, or the fetch decided.
    pub async fn set_enabled_with(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        enabled: bool,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        let authority = change.authority;
        authority.check()?;
        let installation = self
            .installation(environment_id, plugin_id)?
            .ok_or_else(|| not_installed(plugin_id))?;
        if enabled {
            let enrolled = self
                .db
                .read(|records| records.enrolment_by_key(&installation.enrolment))?;
            match enrolled {
                Some(enrolled) => {
                    let (store, _lock, enrolled) = self.locked(&enrolled)?;
                    self.activate_locked(
                        &enrolled,
                        &store,
                        Some(environment_id),
                        plugin_id,
                        &installation.version,
                        Some(installation.package_digest),
                        Why::Reason(FetchReason::ExplicitEnable),
                        authority,
                    )
                    .await?;
                }
                None => {
                    // The repository was removed. The package is still installed on the hash it
                    // was installed at, and its files are in the directory that enrolment left
                    // behind. There is nothing to fetch and no root to verify a fetch against, so
                    // every file the package declares is checked where it lies: one that is gone
                    // or altered is section 11's own answer, because nothing can fetch it again,
                    // and one this host cannot read is its disk's failure.
                    // The same check holds a complete one to the package limits in force, as one
                    // enabled through its repository is: a limit lowered since it was extracted
                    // refuses it here.
                    let store = self.store_of(&installation);
                    let _lock = store.lock()?;
                    match store
                        .check_package(installation.package_digest, self.limits.get().package)?
                    {
                        PackageCheck::Complete(package) => {
                            admit_kept(
                                &store,
                                *package,
                                &format!("{plugin_id} {}", installation.version),
                            )?;
                        }
                        PackageCheck::PastALimit(limit) => return Err(limit.into()),
                        PackageCheck::Missing { detail } | PackageCheck::Corrupt { detail } => {
                            return Err(CatalogueError::UnavailableOffline {
                                detail: format!(
                                    "{plugin_id} {} is installed from {}, which is no longer \
                                     enrolled, and the package held here is not complete: {detail}",
                                    installation.version, installation.repository
                                ),
                            });
                        }
                    }
                }
            }
        }
        let root = self.root.clone();
        let digest = installation.package_digest;
        committing(&mut self.db, &*self.broker, change, |changes| {
            let mut current = changes
                .installation(environment_id, plugin_id)?
                .ok_or_else(|| not_installed(plugin_id))?;
            // A second enrolment can publish the same bytes under a different grant.
            if current.enrolment != installation.enrolment {
                return Err(CatalogueError::InvalidArgument {
                    detail: format!(
                        "{plugin_id} moved to a different repository before the change took effect"
                    ),
                });
            }
            if current.package_digest != digest {
                return Err(CatalogueError::InvalidArgument {
                    detail: format!(
                        "{plugin_id} moved to {} while it was being enabled",
                        current.package_digest
                    ),
                });
            }
            current.enabled = enabled;
            changes.install(&current)?;
            let view = installation_view(&root, changes, current)?;
            Ok((view.clone(), Transition::Changed(view)))
        })
    }

    /// Replaces one installation's grant, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::set_grant_with`] returns.
    pub fn set_grant(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        grant: InstallationGrant,
    ) -> CatalogueResult<Installation> {
        let installed = self
            .installation(environment_id, plugin_id)?
            .ok_or_else(|| not_installed(plugin_id))?;
        self.set_grant_with(
            environment_id,
            plugin_id,
            installed.package_digest,
            grant,
            &mut Change::new(&Owner::confirming()),
        )
        .map(|view| view.installation)
    }

    /// Replaces one installation's grant, for the exact package it names.
    ///
    /// A grant is about the release the owner was shown, so it names that release's package hash
    /// and is refused, inside the commit, when the installation is on another one. A grant may
    /// name only capabilities the package asks for. It may name fewer: withdrawing one leaves the
    /// installation in place and the capability unavailable, which is what withdrawing is. A grant
    /// that adds anything is the owner's decision, so the change's authority has to carry the
    /// owner's confirmation of it.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the package is not installed here,
    /// [`CatalogueError::InvalidArgument`] when it is installed at another hash,
    /// [`CatalogueError::GrantRequired`] when the new set names a capability the package does not
    /// ask for, and [`CatalogueError::OwnerConfirmationRequired`] for a wider grant without it.
    pub fn set_grant_with(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        package_digest: PayloadDigest,
        grant: InstallationGrant,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        change.authority.check()?;
        let confirmed = change.authority.owner_confirmed();
        let root = self.root.clone();
        let trust = &self.trust;
        committing(&mut self.db, &*self.broker, change, |changes| {
            let mut current = changes
                .installation(environment_id, plugin_id)?
                .ok_or_else(|| not_installed(plugin_id))?;
            if current.package_digest != package_digest {
                return Err(CatalogueError::InvalidArgument {
                    detail: format!(
                        "{plugin_id} is installed at {} and this grant is for {package_digest}",
                        current.package_digest
                    ),
                });
            }
            for capability in grant.capabilities() {
                if !current
                    .requested
                    .iter()
                    .any(|request| request.capability == capability)
                {
                    return Err(CatalogueError::GrantRequired {
                        capability,
                        requirement: format!(
                            "a package that asks for it: {plugin_id} does not request \
                                 {capability}"
                        ),
                    });
                }
            }
            if let Some(added) = current.widening_for_a_statement(&grant) {
                return Err(CatalogueError::GrantRequired {
                    capability: added,
                    requirement: current.install_requirement(added),
                });
            }
            if let Some(added) = current.grant.increase_over(&grant).first().copied()
                && !confirmed
            {
                return Err(CatalogueError::OwnerConfirmationRequired {
                    detail: format!(
                        "granting {added} to {plugin_id} widens what it may do, which is the \
                             owner's decision"
                    ),
                });
            }
            // What this change withdraws is withdrawn from every release the installation left as
            // well, and what it adds is added to none of them: a release no installation holds is
            // one nobody confirmed anything for since.
            let held = ceiling::effective(&current.requested, &current.ceiling, &current.grant);
            let now = ceiling::effective(&current.requested, &current.ceiling, &grant);
            let withdrawn: BTreeSet<PluginCapability> = held.difference(&now).copied().collect();
            // A grant is changed only where every index that the change reaches can be read: the
            // installation's catalogue, and the catalogue of each release the installation left
            // whose cap the change narrows. The worker still needs the recorded cap if a later
            // index read fails after this commit. A disable needs no index entry.
            if let Some(refusal) = unreadable_index_of_a_change(
                &root,
                trust,
                changes,
                environment_id,
                &current,
                &withdrawn,
            )? {
                return Err(refusal);
            }
            changes.narrow_retired(environment_id, plugin_id, &withdrawn)?;
            current.grant = grant;
            changes.install(&current)?;
            let view = installation_view(&root, changes, current)?;
            Ok((view.clone(), Transition::Changed(view)))
        })
    }

    /// Removes an installation, as the owner acting directly, with no count of what held it.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::uninstall_with`] returns.
    pub fn uninstall(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
    ) -> CatalogueResult<Option<u64>> {
        self.uninstall_with(
            environment_id,
            plugin_id,
            None,
            &mut Change::new(&Owner::acting()),
        )
    }

    /// Removes an installation.
    ///
    /// The release it leaves may still be bound, and is retired with what it held, so a binding
    /// on it keeps no more than that and ends at its next admission boundary. A release of an
    /// enrolment this build does not honour, or whose record cannot be read to say, is retired
    /// with no cap: the owner's removal never waits on that read. `counted` is how
    /// many live bindings the workers reported holding the package, and the admission revision
    /// their reports were at: the removal answers with that count only when it commits right
    /// after that revision, and with `None` when another change committed in between or there is
    /// no count.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the package is not installed here.
    pub fn uninstall_with(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        counted: Option<(u64, u64)>,
        change: &mut Change<'_>,
    ) -> CatalogueResult<Option<u64>> {
        change.authority.check()?;
        let trust = &self.trust;
        committing(&mut self.db, &*self.broker, change, |changes| {
            let current = changes
                .installation(environment_id, plugin_id)?
                .ok_or_else(|| not_installed(plugin_id))?;
            let revision = changes.admission_revision()?;
            let affected_bindings = counted
                .filter(|(counted_at, _)| *counted_at == revision)
                .map(|(_, count)| count);
            // A release of an enrolment this build does not honour keeps no cap in its retirement,
            // and so does one whose enrolment's record cannot be read to say: the removal goes on.
            let honoured = tester::honours(trust, changes, &current.enrolment).unwrap_or(false);
            changes.retire_release(&retired_from(&current, honoured))?;
            changes.uninstall(environment_id, plugin_id)?;
            // The first bundle to carry this plugin may arrive after the retirement is collected.
            changes.record_uninstall(self.environment, environment_id, plugin_id)?;
            Ok((
                affected_bindings,
                Transition::Uninstalled {
                    plugin_id: plugin_id.clone(),
                    affected_bindings,
                },
            ))
        })
    }

    /// Pins or unpins an installation to the exact hash it holds, as the owner acting directly.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::pin_package_with`] returns.
    pub fn pin_package(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        package_digest: Option<PayloadDigest>,
    ) -> CatalogueResult<Installation> {
        self.pin_package_with(
            environment_id,
            plugin_id,
            package_digest,
            &mut Change::new(&Owner::acting()),
        )
        .map(|view| view.installation)
    }

    /// Pins or unpins an installation to the exact hash it holds.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogueError::NotFound`] when the package is not installed here, and
    /// [`CatalogueError::InvalidArgument`] when the pin names another hash.
    pub fn pin_package_with(
        &mut self,
        environment_id: EnvironmentId,
        plugin_id: &PluginId,
        package_digest: Option<PayloadDigest>,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        change.authority.check()?;
        let root = self.root.clone();
        committing(&mut self.db, &*self.broker, change, |changes| {
            let mut current = changes
                .installation(environment_id, plugin_id)?
                .ok_or_else(|| not_installed(plugin_id))?;
            current.pinned = current.pinned_to(package_digest)?;
            changes.install(&current)?;
            let view = installation_view(&root, changes, current)?;
            Ok((view.clone(), Transition::Changed(view)))
        })
    }
}

/// Refuses a change under the bundle for an enrolment the seed did not make.
fn require_seeded_in(records: &Records<'_>, key: &EnrolmentKey) -> CatalogueResult<()> {
    if let Some(enrolled) = records.enrolment_by_key(key)?
        && seed::consistent_seed(records, &enrolled)?
    {
        return Ok(());
    }
    Err(CatalogueError::Untrusted {
        detail: "the bundled generation is read only for the repository the seed enrolled"
            .to_owned(),
    })
}

/// Runs one change to the catalogue's records, with its receipt, in one transaction inside the
/// admitting authority's commit.
///
/// Files a change relies on are published before this, each in a commit of its own, so the row
/// that names a file never commits before the file is whole and flushed.
///
/// A change that can alter what is admitted raises the admission revision in the same
/// transaction, so the change and the revision that makes the workers hear of it commit together.
/// And a release an installation left is forgotten here once no worker holds it: every worker has
/// reported at the revision this change leaves, and none of those reports lists it. A worker that
/// has not reported there may have bound it after its last report, while it was still admitted,
/// so nothing is forgotten while one is pending.
fn committing<T>(
    db: &mut Db,
    broker: &dyn BrokerBridge,
    change: &mut Change<'_>,
    apply: impl FnOnce(&Changes<'_>) -> CatalogueResult<(T, Transition)>,
) -> CatalogueResult<T> {
    committing_checked(db, broker, change, |_| Ok(()), apply)
}

/// As [`committing`], with `check` run first: under the write lock the change holds, so what it
/// reads is what the change then writes over, and before the admitting authority is asked.
///
/// The admitting authority holds the daemon's registration of the caller for as long as the commit
/// runs. A decision that reads files and scans records, as the publisher's name does, is made here,
/// outside that hold, and the commit only writes.
fn committing_checked<T>(
    db: &mut Db,
    broker: &dyn BrokerBridge,
    change: &mut Change<'_>,
    check: impl FnOnce(&Records<'_>) -> CatalogueResult<()>,
    apply: impl FnOnce(&Changes<'_>) -> CatalogueResult<(T, Transition)>,
) -> CatalogueResult<T> {
    let authority = change.authority;
    let settlement = &mut change.settlement;
    // The write lock first. Whatever wait there is for another writer happens here, before the
    // authority is asked for the last time, so no wait comes between its answer and the change.
    let pending = db.begin()?;
    pending.read(check)?;
    committed(authority, &Effect::Records, move |permit| {
        pending.run(permit, |changes| {
            finish_change(changes, broker, settlement, apply)
        })
    })
}

fn finish_change<T>(
    changes: &Changes<'_>,
    broker: &dyn BrokerBridge,
    settlement: &mut Option<Settlement<'_>>,
    apply: impl FnOnce(&Changes<'_>) -> CatalogueResult<(T, Transition)>,
) -> CatalogueResult<T> {
    let (value, transition) = apply(changes)?;
    if transition.alters_admissions() {
        changes.raise_admission_revision()?;
    }
    let live = broker.live_packages(changes.admission_revision()?);
    if live.pending.is_empty() {
        changes.forget_retired_except(&live.releases.iter().map(LiveRelease::key).collect())?;
    }
    // The tester origin the seed kept for an old root goes with the last installation and
    // the last retired release of its key, and not before.
    changes.forget_unused_tester_origins()?;
    if let Some(settlement) = settlement.as_mut() {
        let result = (settlement.render)(&transition)?;
        changes.settle_applied(&settlement.key, &result, settlement.now_ms)?;
    }
    Ok(value)
}

/// Makes room for `length` more bytes, without touching a live-bound or pinned payload.
///
/// What is protected is read under the database's write lock, from the records as they are then,
/// and the payloads are removed before that lock is released. A pin another catalogue commits is
/// therefore ordered wholly before this reclaim, which sees it, or wholly after it, when there was
/// nothing of it yet to protect. A protection set read before a wait and used after it would let a
/// pin made in between lose the payloads it pins.
#[allow(clippy::too_many_arguments)]
fn reclaim(
    db: &mut Db,
    authority: &dyn Authority,
    broker: &dyn BrokerBridge,
    key: &EnrolmentKey,
    store: &Store,
    length: u64,
    subject: &str,
    also_protected: &BTreeSet<PayloadDigest>,
) -> CatalogueResult<()> {
    let pending = db.begin()?;
    let plan = pending.read(|records| {
        let enrolled = records
            .enrolment_by_key(key)?
            .ok_or_else(|| CatalogueError::NotFound {
                detail: "the repository was removed while it was being fetched from".to_owned(),
            })?;
        // A reclaim that has to remove nothing asks nothing about what is protected: a live
        // package this host cannot name holds up only the removals it would have to be weighed
        // against.
        // Reclaim measures what the directory holds; it checks no package against a limit.
        let ledger = ledger_of(store, &enrolled, PackageLimits::format())?;
        if ledger
            .check_payload_bytes(length, Stage::Declared, subject)
            .is_ok()
        {
            return Ok(store::ReclaimPlan::default());
        }
        // What the workers hold is asked at the admission revision this transaction reads, so a
        // change committed and not yet announced to them already counts. A worker that has not
        // reported there may hold a release nothing here describes, and removing anything while
        // one has not would be removing on a guess: the reclaim waits, and removes nothing.
        let live = broker.live_packages(records.admission_revision()?);
        if !live.pending.is_empty() {
            return Err(CatalogueError::Unreconciled {
                detail: format!(
                    "making room for {subject} waits for {} to say what they hold; nothing was \
                     removed, and the same request succeeds once each has answered or ended",
                    live.pending.join(", ")
                ),
            });
        }
        let live: Vec<PayloadDigest> = live
            .releases
            .iter()
            .map(|release| release.package_digest)
            .collect();
        // A package's hash names its manifest. Protecting only that would leave the component and
        // the assets a live binding actually runs on evictable, so every payload of a protected
        // package is protected with it.
        let mut protected: BTreeSet<PayloadDigest> =
            install::protected_payloads(&records.installations()?, &live, |package| {
                store.package_payloads(package)
            })?
            .into_iter()
            .collect();
        protected.extend(also_protected.iter().copied());
        // A pinned generation is what a pin holds the repository at, so everything that
        // generation references stays too. A pinned index this host cannot read stops the
        // reclaim: evicting without knowing what the pin protects is what a pin forbids.
        if let Some(pinned) = enrolled.enrolment.pinned_generation
            && let Some(active) = enrolled.active
            && active.generation == pinned.get()
        {
            for entry in &store.index(&active)?.entries {
                protected.insert(entry.manifest_digest);
                protected.extend(entry.payloads.iter().map(|payload| payload.digest));
            }
        }
        store.plan_reclaim(length, &ledger, &protected, subject)
    })?;
    if plan.is_empty() {
        return Ok(());
    }
    let effect = Effect::Reclaim {
        packages: plan.packages(),
        payloads: plan.payloads(),
        bytes: plan.bytes(),
    };
    committed(authority, &effect, |permit| store.remove(permit, &plan))?;
    // The lock is released only now, after the removal: nothing in the transaction changed, so
    // dropping it commits nothing.
    drop(pending);
    Ok(())
}

/// Gives back a package that is already here, once the package check of its directory passes: the
/// check that the worker runs on an installed package before it runs a connector. A package whose
/// files are whole may still be one that this host's worker refuses (another host with other rules
/// extracted it into the same store), and an installation never records such a package. A refusal
/// has the check's own words.
///
/// # Errors
///
/// Returns [`CatalogueError::UnsafePackage`] listing every finding of the check.
fn admit_kept(
    store: &Store,
    package: ReadyPackage,
    subject: &str,
) -> CatalogueResult<ReadyPackage> {
    extract::check_staged(&store.package_dir(package.digest()), subject)?;
    Ok(package)
}

/// Checks that an installation may proceed: the ceiling and the grant, the pin on what it
/// replaces, and whether the owner's confirmation it needs is there.
///
/// An installation needs the owner's confirmation where it may do anything the installation it
/// replaces did not, or, with nothing to replace, anything its repository's ceiling does not permit
/// by itself; and every release that asks for a native bridge needs one, because a native bridge
/// runs under the application's own permissions and outside the component sandbox. `plugin.grant`
/// takes the same confirmation for every widening, so removing a package and installing it again
/// is not a way around it.
///
/// What an installation held counts only where this build honours the enrolment it came through:
/// where it does not, as after a change of the tester root, the comparison is against the
/// repository's ceiling alone and every grant is asked again.
fn check_installation(
    entry: &IndexEntry,
    repository_ceiling: &CapabilityCeiling,
    grant: &InstallationGrant,
    previous: Option<&Installation>,
    previous_honoured: bool,
    confirmed: bool,
) -> CatalogueResult<()> {
    check_installation_rules(
        entry,
        repository_ceiling,
        grant,
        previous,
        previous_honoured,
        confirmed,
        true,
    )
}

/// A new tester key requires fresh consent even when the old key has lost
/// its origin records. An owner move still honours the previous release.
fn may_inherit(
    trust: &SeedTrust,
    records: &Records<'_>,
    previous: Option<&Installation>,
    destination: &EnrolmentKey,
) -> CatalogueResult<bool> {
    let Some(previous) = previous else {
        return Ok(true);
    };
    if previous.enrolment != *destination
        && tester::origin(records, destination)? == tester::Origin::Tester
    {
        return Ok(false);
    }
    tester::honours(trust, records, &previous.enrolment)
}

/// The refusal of a change to one installation's grant while an index that the change reaches
/// cannot be read, or `None` where every one of them reads.
///
/// The change reaches the index of the installation's catalogue, and the index of the catalogue of
/// each release the installation left whose cap it narrows (`withdrawn` is what it takes away).
/// A release of an enrolment this build does not honour keeps an empty cap and its end
/// whatever its index says, so no index is read for it.
///
/// # Errors
///
/// Returns [`CatalogueError::StorageUnavailable`] when a record cannot be read.
fn unreadable_index_of_a_change(
    root: &Path,
    trust: &SeedTrust,
    records: &Records<'_>,
    environment_id: EnvironmentId,
    installation: &Installation,
    withdrawn: &BTreeSet<PluginCapability>,
) -> CatalogueResult<Option<CatalogueError>> {
    let refusal = |which: String, error: &CatalogueError| CatalogueError::StorageUnavailable {
        detail: format!(
            "the grant of {} was not changed: the index of {which} cannot be read now ({error}); \
             disabling the package reaches the running integration at once, and the grant can be \
             changed when the index reads again",
            installation.plugin_id
        ),
    };
    let mut checked = BTreeSet::new();
    if tester::honours(trust, records, &installation.enrolment)? {
        checked.insert(installation.enrolment.clone());
        if let Err(error) = admission::current_lookup(
            root,
            records,
            &installation.enrolment,
            &installation.plugin_id,
            installation.package_digest,
        )? {
            return Ok(Some(refusal(
                format!("its catalogue {}", installation.repository),
                &error,
            )));
        }
    }
    for row in records.retired_releases(environment_id)? {
        let key = &row.origin.enrolment_key;
        if row.plugin_id != installation.plugin_id
            || row.cap.is_disjoint(withdrawn)
            || checked.contains(key)
        {
            continue;
        }
        checked.insert(key.clone());
        if !tester::honours(trust, records, key)? {
            continue;
        }
        if let Err(error) =
            admission::current_lookup(root, records, key, &row.plugin_id, row.package_digest)?
        {
            return Ok(Some(refusal(
                format!(
                    "the catalogue {}, which an earlier release of it came through,",
                    row.origin.repository_id
                ),
                &error,
            )));
        }
    }
    Ok(None)
}

/// What the seed holds an installation to: every rule of [`check_installation`] for a package
/// with an empty grant and nothing to replace, except that every capability past the repository's
/// ceiling has to be granted. The seed grants nothing, so those stay permission-required and
/// effective to no one until the owner grants them.
pub(crate) fn check_seeded_installation(
    entry: &IndexEntry,
    repository_ceiling: &CapabilityCeiling,
) -> CatalogueResult<()> {
    check_installation_rules(
        entry,
        repository_ceiling,
        &InstallationGrant::none(),
        None,
        true,
        false,
        false,
    )
}

fn check_installation_rules(
    entry: &IndexEntry,
    repository_ceiling: &CapabilityCeiling,
    grant: &InstallationGrant,
    previous: Option<&Installation>,
    previous_honoured: bool,
    confirmed: bool,
    every_capability_granted: bool,
) -> CatalogueResult<()> {
    // A grant names only what the package asks for. A grant for anything else would be authority
    // an installation holds with nothing in the package to use it, waiting for a later release to
    // ask for it without anybody deciding again.
    for capability in grant.capabilities() {
        if !entry
            .capabilities
            .iter()
            .any(|request| request.capability == capability)
        {
            return Err(CatalogueError::GrantRequired {
                capability,
                requirement: format!(
                    "a package that asks for it: {} does not request {capability}",
                    entry.plugin_id
                ),
            });
        }
    }
    if every_capability_granted {
        ceiling::check_installable(&entry.capabilities, repository_ceiling, grant)?;
    }
    // A pin holds an installation at the hash it names. Installing something else over it is the
    // pin's decision to make, not the install's.
    if let Some(previous) = previous
        && previous.pinned
        && previous.package_digest != entry.manifest_digest
    {
        return Err(CatalogueError::InvalidArgument {
            detail: format!(
                "{} is pinned to {}; unpin it before installing {}",
                entry.plugin_id, previous.package_digest, entry.version
            ),
        });
    }
    if confirmed {
        return Ok(());
    }
    // What the installation may do is compared as effective sets rather than as grant lists, and
    // the previous set under the ceiling the previous release was installed under: a release that
    // newly requests something the ceiling already permits, a wider enrolment, and a move between
    // repositories must not make an increase look like something already held. An installation
    // that came through an enrolment this build does not honour holds nothing that counts: its
    // grants were the old root's, and they are asked again.
    let proposed = ceiling::effective(&entry.capabilities, repository_ceiling, grant);
    let (held, against) = match previous.filter(|_| previous_honoured) {
        Some(previous) => (
            ceiling::effective(&previous.requested, &previous.ceiling, &previous.grant),
            "the installed release",
        ),
        None => (
            ceiling::effective(
                &entry.capabilities,
                repository_ceiling,
                &InstallationGrant::none(),
            ),
            "its repository's ceiling",
        ),
    };
    if let Some(added) = proposed.difference(&held).next().copied() {
        return Err(CatalogueError::OwnerConfirmationRequired {
            detail: format!(
                "installing {} {} lets it do {added}, which {against} did not permit; that is the \
                 owner's decision, confirmed for this exact package and grant",
                entry.plugin_id, entry.version
            ),
        });
    }
    // What a native bridge installs and what a command integration adds are in the release itself,
    // so a grant held from an earlier release says nothing about this one.
    if let Some(capability) = proposed
        .iter()
        .copied()
        .find(|capability| capability.confirmed_on_every_release())
    {
        return Err(CatalogueError::OwnerConfirmationRequired {
            detail: format!(
                "{} {} asks for {capability}, which changes what runs under the application's own \
                 permissions and outside the component sandbox; every release that asks for it is \
                 the owner's decision, confirmed for this exact package and grant",
                entry.plugin_id, entry.version
            ),
        });
    }
    Ok(())
}

/// Refuses an installation decided under another ceiling than the one its repository has now.
fn check_decided_under(
    id: &RepositoryId,
    ceiling: &CapabilityCeiling,
    decided_under: Option<&CapabilityCeiling>,
) -> CatalogueResult<()> {
    match decided_under {
        Some(decided) if decided != ceiling => Err(CatalogueError::InvalidArgument {
            detail: format!(
                "{id}'s ceiling is not the one this installation was decided under; it changed \
                 since, and the installation is decided again under the ceiling it has now"
            ),
        }),
        _ => Ok(()),
    }
}

/// Returns what a sync or a fetch measures against: the enrolment's budgets and what its
/// directory holds now, its cached payloads and the packages extracted from them.
///
/// Counted from the directory each time rather than carried: a count kept in memory drifts from
/// the directory whenever another writer changes it, and a budget nobody can explain is the
/// result.
fn ledger_of(
    store: &Store,
    enrolled: &Enrolled,
    limits: PackageLimits,
) -> CatalogueResult<BudgetLedger> {
    let mut ledger = BudgetLedger::new(enrolled.enrolment.budgets).with_package_limits(limits);
    for size in store
        .cached_payloads()?
        .values()
        .chain(store.package_trees()?.values())
    {
        ledger.add_payload_bytes(*size);
    }
    if let Some(active) = enrolled.active {
        ledger.accept_metadata(active.index_bytes, active.entries);
    }
    Ok(ledger)
}

/// Returns what the retention budgets measure of each generation a repository keeps.
fn retained(kept: &[KeptGeneration]) -> Vec<Retained> {
    kept.iter()
        .map(|kept| Retained {
            generation: kept.generation,
            index_bytes: kept.index_bytes,
        })
        .collect()
}

fn accepted_of(active: Option<ActiveGeneration>) -> Option<(RepositoryGeneration, PayloadDigest)> {
    active.map(|active| {
        (
            RepositoryGeneration::new(active.generation),
            active.index_digest,
        )
    })
}

fn repository_view(enrolled: Enrolled) -> RepositoryView {
    RepositoryView {
        enrolment: enrolled.enrolment,
        active: enrolled.active,
    }
}

/// Builds what a caller is told about one installation.
fn installation_view(
    root: &Path,
    records: &Records<'_>,
    installation: Installation,
) -> CatalogueResult<InstallationView> {
    // Whether the release is revoked is what its repository's current generation says about its
    // exact package hash. A repository that is no longer enrolled, or has no generation, publishes
    // nothing about it; an index this host cannot read says nothing either, and the view says why.
    let (revoked, index_unreadable) = match admission::current_lookup(
        root,
        records,
        &installation.enrolment,
        &installation.plugin_id,
        installation.package_digest,
    )? {
        Ok(entry) => (
            entry.is_some_and(|entry| !entry.accepts_new_bindings()),
            None,
        ),
        Err(error) => (
            false,
            Some(
                NotAdmitted {
                    plugin_id: installation.plugin_id.clone(),
                    package_digest: installation.package_digest,
                    reason: admission::index_unreadable(&installation.repository, &error),
                }
                .detail(),
            ),
        ),
    };
    let decisions = ceiling::decide(
        &installation.requested,
        &installation.ceiling,
        &installation.grant,
    );
    Ok(InstallationView {
        installation,
        revoked,
        decisions,
        index_unreadable,
    })
}

/// The record of a release an installation leaves, with the most a binding on it may use: what the
/// installation's grants made effective, or nothing where this build does not honour the
/// enrolment the installation came through.
fn retired_from(installation: &Installation, honoured: bool) -> db::RetiredRelease {
    db::RetiredRelease {
        environment_id: installation.environment_id,
        plugin_id: installation.plugin_id.clone(),
        package_digest: installation.package_digest,
        origin: ReleaseOrigin::of(installation),
        cap: if honoured {
            ceiling::effective(
                &installation.requested,
                &installation.ceiling,
                &installation.grant,
            )
        } else {
            std::collections::BTreeSet::new()
        },
    }
}

fn not_enrolled(id: &RepositoryId) -> CatalogueError {
    CatalogueError::NotFound {
        detail: format!("{id} is not enrolled"),
    }
}

fn not_installed(plugin_id: &PluginId) -> CatalogueError {
    CatalogueError::NotFound {
        detail: format!("{plugin_id} is not installed in this environment"),
    }
}

/// What the unit tests run just after a sync has read which repository it is for and before it
/// waits for that repository's store, to reach a sync another one moves on in between.
#[cfg(test)]
pub(crate) mod sync_pause {
    use std::cell::RefCell;

    type Then = Box<dyn FnOnce()>;

    thread_local! {
        static AFTER_READ: RefCell<Option<Then>> = const { RefCell::new(None) };
    }

    /// Runs `then` once, the next time a sync on this thread has read its enrolment.
    pub(crate) fn once(then: impl FnOnce() + 'static) {
        AFTER_READ.with(|after| *after.borrow_mut() = Some(Box::new(then)));
    }

    pub(crate) fn run() {
        if let Some(then) = AFTER_READ.with(|after| after.borrow_mut().take()) {
            then();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::flush_fault;
    use kr_plugin_sdk::limits::RepositoryBudgets;
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::receipt::ReceiptState;

    /// The transport a test opens its catalogue with: repositories on the internal disk, read by
    /// `file` URL, and nothing fetched over a network.
    fn local() -> Arc<dyn tough::Transport + Send + Sync> {
        Arc::new(transport::RepositoryTransport::local_only(
            "a test reads its repositories from disk",
        ))
    }

    /// Another writer settles the plugin after the seed has prepared the package.
    #[tokio::test]
    async fn the_seed_checks_for_a_removal_again_at_commit() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = crate::test_support::Generation::build(
            home.path(),
            crate::test_support::GenerationSpec::default(),
        )
        .await;
        let bundle = crate::test_support::seed_bundle(&generation);
        let mut catalogue =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("opens");
        let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        catalogue.before_seed_commit = Some(|root, environment, plugin| {
            let mut db = Db::open(root).expect("another connection");
            let pending = db.begin().expect("a change");
            committed(&Owner::acting(), &Effect::Records, |permit| {
                pending.run(permit, |changes| {
                    changes.record_uninstall(None, environment, plugin)
                })
            })
            .expect("the owner's decision commits");
        });
        let outcome = catalogue
            .seed(&bundle, environment, RepositoryBudgets::defaults())
            .await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(catalogue.before_seed_commit.is_none());
        assert!(outcome.skipped.is_empty());
        assert!(
            outcome.installed.is_empty(),
            "the commit respects the intervening removal"
        );
    }

    /// Copies the published development generation onto the internal disk and enrols it.
    fn development() -> (tempfile::TempDir, Catalogue, RepositoryId) {
        let home = tempfile::tempdir().expect("a temporary directory");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/plugins/catalogue/development");
        let copy = home.path().join("development");
        let mut pending = vec![fixture.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).expect("readable").flatten() {
                let source = entry.path();
                if source.is_dir() {
                    pending.push(source);
                    continue;
                }
                let destination = copy.join(source.strip_prefix(&fixture).expect("inside"));
                std::fs::create_dir_all(destination.parent().expect("a parent")).expect("writable");
                std::fs::copy(&source, &destination).expect("copyable");
            }
        }
        let id = RepositoryId::new("development").expect("a valid identifier");
        let location = |name: &str| {
            url::Url::from_directory_path(copy.join(name)).expect("an absolute directory")
        };
        let enrolment = Enrolment::new(
            id.clone(),
            RepositoryKind::Local,
            location("metadata"),
            location("targets"),
            std::fs::read(copy.join("root.json")).expect("a root"),
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .expect("an enrolment");
        let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local())
            .expect("an openable catalogue");
        catalogue
            .enrol(enrolment, true)
            .expect("the owner adopted the root");
        (home, catalogue, id)
    }

    /// The bundled generation is read only for the enrolment the seed made: a sync through the
    /// bundle, and a fetch for the seed's own reason, of an owner's enrolment are refused before
    /// anything is read or kept, whatever root that enrolment holds.
    #[tokio::test]
    async fn the_bundle_is_read_only_for_the_enrolment_the_seed_made() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = crate::test_support::Generation::build(
            home.path(),
            crate::test_support::GenerationSpec::default(),
        )
        .await;
        let bundle = crate::test_support::seed_bundle(&generation);
        let (mut catalogue, id) = enrolled_generation(home.path(), &generation);
        let enrolled = catalogue
            .enrolled(&id)
            .expect("an enrolment of the owner's");
        let before = catalogue.repository(&id).expect("records");

        let owner = Owner::acting();
        let mut change = Change::new(&owner);
        let refused = catalogue
            .sync_from(&id, &mut change, Via::Bundle(&bundle))
            .await
            .expect_err("the owner's enrolment is not the seed's to read");
        assert!(
            matches!(refused, CatalogueError::Untrusted { .. }),
            "{refused}"
        );
        assert!(
            catalogue
                .check_reason(
                    &enrolled,
                    None,
                    &PluginId::new("kalareach/example-declarative").expect("an identifier"),
                    &PackageVersion::parse("0.1.0").expect("a version"),
                    None,
                    Why::Seed(&bundle),
                )
                .is_err(),
            "the seed's own reason holds only for the enrolment the seed made"
        );
        assert_eq!(catalogue.repository(&id).expect("records"), before);
        assert!(catalogue.active(&id).expect("records").is_none());
    }

    /// A kept root that resets the role floors says so until a verified checkpoint is published,
    /// and the working copy the next verification starts from leaves those floors out.
    ///
    /// KR-REQ-11.07, the root progress a verification keeps: a root recorded with the reset it
    /// owes stays owed when a later root changes nothing, the working copy made for the reset
    /// leaves the timestamp and snapshot floors out, and only the sync that publishes a verified
    /// checkpoint settles it.
    #[tokio::test]
    async fn a_reset_kept_with_a_root_is_owed_until_a_checkpoint_is_published() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let [served, intermediate, newest] = three_roots(home.path()).await;
        let (mut catalogue, id) = enrolled_generation(home.path(), &served);
        catalogue.sync(&id).await.expect("a generation");
        let enrolled = catalogue.enrolled(&id).expect("enrolled");
        let store = catalogue.store(&id).expect("enrolled");
        let key = &enrolled.key;
        let owed = |catalogue: &Catalogue| {
            catalogue
                .db
                .read(|records| records.trust_reset(key))
                .expect("readable")
        };
        let set_root = |catalogue: &mut Catalogue, root: &[u8], reset: bool| {
            let pending = catalogue.db.begin().expect("the write lock");
            committed(&Owner::acting(), &Effect::Records, move |permit| {
                pending.run(permit, |changes| changes.set_root(key, root, reset))
            })
            .expect("recorded");
        };
        assert!(!owed(&catalogue));
        set_root(&mut catalogue, &intermediate.root_bytes(), true);
        assert!(owed(&catalogue));
        set_root(&mut catalogue, &newest.root_bytes(), false);
        assert!(
            owed(&catalogue),
            "a later root that changes nothing does not clear it"
        );

        // The copy holds what the client reads back: the two floors and the time it last saw. The
        // documents it writes afresh on every load, the top-level targets among them, are not
        // carried into it.
        let floors = |working: &crate::store::WorkingDatastore| {
            [
                "timestamp.json",
                "snapshot.json",
                "latest_known_time.json",
                "targets.json",
            ]
            .map(|role| working.path().join(role).is_file())
        };
        assert!(store.datastore().join("targets.json").is_file());
        assert_eq!(
            floors(&store.working_datastore(false).expect("a copy")),
            [true, true, true, false]
        );
        assert_eq!(
            floors(&store.working_datastore(true).expect("a copy")),
            [false, false, true, false],
            "the reset leaves the timestamp and snapshot floors out of the copy"
        );

        // The repository publishes what the root it is on now signs.
        served.replace_with(&newest);
        catalogue.sync(&id).await.expect("verified again");
        assert!(
            !owed(&catalogue),
            "a published checkpoint settles the reset"
        );
    }

    /// A repository published at root 1 with generation 1, and two later states of it: generation
    /// 2 under root 2, and generation 3 under root 3 with root 2 still published, each root signed
    /// by the one before it. A client that trusts root 1 reaches root 3 through root 2.
    async fn three_roots(home: &Path) -> [crate::test_support::Generation; 3] {
        use crate::test_support::{Generation, GenerationSpec, KeySet};
        let keys = [KeySet::generate(), KeySet::generate(), KeySet::generate()];
        let first = Generation::build(
            &home.join("root-1"),
            GenerationSpec {
                keys: Some(keys[0].clone()),
                ..GenerationSpec::default()
            },
        )
        .await;
        let under_root_2 = GenerationSpec {
            generation: 2,
            root_version: 2,
            keys: Some(keys[1].clone()),
            previous_keys: Some(keys[0].clone()),
            ..GenerationSpec::default()
        };
        let second = Generation::build(&home.join("root-2"), under_root_2.clone()).await;
        let third = Generation::build(&home.join("root-3"), under_root_2).await;
        third
            .rotate_to(GenerationSpec {
                generation: 3,
                root_version: 3,
                keys: Some(keys[2].clone()),
                ..GenerationSpec::default()
            })
            .await;
        [first, second, third]
    }

    /// The version of the root a repository's enrolment trusts now.
    fn trusted_root(catalogue: &Catalogue, id: &RepositoryId) -> u64 {
        let root = catalogue.enrolled(id).expect("enrolled").enrolment.root;
        serde_json::from_slice::<tough::schema::Signed<tough::schema::Root>>(&root)
            .expect("a root")
            .signed
            .version
            .get()
    }

    /// Syncs `id` on `second`, which has synchronised generation 1 of `served`, while a sync in
    /// another catalogue on the same directory runs whole in between: after `second` has read its
    /// enrolment and before it waits for the store, as a sync in another process would.
    ///
    /// The other sync is served `newest`, which moves the repository through roots 2 and 3 to
    /// generation 3. `second` is then served `then_served`.
    async fn sync_after_another_moved_on(
        second: &mut Catalogue,
        id: &RepositoryId,
        served: &crate::test_support::Generation,
        newest: &crate::test_support::Generation,
        then_served: &crate::test_support::Generation,
    ) -> CatalogueResult<SyncOutcome> {
        served.replace_with(newest);
        let directory = second.root().to_path_buf();
        let (location, then_served) = (served.directory(), then_served.directory());
        let first_id = id.clone();
        sync_pause::once(move || {
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime");
                let mut first = Catalogue::open(&directory, local()).expect("a second catalogue");
                runtime
                    .block_on(first.sync(&first_id))
                    .expect("roots 2 and 3, and generation 3");
            })
            .join()
            .expect("the first sync finished");
            std::fs::remove_dir_all(&location).expect("removable");
            crate::test_support::copy_tree(&then_served, &location);
        });
        second.sync(id).await
    }

    /// Two syncs each read the enrolment before either holds the store. The first moves the
    /// repository through roots 2 and 3 to generation 3; the second is then served a repository
    /// that withholds root 3. The second moves nothing back: not the root, not the floors of the
    /// accepted checkpoint and not the generation.
    #[tokio::test]
    async fn a_sync_another_moved_on_while_it_waited_takes_back_no_root_or_checkpoint() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let [served, intermediate, newest] = three_roots(home.path()).await;
        let (mut second, id) = enrolled_generation(home.path(), &served);
        second.sync(&id).await.expect("generation 1");

        sync_after_another_moved_on(&mut second, &id, &served, &newest, &intermediate)
            .await
            .expect_err("a repository that withholds the newest root moves nothing on");

        assert_eq!(trusted_root(&second, &id), 3, "the root went back");
        assert_eq!(floors(&second, &id), (3, 3), "the checkpoint went back");
        assert_eq!(
            second
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(3)
        );
    }

    /// Two syncs each read the enrolment before either holds the store, and both are served the
    /// repository at root 3. The second starts from the root the first moved it to, so it finds
    /// nothing to move on and succeeds, rather than walking the chain again from root 1 to a root
    /// it may not record twice.
    #[tokio::test]
    async fn a_sync_starts_from_the_root_another_moved_it_to_while_it_waited() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let [served, _, newest] = three_roots(home.path()).await;
        let (mut second, id) = enrolled_generation(home.path(), &served);
        second.sync(&id).await.expect("generation 1");

        let outcome = sync_after_another_moved_on(&mut second, &id, &served, &newest, &newest)
            .await
            .expect("the repository as the first sync found it");

        assert_eq!(outcome.generation.get(), 3);
        assert_eq!(trusted_root(&second, &id), 3);
        assert_eq!(floors(&second, &id), (3, 3));
        let key = second.enrolled(&id).expect("enrolled").key;
        assert!(
            !second
                .db
                .read(|records| records.trust_reset(&key))
                .expect("readable"),
            "nothing is owed"
        );
    }

    /// A root is recorded only over an older one. A root of the version already trusted, or of an
    /// earlier one, is refused, and the root trusted now stays.
    #[tokio::test]
    async fn a_root_no_newer_than_the_one_trusted_is_refused() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let [served, intermediate, newest] = three_roots(home.path()).await;
        let (mut catalogue, id) = enrolled_generation(home.path(), &served);
        let enrolled = catalogue.enrolled(&id).expect("enrolled");
        let key = &enrolled.key;
        let set_root = |catalogue: &mut Catalogue, root: &[u8]| {
            let pending = catalogue.db.begin().expect("the write lock");
            committed(&Owner::acting(), &Effect::Records, move |permit| {
                pending.run(permit, |changes| changes.set_root(key, root, false))
            })
        };
        set_root(&mut catalogue, &newest.root_bytes()).expect("root 3 over root 1");
        for (root, version) in [
            (intermediate.root_bytes(), 2),
            (newest.root_bytes(), 3),
            (served.root_bytes(), 1),
        ] {
            let refusal = set_root(&mut catalogue, &root).expect_err("no newer than root 3");
            assert!(
                matches!(&refusal, CatalogueError::Untrusted { detail }
                    if detail.contains(&format!("version {version}"))
                        && detail.contains("version 3")),
                "{refusal:?}"
            );
        }
        assert_eq!(trusted_root(&catalogue, &id), 3);
    }

    /// Arranges for a sync to move `id` on to its next generation just before the next index
    /// document is opened on this thread, keeping only the new generation: the commit that moves
    /// the repository and stops naming the old generation, then the old document's removal.
    fn a_sync_moves_on_before_the_next_index_read(catalogue: &Catalogue, id: &RepositoryId) -> u64 {
        let enrolled = catalogue.enrolled(id).expect("enrolled");
        let store = catalogue.store(id).expect("enrolled");
        let first = enrolled.active.expect("a generation");
        let mut index = store.index(&first).expect("readable");
        index.generation = RepositoryGeneration::new(first.generation + 1);
        let rendered = index
            .canonical_json()
            .expect("a renderable index")
            .into_bytes();
        let (index_digest, index_bytes) =
            committed(&Owner::acting(), &Effect::Index(id.clone()), |permit| {
                store.write_index(permit, &rendered)
            })
            .expect("written");
        let next = ActiveGeneration {
            generation: first.generation + 1,
            index_digest,
            index_bytes,
            entries: first.entries,
            versions: first.versions,
        };
        let root = catalogue.root().to_path_buf();
        let key = enrolled.key;
        crate::store::index_pause::once(move || {
            let mut db = Db::open(&root).expect("a second connection");
            let pending = db.begin().expect("the write lock");
            committed(&Owner::acting(), &Effect::Records, |permit| {
                pending.run(permit, |changes| {
                    changes.activate(&key, &next, &[])?;
                    changes.forget_generation(&key, first.generation)
                })
            })
            .expect("moved on");
            std::fs::remove_file(Store::at(&root, &key).index_path(first.index_digest))
                .expect("the old document removed");
        });
        next.generation
    }

    /// A reader whose records were read just before a sync stopped keeping the generation they name,
    /// and removed its index document, reads again and answers from what is kept now.
    #[tokio::test]
    async fn a_reader_that_meets_a_sync_reads_what_is_kept_now() {
        let (_home, mut catalogue, id) = development();
        catalogue.sync(&id).await.expect("a generation");
        let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        let entry = catalogue
            .index(&id)
            .expect("an index")
            .entries
            .first()
            .expect("a package")
            .clone();
        catalogue
            .install(
                &id,
                environment,
                &entry.plugin_id,
                &entry.version,
                entry.manifest_digest,
                InstallationGrant::none(),
            )
            .await
            .expect("installed");

        let next = a_sync_moves_on_before_the_next_index_read(&catalogue, &id);
        let index = catalogue
            .current_index(&id)
            .expect("read again")
            .expect("an index");
        assert_eq!(index.generation.get(), next);

        // The views of what is installed read the current index for revocations the same way.
        let next = a_sync_moves_on_before_the_next_index_read(&catalogue, &id);
        let views = catalogue
            .installation_views(environment)
            .expect("read again");
        assert_eq!(views.len(), 1);
        a_sync_moves_on_before_the_next_index_read(&catalogue, &id);
        catalogue
            .installation_view(environment, &entry.plugin_id)
            .expect("read again");
        assert_eq!(
            catalogue
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(next + 1)
        );
    }

    /// Installs and enables the first package of a development catalogue's generation and returns
    /// where.
    async fn development_installed() -> (tempfile::TempDir, Catalogue, RepositoryId, EnvironmentId)
    {
        let (home, mut catalogue, id) = development();
        catalogue.sync(&id).await.expect("a generation");
        let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        let entry = catalogue
            .index(&id)
            .expect("an index")
            .entries
            .first()
            .expect("a package")
            .clone();
        catalogue
            .install(
                &id,
                environment,
                &entry.plugin_id,
                &entry.version,
                entry.manifest_digest,
                InstallationGrant::none(),
            )
            .await
            .expect("installed");
        // An installation is not admitted until it is enabled.
        catalogue
            .set_enabled(environment, &entry.plugin_id, true)
            .await
            .expect("enabled");
        (home, catalogue, id, environment)
    }

    /// A plan whose index is replaced by a sync a moment before it is opened asks again and is
    /// whole: an index that cannot be read is read again while a sync has moved on, and is held
    /// back only where it stays unreadable.
    #[tokio::test]
    async fn a_plan_that_meets_a_sync_reads_what_is_kept_now() {
        let (_home, catalogue, id, environment) = development_installed().await;
        a_sync_moves_on_before_the_next_index_read(&catalogue, &id);
        let plan = catalogue
            .admission_plan(environment, &[], &crate::this_host())
            .expect("a plan");
        assert!(plan.unread().is_empty(), "{:?}", plan.unread());
        assert!(plan.withheld().is_empty(), "{:?}", plan.withheld());
        assert_eq!(plan.releases().len(), 1, "the installed release's state");
        assert_eq!(plan.pending().count(), 1, "its package is admitted");
    }

    /// A record that cannot be read still fails the plan: only an index that cannot be read is held
    /// back, and the record read that finds the enrolment is not one of those.
    #[tokio::test]
    async fn a_plan_whose_enrolment_record_cannot_be_read_still_fails() {
        let (_home, catalogue, _id, environment) = development_installed().await;
        let connection =
            rusqlite::Connection::open(catalogue.root().join(crate::db::DATABASE_FILE))
                .expect("the catalogue's database");
        connection
            .execute(
                "ALTER TABLE accepted_generations RENAME TO accepted_generations_moved",
                [],
            )
            .expect("the table is moved");
        drop(connection);
        let refusal = catalogue
            .admission_plan(environment, &[], &crate::this_host())
            .expect_err("a record that cannot be read stops the plan");
        assert!(
            matches!(refusal, CatalogueError::StorageUnavailable { .. }),
            "{refusal:?}"
        );
    }

    /// An enrolment whose budgets lack an allowance this build enforces is a record it cannot read,
    /// and every answer about that repository says so and names it; there is no other shape of
    /// the record to read.
    #[tokio::test]
    async fn an_enrolment_without_every_budget_is_a_record_this_build_cannot_read() {
        let (_home, catalogue, id) = development();
        let connection =
            rusqlite::Connection::open(catalogue.root().join(crate::db::DATABASE_FILE))
                .expect("the catalogue's database");
        let budgets: String = connection
            .query_row("SELECT budgets FROM enrolments", [], |row| row.get(0))
            .expect("one enrolment");
        let mut shape: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&budgets).expect("an object");
        shape.remove("retained_generations");
        shape.remove("retained_metadata_bytes");
        connection
            .execute(
                "UPDATE enrolments SET budgets = ?1",
                [serde_json::Value::Object(shape).to_string()],
            )
            .expect("rewritten");
        drop(connection);
        let refusal = catalogue
            .repository(&id)
            .expect_err("a record this build cannot read");
        assert!(
            matches!(&refusal, CatalogueError::StorageUnavailable { detail }
                if detail.contains("cannot read") && detail.contains("development")
                    && detail.contains("retained_generations")),
            "{refusal:?}"
        );
    }

    /// Enrols a generation the suite signed into a catalogue of its own under `home`.
    fn enrolled_generation(
        home: &Path,
        generation: &crate::test_support::Generation,
    ) -> (Catalogue, RepositoryId) {
        let id = RepositoryId::new("official").expect("a valid identifier");
        let mut catalogue =
            Catalogue::open(&home.join("catalogue"), local()).expect("an openable catalogue");
        catalogue
            .enrol(
                Enrolment::new(
                    id.clone(),
                    RepositoryKind::Official,
                    generation.metadata_url(),
                    generation.targets_url(),
                    generation.root_bytes(),
                    RepositoryBudgets::defaults(),
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("an enrolment"),
                true,
            )
            .expect("the owner adopted the root");
        (catalogue, id)
    }

    /// The versions of the timestamp and snapshot the accepted checkpoint holds: the floors the
    /// next verification compares against.
    fn floors(catalogue: &Catalogue, id: &RepositoryId) -> (u64, u64) {
        let checkpoint = catalogue.store(id).expect("enrolled").datastore();
        let read = |name: &str| std::fs::read(checkpoint.join(name)).expect("a floor");
        let timestamp: tough::schema::Signed<tough::schema::Timestamp> =
            serde_json::from_slice(&read("timestamp.json")).expect("a timestamp");
        let snapshot: tough::schema::Signed<tough::schema::Snapshot> =
            serde_json::from_slice(&read("snapshot.json")).expect("a snapshot");
        (
            timestamp.signed.version.get(),
            snapshot.signed.version.get(),
        )
    }

    /// A checkpoint publication stopped after any number of documents leaves each document whole,
    /// from one generation or the other, and floors no lower than before. After a restart, a replay
    /// of the generation before is refused exactly where a floor moved on, and the new generation
    /// is accepted whatever the stop left.
    ///
    /// KR-REQ-11.07, the checkpoint of trusted metadata: a publication interrupted after any of its
    /// five documents leaves each document whole and the timestamp and snapshot floors at the
    /// version before or the version after, never below, and a replay of the generation before is
    /// refused as untrusted exactly where a floor moved on.
    #[tokio::test]
    async fn a_publication_stopped_after_any_document_keeps_its_floors_and_refuses_a_rollback() {
        use crate::test_support::{Generation, GenerationSpec, copy_tree};

        // The root, the time, the snapshot, the targets and the timestamp, in the order they go.
        for stop in 0..=5usize {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = Generation::build(home.path(), GenerationSpec::default()).await;
            let first = home.path().join("first");
            copy_tree(&generation.directory(), &first);
            let (mut catalogue, id) = enrolled_generation(home.path(), &generation);
            catalogue.sync(&id).await.expect("the first generation");
            generation.rewrite_as(2).await;

            crate::store::publish_fault::stop_after(stop);
            let outcome = catalogue.sync(&id).await;
            crate::store::publish_fault::clear();
            match (stop, outcome) {
                (5, outcome) => {
                    outcome.expect("the whole checkpoint published");
                }
                (0, Err(CatalogueError::StorageUnavailable { .. })) => {}
                (_, Err(CatalogueError::PublicationUncertain { .. })) => {}
                (_, outcome) => panic!("stopped after {stop}: {outcome:?}"),
            }

            drop(catalogue);
            let mut catalogue =
                Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
            let (timestamp, snapshot) = floors(&catalogue, &id);
            assert!(
                [1, 2].contains(&timestamp) && [1, 2].contains(&snapshot),
                "stopped after {stop}"
            );
            let moved = timestamp == 2 || snapshot == 2;

            std::fs::remove_dir_all(generation.directory()).expect("removable");
            copy_tree(&first, &generation.directory());
            let replayed = catalogue.sync(&id).await;
            assert_eq!(
                replayed.is_err(),
                moved,
                "stopped after {stop}: floors {timestamp}, {snapshot}: {replayed:?}"
            );
            if let Err(refusal) = replayed {
                assert!(
                    matches!(refusal, CatalogueError::Untrusted { .. }),
                    "stopped after {stop}: {refusal:?}"
                );
            }

            generation.rewrite_as(2).await;
            catalogue
                .sync(&id)
                .await
                .unwrap_or_else(|refusal| panic!("stopped after {stop}: {refusal}"));
            assert_eq!(
                catalogue
                    .active(&id)
                    .expect("enrolled")
                    .map(|active| active.generation),
                Some(2)
            );
        }
    }

    /// A root that changes the timestamp key and keeps the others is kept through the rotation
    /// callback, which records the floors it resets. Whether the publication that follows stops
    /// after any document or at the commit that settles the reset, the reset stays owed across a
    /// restart, the next sync accepts the lower versions the new key signs, and a replay of the
    /// generation before the rotation, signed with the key the new root no longer trusts, is
    /// refused.
    ///
    /// KR-REQ-11.07, a timestamp key rotation through the qualified client: the rotated root is
    /// kept and its reset stays owed after a failed or interrupted publication and a restart, the
    /// lower versions the new timestamp key signs are accepted, and the generation before the
    /// rotation, signed by the key the new root no longer trusts, is refused as untrusted.
    #[tokio::test]
    async fn a_partial_key_change_stays_owed_until_a_whole_checkpoint_settles_it() {
        use crate::test_support::{Generation, GenerationSpec, KeySet, TestKey, copy_tree};

        for stop in [None, Some(0usize), Some(1), Some(2), Some(3), Some(4)] {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = Generation::build(
                home.path(),
                GenerationSpec {
                    generation: 3,
                    ..GenerationSpec::default()
                },
            )
            .await;
            let before = home.path().join("before");
            copy_tree(&generation.directory(), &before);
            let (mut catalogue, id) = enrolled_generation(home.path(), &generation);
            catalogue.sync(&id).await.expect("the first generation");
            let old = generation.keys();
            let retained = KeySet {
                timestamp: TestKey::generate(),
                ..old.clone()
            };
            generation
                .rotate_to(GenerationSpec {
                    generation: 4,
                    metadata_version: Some(2),
                    keys: Some(retained),
                    root_version: 2,
                    ..GenerationSpec::default()
                })
                .await;

            match stop {
                None => crate::store::publish_fault::fail_reset(),
                Some(documents) => crate::store::publish_fault::stop_after(documents),
            }
            let outcome = catalogue.sync(&id).await;
            crate::store::publish_fault::clear();
            assert!(outcome.is_err(), "{stop:?}: {outcome:?}");

            drop(catalogue);
            let mut catalogue =
                Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
            let enrolled = catalogue.enrolled(&id).expect("enrolled");
            let kept: tough::schema::Signed<tough::schema::Root> =
                serde_json::from_slice(&enrolled.enrolment.root).expect("a root");
            assert_eq!(
                kept.signed.version.get(),
                2,
                "{stop:?}: the rotation is kept"
            );
            assert!(
                catalogue
                    .db
                    .read(|records| records.trust_reset(&enrolled.key))
                    .expect("readable"),
                "{stop:?}: the reset the rotation recorded is still owed"
            );

            catalogue
                .sync(&id)
                .await
                .unwrap_or_else(|refusal| panic!("{stop:?}: {refusal}"));
            assert!(
                !catalogue
                    .db
                    .read(|records| records.trust_reset(&enrolled.key))
                    .expect("readable"),
                "{stop:?}: a whole checkpoint settles it"
            );
            assert_eq!(floors(&catalogue, &id), (2, 2), "{stop:?}");

            std::fs::remove_dir_all(generation.directory()).expect("removable");
            copy_tree(&before, &generation.directory());
            let refusal = catalogue
                .sync(&id)
                .await
                .expect_err("the old timestamp key is no longer trusted");
            assert!(
                matches!(refusal, CatalogueError::Untrusted { .. }),
                "{stop:?}: {refusal:?}"
            );
        }
    }

    /// What a store keeps against its retained metadata budget: the checkpoint, and every index
    /// document there, named or not.
    fn retained_on_disk(catalogue: &Catalogue, id: &RepositoryId) -> u64 {
        let store = catalogue.store(id).expect("enrolled");
        store.checkpoint_bytes().expect("readable")
            + store
                .index_documents()
                .expect("readable")
                .into_values()
                .sum::<u64>()
    }

    /// Changes one enrolment's budgets, as the owner may.
    fn rebudget(
        catalogue: &mut Catalogue,
        id: &RepositoryId,
        change: impl FnOnce(&mut RepositoryBudgets),
    ) {
        let mut enrolment = catalogue
            .repository(id)
            .expect("readable")
            .expect("enrolled");
        change(&mut enrolment.budgets);
        catalogue
            .update_enrolment(enrolment, false)
            .expect("a budget is the owner's to change");
    }

    /// A package set aside to make room whose copy cannot then be removed is room the reclaim did
    /// not make. The install stops as uncertain before anything of the new package is written, the
    /// removal is recorded as unconfirmed, and the receipt says so after a restart.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_package_set_aside_that_cannot_be_removed_stops_the_install_as_uncertain() {
        use crate::test_support::{Generation, GenerationSpec};
        use std::os::unix::fs::PermissionsExt as _;

        let home = tempfile::tempdir().expect("a temporary directory");
        let first = Generation::build(
            home.path(),
            GenerationSpec {
                asset_copy: true,
                ..GenerationSpec::default()
            },
        )
        .await;
        let second = Generation::build(
            &home.path().join("second"),
            GenerationSpec {
                generation: 2,
                package_version: "0.2.0".to_owned(),
                keys: Some(first.keys()),
                ..GenerationSpec::default()
            },
        )
        .await;
        let (mut catalogue, id) = enrolled_generation(home.path(), &first);
        let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        let plugin = PluginId::new("kalareach/example-declarative").expect("a plugin identifier");
        catalogue.sync(&id).await.expect("the first generation");
        catalogue
            .install(
                &id,
                environment,
                &plugin,
                &PackageVersion::parse("0.1.0").expect("a version"),
                first.manifest_digest(),
                InstallationGrant::none(),
            )
            .await
            .expect("the first release");
        catalogue
            .uninstall(environment, &plugin)
            .expect("uninstalled");
        first.replace_with(&second);
        catalogue.sync(&id).await.expect("the second generation");

        // Room for the second release exactly once the first release's extracted copy is gone.
        let store = catalogue.store(&id).expect("enrolled");
        let cached = store.cached_payloads().expect("readable");
        let trees = store.package_trees().expect("readable");
        let held: u64 = cached.values().sum::<u64>() + trees.values().sum::<u64>();
        let entry = catalogue.index(&id).expect("an index").entries[0].clone();
        let staged = entry.manifest_size_bytes.get()
            + entry
                .payloads
                .iter()
                .map(|payload| payload.size_bytes.get())
                .sum::<u64>();
        let fetched = entry.manifest_size_bytes.get();
        let old = first.manifest_digest();
        rebudget(&mut catalogue, &id, |budgets| {
            budgets.payload_cache_bytes =
                kr_protocol::scalars::U64::new(held + staged + fetched - trees[&old]);
        });
        let held_open = store.package_dir(old).join("assets");
        std::fs::set_permissions(&held_open, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");

        let owner = Owner::acting();
        let key = ReceiptKey::new("kr:local", "install");
        assert_eq!(
            catalogue.claim(&claim("install"), 1).expect("recorded"),
            Claimed::Fresh
        );
        let recording = Recording::new(&owner);
        let mut never = |_: &Transition| -> CatalogueResult<Vec<u8>> {
            unreachable!("an action that stopped renders no answer")
        };
        let stopped = catalogue
            .install_with(
                &id,
                environment,
                &plugin,
                &entry.version,
                entry.manifest_digest,
                InstallationGrant::none(),
                None,
                &mut Change::settling(&recording, key.clone(), 2, &mut never),
            )
            .await;
        let aside = store
            .datastore()
            .parent()
            .expect("the store")
            .join("staging")
            .join(format!("removed-{old}"))
            .join("assets");
        std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o755))
            .expect("writable again");

        let stopped = stopped.expect_err("the room was not made");
        assert!(
            matches!(stopped, CatalogueError::PublicationUncertain { .. }),
            "{stopped:?}"
        );
        assert!(
            matches!(
                recording.committed().as_slice(),
                [Committed {
                    effect: Effect::Reclaim { packages: 1, .. },
                    confirmed: false,
                }]
            ),
            "{:?}",
            recording.committed()
        );
        assert!(!store.package_dir(entry.manifest_digest).exists());
        assert!(
            !store
                .cached_payloads()
                .expect("readable")
                .contains_key(&entry.manifest_digest),
            "nothing of the second release was fetched"
        );
        let failure = recording.failure(&stopped.into());
        assert_eq!(failure.state(), ReceiptState::Unknown);
        catalogue
            .settle_failure(&claim("install"), &failure, 3)
            .expect("recorded");
        drop(catalogue);
        let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
        assert_eq!(
            reopened
                .receipt(&key)
                .expect("readable")
                .expect("a receipt")
                .state,
            ReceiptState::Unknown
        );
    }

    /// Before a checkpoint is published into the room an older generation held, that generation's
    /// index document has to be gone. One that cannot be removed stops the sync with the accepted
    /// checkpoint as it was and what is kept inside the budget; once it can be removed, the sync
    /// goes through after a restart.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_index_that_cannot_be_removed_before_publication_stops_the_sync_inside_its_budget() {
        use crate::test_support::{Generation, GenerationSpec};
        use std::os::unix::fs::PermissionsExt as _;

        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let (mut catalogue, id) = enrolled_generation(home.path(), &generation);
        catalogue.sync(&id).await.expect("the first generation");
        generation.rewrite_as(2).await;
        catalogue.sync(&id).await.expect("the second generation");
        // What is kept now, the checkpoint and both indexes, is the whole budget.
        let limit = retained_on_disk(&catalogue, &id);
        rebudget(&mut catalogue, &id, |budgets| {
            budgets.retained_metadata_bytes = kr_protocol::scalars::U64::new(limit);
        });
        // The third generation delegates, so its checkpoint is the larger, and it fits beside the
        // generation in use only once the first generation's index is gone.
        let third = Generation::build(
            &home.path().join("third"),
            GenerationSpec {
                generation: 3,
                keys: Some(generation.keys()),
                delegations: vec![(
                    "vendor".to_owned(),
                    "packages/kalareach/*/*/*".to_owned(),
                    false,
                )],
                ..GenerationSpec::default()
            },
        )
        .await;
        generation.replace_with(&third);
        let store = catalogue.store(&id).expect("enrolled");
        let accepted = |store: &Store| -> BTreeMap<std::path::PathBuf, Vec<u8>> {
            std::fs::read_dir(store.datastore())
                .expect("readable")
                .flatten()
                .map(|entry| (entry.path(), std::fs::read(entry.path()).expect("readable")))
                .collect()
        };
        let before = accepted(&store);
        let index_directory = store
            .index_path(PayloadDigest::of(b""))
            .parent()
            .expect("the index directory")
            .to_owned();
        std::fs::set_permissions(&index_directory, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");
        let refusal = catalogue.sync(&id).await;
        std::fs::set_permissions(&index_directory, std::fs::Permissions::from_mode(0o755))
            .expect("writable again");
        let refusal = refusal.expect_err("the older index could not be removed");
        assert!(
            matches!(refusal, CatalogueError::StorageUnavailable { .. }),
            "{refusal:?}"
        );
        assert_eq!(accepted(&store), before, "the checkpoint was not published");
        assert_eq!(
            catalogue
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(2)
        );
        assert!(retained_on_disk(&catalogue, &id) <= limit);

        drop(catalogue);
        let mut catalogue =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
        catalogue
            .sync(&id)
            .await
            .expect("the removal goes through now");
        assert_eq!(
            catalogue
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(3)
        );
        assert!(retained_on_disk(&catalogue, &id) <= limit);
    }

    /// A checkpoint publication stopped at any step, with consistent snapshots and three delegated
    /// roles whose documents are named by version, keeps what is held inside a budget that fits
    /// either whole checkpoint beside the generation in use: the documents the verification no
    /// longer holds go before any new one arrives, so the two generations' delegated documents never
    /// stand side by side. Every floor stays, and the publication goes through after a restart.
    #[tokio::test]
    async fn a_publication_stopped_at_any_step_keeps_what_is_held_inside_the_budget() {
        use crate::test_support::{Generation, GenerationSpec};

        // Three documents to remove, then eight to write.
        for stop in 0..=11usize {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = Generation::build(
                home.path(),
                GenerationSpec {
                    consistent_snapshot: true,
                    delegation_chain: 3,
                    ..GenerationSpec::default()
                },
            )
            .await;
            let (mut catalogue, id) = enrolled_generation(home.path(), &generation);
            catalogue.sync(&id).await.expect("the first generation");
            let limit = retained_on_disk(&catalogue, &id);
            rebudget(&mut catalogue, &id, |budgets| {
                budgets.retained_metadata_bytes = kr_protocol::scalars::U64::new(limit);
            });
            generation.rewrite_as(2).await;

            crate::store::publish_fault::stop_after(stop);
            let outcome = catalogue.sync(&id).await;
            crate::store::publish_fault::clear();
            assert_eq!(
                outcome.is_ok(),
                stop == 11,
                "stopped at {stop}: {outcome:?}"
            );

            drop(catalogue);
            let mut catalogue =
                Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
            assert!(
                retained_on_disk(&catalogue, &id) <= limit,
                "stopped at {stop}: {} against {limit}",
                retained_on_disk(&catalogue, &id)
            );
            let (timestamp, snapshot) = floors(&catalogue, &id);
            assert!(
                [1, 2].contains(&timestamp) && [1, 2].contains(&snapshot),
                "stopped at {stop}"
            );
            catalogue
                .sync(&id)
                .await
                .unwrap_or_else(|refusal| panic!("stopped at {stop}: {refusal}"));
            assert!(
                retained_on_disk(&catalogue, &id) <= limit,
                "stopped at {stop}"
            );
        }
    }

    /// A publication is measured at the most it holds on the way, not at the checkpoint it ends
    /// with. The first generation's targets document is the larger, since it pins one more target,
    /// and the second generation's last delegated document is the larger, since it pins one more
    /// file. A stop after the second generation's delegated documents arrive and before the targets
    /// document is replaced would hold the larger of each; so a budget that fits either whole
    /// checkpoint beside its own index, and not that, refuses the sync before anything is kept.
    #[tokio::test]
    async fn a_publication_is_refused_where_its_peak_and_not_its_end_is_past_the_budget() {
        use crate::test_support::{Generation, GenerationSpec, copy_tree};

        let home = tempfile::tempdir().expect("a temporary directory");
        let first = Generation::build(
            &home.path().join("first"),
            GenerationSpec {
                consistent_snapshot: true,
                delegation_chain: 3,
                extra_targets: vec![(
                    format!(
                        "extra/{}.json",
                        "pinned-only-by-the-first-generation-".repeat(3)
                    ),
                    vec![7; 64],
                )],
                ..GenerationSpec::default()
            },
        )
        .await;
        let second = Generation::build(
            &home.path().join("second"),
            GenerationSpec {
                generation: 2,
                consistent_snapshot: true,
                delegation_chain: 3,
                asset_copy: true,
                keys: Some(first.keys()),
                ..GenerationSpec::default()
            },
        )
        .await;
        let publish = |from: &Generation, at: &Path| {
            let _ = std::fs::remove_dir_all(at);
            copy_tree(&from.directory(), at);
        };

        // The finished second checkpoint, measured in a catalogue of its own.
        let probe_at = home.path().join("probe");
        publish(&first, &probe_at);
        let probe_generation = |at: &Path| -> Enrolment {
            Enrolment::new(
                RepositoryId::new("official").expect("a valid identifier"),
                RepositoryKind::Official,
                url::Url::from_directory_path(at.join("metadata")).expect("a location"),
                url::Url::from_directory_path(at.join("targets")).expect("a location"),
                first.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment")
        };
        let id = RepositoryId::new("official").expect("a valid identifier");
        let mut probe =
            Catalogue::open(&home.path().join("probe-catalogue"), local()).expect("openable");
        probe
            .enrol(probe_generation(&probe_at), true)
            .expect("enrolled");
        probe.sync(&id).await.expect("the first generation");
        let first_index: u64 = probe
            .store(&id)
            .expect("enrolled")
            .index_documents()
            .expect("readable")
            .into_values()
            .sum();
        let first_checkpoint = probe
            .store(&id)
            .expect("enrolled")
            .checkpoint_bytes()
            .expect("readable");
        publish(&second, &probe_at);
        probe.sync(&id).await.expect("the second generation");
        let store = probe.store(&id).expect("enrolled");
        let finished = store.checkpoint_bytes().expect("readable");
        let second_index = store
            .index_documents()
            .expect("readable")
            .into_values()
            .sum::<u64>()
            - first_index;

        let at = home.path().join("case");
        publish(&first, &at);
        let mut catalogue =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
        catalogue
            .enrol(probe_generation(&at), true)
            .expect("enrolled");
        catalogue.sync(&id).await.expect("the first generation");
        let limit = (first_checkpoint + first_index).max(finished + second_index);
        assert!(retained_on_disk(&catalogue, &id) <= limit);
        rebudget(&mut catalogue, &id, |budgets| {
            budgets.retained_metadata_bytes = kr_protocol::scalars::U64::new(limit);
        });
        let before = retained_on_disk(&catalogue, &id);
        publish(&second, &at);
        let refusal = catalogue
            .sync(&id)
            .await
            .expect_err("the publication's peak is past the budget");
        assert!(
            matches!(&refusal, CatalogueError::ResourceLimit(limit)
                if limit.resource == crate::budget::Resource::RetainedMetadataBytes),
            "{refusal:?}"
        );
        assert_eq!(retained_on_disk(&catalogue, &id), before);
        assert_eq!(
            catalogue
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(1)
        );
    }

    /// A read that fails while no repository stopped keeping anything fails as it is.
    #[tokio::test]
    async fn a_reader_whose_index_is_lost_without_a_sync_is_told_so() {
        let (_home, mut catalogue, id) = development();
        catalogue.sync(&id).await.expect("a generation");
        let active = catalogue
            .active(&id)
            .expect("enrolled")
            .expect("a generation");
        let store = catalogue.store(&id).expect("enrolled");
        std::fs::remove_file(store.index_path(active.index_digest)).expect("removable");
        let refusal = catalogue
            .current_index(&id)
            .expect_err("the document is gone and nothing moved");
        assert!(
            matches!(refusal, CatalogueError::StorageUnavailable { .. }),
            "{refusal:?}"
        );
    }

    fn claim(action: &str) -> ReceiptClaim {
        ReceiptClaim {
            key: ReceiptKey::new("kr:local", action),
            digest: vec![5; 32],
            method: "plugin.install".to_owned(),
            method_version: 1,
            deadline_ms: None,
        }
    }

    /// Checks what a reader sees of an action that stopped after an unconfirmed publication.
    fn uncertain_receipt(catalogue: &mut Catalogue, action: &str, answer: &ProtocolError) {
        let Claimed::Retained(record) = catalogue.claim(&claim(action), 9).expect("readable")
        else {
            panic!("{action} is claimed again rather than answered from its receipt");
        };
        assert_eq!(record.state, ReceiptState::Unknown, "{action}");
        assert_eq!(record.error.as_ref(), Some(answer), "{action}");
    }

    /// A publication whose directory does not confirm it is in place, is unknown, and reads the
    /// same after a restart.
    ///
    /// The rename has happened by the time the flush fails, so what readers see is the published
    /// object, and the action that published it is neither refused nor performed again. The index
    /// a sync writes and the package an installation moves into place are the two publications a
    /// row later names.
    #[tokio::test]
    async fn a_publication_its_directory_did_not_confirm_is_unknown_before_and_after_a_restart() {
        let (home, mut catalogue, id) = development();
        let owner = Owner::acting();
        let store = catalogue.store(&id).expect("enrolled");
        let unnamed = PayloadDigest::of(b"");
        let mut never = |_: &Transition| -> CatalogueResult<Vec<u8>> {
            unreachable!("an action that stopped renders no answer")
        };

        // A sync whose index is renamed into place and whose directory then does not flush.
        let index_directory = store
            .index_path(unnamed)
            .parent()
            .expect("a parent")
            .to_owned();
        assert_eq!(
            catalogue.claim(&claim("sync"), 1).expect("recorded"),
            Claimed::Fresh
        );
        let recording = Recording::new(&owner);
        flush_fault::fail(&index_directory);
        let stopped = catalogue
            .sync_with(
                &id,
                &mut Change::settling(
                    &recording,
                    ReceiptKey::new("kr:local", "sync"),
                    2,
                    &mut never,
                ),
            )
            .await;
        flush_fault::clear();
        let stopped = stopped.expect_err("the index directory did not confirm the index");
        assert!(
            matches!(stopped, CatalogueError::PublicationUncertain { .. }),
            "{stopped:?}"
        );
        assert_eq!(
            recording.committed(),
            vec![
                Committed {
                    effect: Effect::Checkpoint(id.clone()),
                    confirmed: true,
                },
                Committed {
                    effect: Effect::Index(id.clone()),
                    confirmed: false,
                },
            ],
            "the verified metadata is accepted before the index is written"
        );
        let sync_failure = recording.failure(&stopped.into());
        assert_eq!(sync_failure.state(), ReceiptState::Unknown);
        assert_eq!(sync_failure.answer().code, ErrorCode::OutcomeUnknown);
        catalogue
            .settle_failure(&claim("sync"), &sync_failure, 3)
            .expect("recorded");
        assert_eq!(catalogue.active(&id).expect("enrolled"), None);
        assert_eq!(
            std::fs::read_dir(&index_directory)
                .expect("readable")
                .count(),
            1,
            "the index is in place"
        );

        // An installation whose package is renamed into place and whose directory then does not
        // flush. Its payloads were cached first, and the answer says so.
        catalogue.sync(&id).await.expect("a generation");
        let index = catalogue.index(&id).expect("an index");
        let entry = index.entries.first().expect("a package").clone();
        let packages = store
            .package_dir(unnamed)
            .parent()
            .expect("a parent")
            .to_owned();
        assert_eq!(
            catalogue.claim(&claim("install"), 4).expect("recorded"),
            Claimed::Fresh
        );
        let recording = Recording::new(&owner);
        flush_fault::fail(&packages);
        let stopped = catalogue
            .install_with(
                &id,
                EnvironmentId::new(kr_protocol::scalars::Uuid::NIL),
                &entry.plugin_id,
                &entry.version,
                entry.manifest_digest,
                InstallationGrant::none(),
                None,
                &mut Change::settling(
                    &recording,
                    ReceiptKey::new("kr:local", "install"),
                    5,
                    &mut never,
                ),
            )
            .await;
        flush_fault::clear();
        let stopped = stopped.expect_err("the packages directory did not confirm the package");
        assert!(
            matches!(stopped, CatalogueError::PublicationUncertain { .. }),
            "{stopped:?}"
        );
        let committed = recording.committed();
        assert_eq!(
            committed.last(),
            Some(&Committed {
                effect: Effect::Package(entry.manifest_digest),
                confirmed: false,
            })
        );
        assert!(
            committed[..committed.len() - 1]
                .iter()
                .all(|change| matches!(change.effect, Effect::Payload(_)) && change.confirmed),
            "{committed:?}"
        );
        let install_failure = recording.failure(&stopped.into());
        assert_eq!(install_failure.state(), ReceiptState::Unknown);
        assert!(
            install_failure
                .answer()
                .message
                .contains("payloads written into the cache"),
            "{:?}",
            install_failure.answer()
        );
        catalogue
            .settle_failure(&claim("install"), &install_failure, 6)
            .expect("recorded");
        assert!(
            matches!(
                store
                    .check_package(entry.manifest_digest, PackageLimits::format())
                    .expect("readable"),
                PackageCheck::Complete(_)
            ),
            "the package is in place"
        );
        let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
        assert!(
            catalogue
                .installation(environment, &entry.plugin_id)
                .expect("readable")
                .is_none(),
            "no row names it"
        );

        // What a reader sees now is what it sees after a restart.
        uncertain_receipt(&mut catalogue, "sync", sync_failure.answer());
        uncertain_receipt(&mut catalogue, "install", install_failure.answer());
        drop(catalogue);
        let mut reopened =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
        assert_eq!(reopened.recover_interrupted(8).expect("recorded"), 0);
        uncertain_receipt(&mut reopened, "sync", sync_failure.answer());
        uncertain_receipt(&mut reopened, "install", install_failure.answer());
        assert!(matches!(
            store
                .check_package(entry.manifest_digest, PackageLimits::format())
                .expect("readable"),
            PackageCheck::Complete(_)
        ));
        assert!(
            reopened
                .installation(environment, &entry.plugin_id)
                .expect("readable")
                .is_none()
        );
        assert_eq!(
            reopened
                .active(&id)
                .expect("enrolled")
                .map(|active| active.generation),
            Some(index.generation.get()),
            "the generation the second sync activated"
        );
    }
}
