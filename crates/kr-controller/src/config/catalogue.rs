//! The catalogue's side of this host's configuration and its capability evidence.
//!
//! Two things section 11 names belong to configuration rather than to the catalogue client, and
//! both are defined here so the catalogue fills them rather than inventing a second copy.
//!
//! * **The enrolment budgets.** "Repository enrolment sets explicit metadata, generation,
//!   package/asset, object-count, expanded-pack, retained-generation, transfer and compilation
//!   budgets before fetching." They are a section of the configuration document, they are
//!   intersected like every other ceiling, and [`budgets`] is what a catalogue client reads to get
//!   the numbers in force on this host.
//! * **The shared capability evidence.** "`kr doctor`, launch buttons and disabled-action UI read
//!   this shared evidence." The doctor's side of that is [`check`], which answers from the evidence
//!   the catalogue gives when the doctor asks (`crate::catalogue::evidence`).
//!
//! With no repository enrolled [`check`] says "no catalogue is synchronised on this host" and
//! claims no evidence. A check that reported a healthy catalogue because there was nothing to
//! disagree with would be worse than no check.

use kr_protocol::desktop::CapabilityRecord;
use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
use kr_protocol::hostinfo::export::{ContentClass, Sentence};
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};

/// The stable identifier of the catalogue check.
pub const CHECK_ID: &str = "catalogue";

/// What this host says while nothing has synchronised a catalogue.
pub const NOT_SYNCHRONISED: &str = "no catalogue is synchronised on this host";

/// One enrolled repository, as the diagnostics and the support bundle report it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryEvidence {
    /// What this host calls the repository.
    pub name: String,
    /// The metadata generation currently activated.
    pub generation: u64,
    /// How much of the metadata budget the activated generation uses, in bytes.
    pub metadata_bytes: u64,
    /// How many index entries it has.
    pub metadata_entries: u64,
    /// How much of the payload budget its cached payloads use, in bytes.
    pub cached_payload_bytes: u64,
    /// The capability records this repository's packages contribute, in the shared section 11
    /// shape.
    pub capabilities: Vec<CapabilityRecord>,
    /// What a person is told about this repository's current state.
    pub detail: String,
    /// True when something about this repository needs attention.
    pub degraded: bool,
    /// True when this repository is one the seed made that this build does not honour, so that
    /// its detail says so once and its packages' own lines do not say it again.
    pub tester_not_trusted: bool,
    /// True when the current index of this repository could not be read at the last computation of
    /// the admissions, so that none of its packages is admitted until it reads again.
    pub index_unread: bool,
    /// True when this repository is the tester catalogue that this build carries: a repository
    /// sync of it is refused, and a start of this build rewrites its index only for a newer
    /// generation, so that only a build that carries a newer catalogue repairs it.
    pub tester: bool,
    /// True when a start of a newer build replaces this repository's generation: the seed manages
    /// it and nothing pins it. An enrolment the owner made is not the seed's, even where its root
    /// names a key of the tester set, and a pin makes the seed skip a newer bundle: for either, an
    /// update of the host repairs nothing.
    pub seed_updates: bool,
}

/// Independent reasons why the admissions excluded packages.
#[derive(Clone, Copy, Debug, Default)]
pub struct Exclusions {
    /// The owner removed the tester repository.
    pub removed: bool,
    /// This build does not trust the catalogue for at least one installation.
    pub untrusted: bool,
    /// The organisation excludes a package.
    pub policy: bool,
    /// The package or generation pin rules out replacement.
    pub pin: bool,
    /// The active catalogue offers a permitted replacement.
    pub replacement: bool,
}

/// What a synchronised catalogue tells this host about itself.
///
/// This is the seam. A catalogue client implements it, the controller holds one, and `kr doctor`
/// and the support bundle read the shared evidence through it rather than through a second
/// vocabulary of their own. Implementations report what they have; they never decide what the
/// check says about it.
pub trait CatalogueEvidence: Send + Sync + std::fmt::Debug {
    /// The repositories this host has enrolled, in the order the catalogue lists them.
    fn repositories(&self) -> Vec<RepositoryEvidence>;

    /// Which exclusions the admissions report.
    fn exclusions(&self) -> Exclusions {
        Exclusions::default()
    }

    /// What a person should know beyond the repositories: each package a worker said it would not
    /// read or bind, with its session and reason, and each set of admissions this host could not
    /// hand over. The words come from the workers and the catalogue, not from this build.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Returns the enrolment budgets in force on this host.
///
/// A catalogue client calls this instead of carrying its own defaults, so one document answers
/// what a repository may cost here and `kr doctor` reports the same numbers the fetch enforces.
#[must_use]
pub fn budgets(
    ceilings: &kr_protocol::hostinfo::configuration::ConfigurationCeilings,
) -> EnrolmentBudgets {
    super::ceilings::enrolment(ceilings).value
}

/// Returns the enrolment budgets a reading of this host's configuration puts in force, or `None`
/// when it decides nothing.
///
/// The rule the session number follows (`super::session_limit_in_force`): a document this host
/// loaded decides the budgets, whether it names them or leaves them to the defaults; one that is
/// absent, unreadable, of a version this build does not know or invalid decides nothing, and the
/// budgets already in force stay as they are. So no budget from a document the daemon did not
/// accept is ever in force. One rule for the daemon's startup and every acceptance after it.
#[must_use]
pub fn budgets_in_force(resolver: &kr_worker::config::Resolver) -> Option<EnrolmentBudgets> {
    if resolver.status().state != kr_protocol::hostinfo::configuration::DocumentState::Loaded {
        return None;
    }
    Some(budgets(&resolver.ceilings()))
}

/// Returns the disable policy a reading of this host's configuration puts in force, or `None`
/// when it decides nothing.
///
/// The rule the enrolment budgets follow: a document this host loaded decides the policy, whether
/// it names one or leaves it to the default, which is warning only; one that is absent,
/// unreadable, of a version this build does not know or invalid decides nothing, and the policy
/// already in force stays as it is. One rule for the daemon's startup and every acceptance after
/// it.
#[must_use]
pub fn disable_policy_in_force(
    resolver: &kr_worker::config::Resolver,
) -> Option<kr_protocol::admission::RevocationPolicy> {
    if resolver.status().state != kr_protocol::hostinfo::configuration::DocumentState::Loaded {
        return None;
    }
    Some(super::ceilings::disable_policy(&resolver.ceilings()).value)
}

/// Builds the catalogue diagnostic from whatever evidence is registered.
///
/// With no source it is `NotApplicable` with the reason stated, because a host that has never
/// synchronised a catalogue has nothing to be healthy or unhealthy about. With a source it reports
/// each repository, its generation and what its metadata and payloads cost against the budgets in
/// force.
#[must_use]
pub fn check(source: Option<&dyn CatalogueEvidence>, budgets: EnrolmentBudgets) -> DoctorCheck {
    let exclusions = source.map_or_else(Exclusions::default, CatalogueEvidence::exclusions);
    let title = if exclusions.removed {
        "Catalogue metadata and its capability evidence. The owner removed the tester repository."
    } else {
        "Catalogue metadata and its capability evidence"
    };
    let repositories = source.map_or_else(Vec::new, CatalogueEvidence::repositories);
    let warnings = source.map_or_else(Vec::new, CatalogueEvidence::warnings);
    if repositories.is_empty() && warnings.is_empty() {
        return DoctorCheck::new(
            CHECK_ID,
            title,
            DoctorStatus::NotApplicable,
            Sentence::new().stated(NOT_SYNCHRONISED),
            None,
        );
    }
    let degraded =
        !warnings.is_empty() || repositories.iter().any(|repository| repository.degraded);
    // A repository's name and the sentence its synchronisation produced both come from the
    // catalogue rather than from this build, so each one contributes its class and its length. The
    // numbers are this host's own measurements and the budgets are its own configuration.
    let mut detail = Sentence::new();
    for (index, repository) in repositories.iter().enumerate() {
        if index > 0 {
            detail = detail.stated("; ");
        }
        detail = detail
            .withheld(ContentClass::Name, &repository.name)
            .stated(" generation ")
            .number(repository.generation)
            .stated(": ")
            .number(repository.metadata_bytes)
            .stated(" of ")
            .number(budgets.metadata_bytes)
            .stated(" metadata bytes, ")
            .number(repository.metadata_entries)
            .stated(" of ")
            .number(budgets.metadata_entries)
            .stated(" entries, ")
            .number(repository.cached_payload_bytes)
            .stated(" of ")
            .number(budgets.cached_payload_bytes)
            .stated(" cached payload bytes; ")
            .withheld(ContentClass::Message, &repository.detail);
    }
    for (index, warning) in warnings.iter().enumerate() {
        if index > 0 || !repositories.is_empty() {
            detail = detail.stated("; ");
        }
        detail = detail.withheld(ContentClass::Message, warning);
    }
    if exclusions.policy {
        detail = detail.stated(" The organisation's policy excludes one or more packages.");
    }
    if exclusions.pin {
        detail = detail.stated(" A package does not match the tester pin for this build.");
    }
    if exclusions.replacement {
        detail = detail.stated(" The tester catalogue offers a permitted replacement.");
    }
    DoctorCheck::new(
        CHECK_ID,
        title,
        if degraded {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        detail,
        degraded.then_some(advice(&repositories, exclusions)),
    )
}

/// What the host does while a repository is degraded.
macro_rules! host_keeps {
    () => {
        "A repository that cannot reach its budget keeps its last good generation, an \
         installation this host cannot admit is used by no new binding, and a package a worker \
         refused is not used in that session."
    };
}

/// What a person can do about a degraded catalogue.
///
/// Where the current index of a repository cannot be read, installing the package again cannot
/// help, since an install reads the index, and the advice names what does repair it: a repository
/// sync of a repository that the owner enrolled or the shipped one writes the same generation's
/// index document again while the repository is reachable. The tester catalogue refuses a
/// repository sync and its seed rewrites an index document only for a newer generation, so nothing
/// of this build repairs it, and the advice says so. An update of the host repairs it only where the
/// seed manages the catalogue and nothing pins it: an enrolment the owner made whose root names a
/// key of the tester set, and a pinned one, are left as they are by a newer build, and the advice
/// does not promise the update for them. It never names a command that cannot work for the
/// repository it speaks of.
fn advice(repositories: &[RepositoryEvidence], exclusions: Exclusions) -> &'static str {
    let unread = |tester: bool| {
        repositories
            .iter()
            .any(|repository| repository.index_unread && repository.tester == tester)
    };
    // Whether an update repairs every tester catalogue whose index cannot be read; none where there
    // is no such catalogue.
    let updated = unread(true).then(|| {
        repositories
            .iter()
            .filter(|repository| repository.index_unread && repository.tester)
            .all(|repository| repository.seed_updates)
    });
    match (unread(false), updated) {
        (false, None) if exclusions.policy => {
            "Check the organisation's adapter policy. Run `kr plugin list` to see which packages this host allows."
        }
        (false, None) if exclusions.pin => {
            "Run `kr plugin list` to check package pins. Check the active generation with `kr plugin repo list`."
        }
        (false, None) if exclusions.replacement => {
            "Run `kr plugin list`. If the tester catalogue offers a replacement for an excluded package, install that release."
        }
        (false, None) if repositories.is_empty() => {
            "Run `kr plugin list` to check which packages this host allows. Check the package \
             limits in this host's configuration."
        }
        (false, None)
            if exclusions.untrusted
                || repositories
                    .iter()
                    .any(|repository| repository.tester_not_trusted || repository.tester) =>
        {
            "Run `kr plugin list` to check which packages this host allows. For other packages, \
             check the limits and budgets. Synchronise only repositories that support it."
        }
        (false, None) => concat!(
            host_keeps!(),
            " Synchronise again, raise the budget or the package limit in this host's \
             configuration, or install the package again."
        ),
        (true, None) => concat!(
            host_keeps!(),
            " A catalogue whose index cannot be read is left out of the admissions until it reads \
             again. Run `kr plugin repo sync <catalogue>` to write its index again; it needs the \
             repository to be reachable. Installing a package again reads the same index and does \
             not repair it. For another cause, raise the budget or the package limit in this \
             host's configuration."
        ),
        (false, Some(true)) => concat!(
            host_keeps!(),
            " The index of the tester catalogue that this build carries cannot be read, and this \
             build cannot repair it: an update of this host to a newer build repairs it where that \
             build carries a newer catalogue. For another cause, raise the budget or the package \
             limit in this host's configuration."
        ),
        (false, Some(false)) => concat!(
            host_keeps!(),
            " The index of a tester catalogue cannot be read, and neither this build nor an \
             update of this host repairs it: the seed does not manage that catalogue, or it is \
             pinned to a generation, and a newer build leaves it as it is. For another cause, \
             raise the budget or the package limit in this host's configuration."
        ),
        (true, Some(false)) => concat!(
            host_keeps!(),
            " A catalogue whose index cannot be read is left out of the admissions until it reads \
             again. For a catalogue that you enrolled, or the shipped one, run `kr plugin repo \
             sync <catalogue>` to write its index again; it needs the repository to be reachable, \
             and installing a package again reads the same index and does not repair it. Neither \
             this build nor an update of this host repairs the index of a tester catalogue that \
             the seed does not manage or that is pinned to a generation. For another cause, raise \
             the budget or the package limit in this host's configuration."
        ),
        (true, Some(true)) => concat!(
            host_keeps!(),
            " A catalogue whose index cannot be read is left out of the admissions until it reads \
             again. For a catalogue that you enrolled, or the shipped one, run `kr plugin repo \
             sync <catalogue>` to write its index again; it needs the repository to be reachable, \
             and installing a package again reads the same index and does not repair it. This \
             build cannot repair the index of the tester catalogue: an update of this host to a \
             newer build repairs it where that build carries a newer catalogue. For another \
             cause, raise the budget or the package limit in this host's configuration."
        ),
    }
}

/// The capability records a registered catalogue contributes to the shared evidence.
///
/// Empty while nothing is registered, which is what `kr doctor` and a support bundle then report.
/// Nothing here invents a record: evidence this host has not been given is evidence it does not
/// have.
#[must_use]
#[cfg(any(test, feature = "testing"))]
pub fn capabilities(source: Option<&dyn CatalogueEvidence>) -> Vec<CapabilityRecord> {
    source
        .map(|source| {
            source
                .repositories()
                .into_iter()
                .flat_map(|repository| repository.capabilities)
                .collect()
        })
        .unwrap_or_default()
}
