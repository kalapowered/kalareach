//! This host's own configuration: its ceilings, its validated edits and what it reports.
//!
//! The schema and the precedence rule are [`kr_protocol::hostinfo::configuration`]'s; reading a
//! document from a state directory is [`kr_worker::config`]'s, and this daemon uses that reader
//! rather than a second one. What is here is what only the host can do.
//!
//! * **Ceilings** ([`ceilings`]). Authority, organisation restrictions, grant ceilings and hard
//!   resource limits intersect. A configured value more permissive than what is already in force
//!   is refused, and the rights intersection calls [`crate::grants::decide`] rather than repeating
//!   its arithmetic.
//! * **Validated edits** (`apply`). An edit is validated before a revision is applied, the
//!   revision it was based on is checked again immediately before the write, and a change that
//!   affects authority fences dispatch before the caller is told it took effect.
//! * **The report** ([`effective`]). Each value, its source and whether it applies immediately,
//!   only to new sessions, at the next start or to nothing, which is what `kr doctor` prints and
//!   what a support bundle carries.
//! * **What the daemon started with** ([`Started`], [`network_check`]). The network section and the
//!   voice broker's origin are read once, when the daemon starts, from this document and from
//!   nothing a process inherited; the check says what is in force and whether an edit waits for the
//!   next start.
//! * **The catalogue seam** ([`catalogue`]). The enrolment budgets and the shared capability
//!   evidence, defined here so a catalogue client fills them rather than inventing its own.

pub mod catalogue;
pub mod ceilings;
pub mod declared;
pub mod proxy_login;

pub use proxy_login::{ProxyChange, ProxyItem, ProxyPhase, ProxyReading, ProxyStart, ProxyState};

mod proxy_checks;
pub use proxy_checks::{PROXY_CHECK_ID, ROUTE_CHECK_ID, proxy_check, route_check};

use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::desktop::{CapabilityInvalidation, SleepInhibitionSetting};
use kr_protocol::hostinfo::configuration::{self, Change, EditRefused, Edited, ValueEffect};
use kr_protocol::hostinfo::export::{Declared, Sentence};
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus, EffectiveConfiguration, EffectiveValue};
use kr_protocol::identity::WorkerProfile;
use kr_protocol::scalars::{Nullable, U64};
use kr_worker::config::{Resolver, effective_value};

use crate::error::{ControllerError, Result};
use crate::service::net::platform_proxy;

pub use ceilings::HardLimits;

/// Reads this environment's configuration.
#[must_use]
pub fn open(paths: &EnvironmentPaths) -> Resolver {
    #[cfg(test)]
    reads::note(paths);
    Resolver::open(paths)
}

/// How often this crate's cases read each environment's document through [`open`], so a case can
/// say that one acceptance read it once.
#[cfg(test)]
pub(crate) mod reads {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::{Mutex, PoisonError};

    use kr_ipc::paths::EnvironmentPaths;

    static READS: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

    pub(super) fn note(paths: &EnvironmentPaths) {
        let mut reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        *reads
            .entry(kr_worker::config::document_path(paths))
            .or_default() += 1;
    }

    /// The reads of this environment's document so far.
    pub(crate) fn of(paths: &EnvironmentPaths) -> u64 {
        READS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&kr_worker::config::document_path(paths))
            .copied()
            .unwrap_or(0)
    }
}

/// Returns one configuration document as this host records it.
///
/// The canonical contents of the parsed document rather than the bytes in the file, so a document
/// saved again with different spacing is the same document and a document whose meaning was changed
/// in place is a different one.
///
/// A document this build cannot use is recorded as none. It decides nothing, so there is nothing
/// for this host to have accepted.
#[must_use]
pub fn recorded(document: Option<&configuration::ConfigurationDocument>) -> Option<String> {
    document.map(configuration::contents)
}

/// Returns the document this environment last accepted, as its effects were derived from: `None`
/// where the registry records none.
///
/// The record decides the restrictions in force from the first request, before any acceptance. A
/// record this build cannot read is therefore not read as none, which would lift the rights
/// ceiling, the enrolment budgets and the disable policy the owner accepted: it is an error, and
/// the daemon does not start over it. A release that comes to refuse a record an earlier release
/// accepted (a raised oldest version, or a rule the validation gained) rewrites the registry's
/// record first, in a step of the registry's own chain.
///
/// # Errors
///
/// Returns the state the record is in when this build cannot use it: a version it does not read, a
/// member it does not know, a value the validation refuses, a level that is malformed or lower
/// than its sections need, or text that is no document.
pub fn from_record(
    recorded: Option<&str>,
) -> std::result::Result<Option<configuration::ConfigurationDocument>, configuration::DocumentState>
{
    let loaded = configuration::load(recorded.map(str::as_bytes));
    if loaded.fails_closed() {
        return Err(loaded.status.state);
    }
    Ok(loaded.document)
}

/// One written edit, with the lock still held.
///
/// The lock outlives the write on purpose: the effects of the new document have to land before
/// another writer can prepare an edit of its own. Dropping this value releases the lock.
///
/// What the edit *did* is not here, because writing a document is not putting it into force. The
/// caller passes the written document through the one acceptance path, and what comes back from
/// that is [`Applied`].
#[derive(Debug)]
pub struct WrittenEdit {
    /// The revision now on disk.
    pub revision: u64,
    /// Whether it applies immediately or only to sessions created afterwards.
    pub effect: ValueEffect,
    /// The lock, held until this value is dropped.
    pub lock: configuration::EditLock,
}

/// What this host has accepted, and what its effects did.
///
/// One value carries both, which is the whole point of it: a report is built from this rather
/// than from a second reading of the document, so the number a person is shown and the number
/// admission enforces cannot be two different readings of the same file.
#[derive(Debug)]
pub struct Accepted {
    /// The configuration the effects below came from.
    pub resolver: Resolver,
    /// The session number admission enforces.
    pub sessions: Enforced,
    /// The enrolment budgets the catalogue enforces.
    pub budgets: EnforcedBudgets,
    /// The disable policy the catalogue enforces.
    pub disable_policy: EnforcedDisablePolicy,
    /// What this document owed beyond the registry write.
    pub owed: configuration::Owed,
    /// The fence this acceptance raised, when the document's authority ceiling moved.
    pub barrier: Option<kr_protocol::action::RevocationBarrier>,
    /// The revision whose fence this environment durably owes, read back from that record.
    ///
    /// Not derived from [`Self::barrier`]: a fence raised by a daemon that has since stopped is
    /// owed although nothing in this process raised it, and a fence raised here is owed although
    /// an effect after it failed. `None` means the durable record says every worker answered.
    pub fence_owed: Option<kr_protocol::ids::AuthorityRevision>,
    /// Whether every effect this document owed was applied.
    ///
    /// Apart from [`Self::not_in_force`], which also covers a host that applied the document and
    /// could not record that it had. That one leaves the values in force and costs one more
    /// acceptance at the next start; a failed *effect* leaves the document not acted on, and a
    /// fence it owed not raised.
    pub effects_applied: bool,
    /// Why the document is not in force, when something stopped it.
    ///
    /// A failure cannot be dropped on the floor here: it is part of the value every caller
    /// already has to hold, so the report says it and the edit path returns it.
    pub not_in_force: Option<Sentence>,
    /// The rights ceiling a paired device's request is decided against.
    pub rights: EnforcedRights,
    /// The push gateways besides the official one that this host delivers through right now.
    ///
    /// What is in force, which is the document's list when the reading produced one and the list
    /// before it when it did not: a document nobody can read retires nothing.
    pub push_gateways: Vec<String>,
    /// The owner's description budgets in force.
    pub description_budgets: EnforcedDescriptionBudgets,
    /// The owner's limits in force.
    pub limits: EnforcedLimits,
}

/// The owner's description budgets in force, and where they came from.
///
/// The session number's rule: a reading that loaded a document decides them, whether the document
/// names them or leaves them to section 22's defaults, and one that decided nothing - no file, or
/// one this build cannot read - leaves the budgets this host last accepted in force.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnforcedDescriptionBudgets {
    /// What the document last accepted chose, unset where it chose neither budget.
    pub value: configuration::DescriptionBudgets,
    /// True when the document this report describes decided them.
    pub from_document: bool,
}

/// The owner's five limits as this host holds them: five plain numbers, each inside its range.
///
/// The compiled maximum stands for a limit the owner has not chosen, which is the value this host
/// used before the limits existed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptedLimits {
    /// The largest control frame this host reads, in bytes.
    pub control_frame_bytes: u64,
    /// The largest input frame this host reads, in bytes.
    pub input_frame_bytes: u64,
    /// The most changes one actor can have in flight in one session.
    pub outstanding_mutations: u64,
    /// The most attachments this host carries across all its sessions.
    pub attachments_per_host: u64,
    /// The most this host holds queued for one connection, in bytes.
    pub send_queue_bytes: u64,
}

impl Default for AcceptedLimits {
    fn default() -> Self {
        Self {
            control_frame_bytes: kr_protocol::limits::MAX_CONTROL_FRAME_LEN as u64,
            input_frame_bytes: kr_protocol::limits::MAX_INPUT_FRAME_LEN as u64,
            outstanding_mutations: kr_protocol::limits::MAX_OUTSTANDING_MUTATIONS as u64,
            attachments_per_host: kr_protocol::limits::MAX_CONCURRENT_ATTACHMENTS as u64,
            send_queue_bytes: kr_protocol::limits::MAX_SEND_QUEUE_BYTES as u64,
        }
    }
}

impl AcceptedLimits {
    /// What a reading puts in force: each limit as the document chose it where it is inside its
    /// range or left out, and `held` for a limit the reading refused, so that a value the host
    /// cannot honour never widens what it last accepted.
    #[must_use]
    pub fn decided(checked: &ceilings::LimitCeilings, held: Self) -> Self {
        let each = |limit: &ceilings::Ceiling<u64>, last: u64| {
            if limit.refused { last } else { limit.value }
        };
        Self {
            control_frame_bytes: each(&checked.control_frame_bytes, held.control_frame_bytes),
            input_frame_bytes: each(&checked.input_frame_bytes, held.input_frame_bytes),
            outstanding_mutations: each(&checked.outstanding_mutations, held.outstanding_mutations),
            attachments_per_host: each(&checked.attachments_per_host, held.attachments_per_host),
            send_queue_bytes: each(&checked.send_queue_bytes, held.send_queue_bytes),
        }
    }
}

/// The document as this host keeps it once it has accepted it: the document the reading loaded,
/// with the number in force written over each limit the reading refused.
///
/// A refused number is never kept. The copy of the accepted document is where a start finds the
/// limits this host accepted, and the copy has no other record of the number last accepted, so a
/// refused number kept in it would be read at the next start against the compiled maximum and
/// would widen what this host had accepted. A limit the reading accepted, or the document leaves
/// out, is kept as written.
#[must_use]
pub fn held_in(
    document: &configuration::ConfigurationDocument,
    held: AcceptedLimits,
) -> configuration::ConfigurationDocument {
    let mut kept = document.clone();
    let checked = ceilings::limits(&document.ceilings, ceilings::HOST_WIDE_COUNT_BUILT);
    if let Some(written) = kept.ceilings.limits.as_mut() {
        let keep = |member: &mut Nullable<u64>, limit: &ceilings::Ceiling<u64>, number: u64| {
            if limit.refused {
                *member = Nullable::some(number);
            }
        };
        keep(
            &mut written.control_frame_bytes,
            &checked.control_frame_bytes,
            held.control_frame_bytes,
        );
        keep(
            &mut written.input_frame_bytes,
            &checked.input_frame_bytes,
            held.input_frame_bytes,
        );
        keep(
            &mut written.outstanding_mutations,
            &checked.outstanding_mutations,
            held.outstanding_mutations,
        );
        keep(
            &mut written.attachments_per_host,
            &checked.attachments_per_host,
            held.attachments_per_host,
        );
        keep(
            &mut written.send_queue_bytes,
            &checked.send_queue_bytes,
            held.send_queue_bytes,
        );
    }
    kept
}

/// Whether the document on disk is one this host has not acted on, given the copy it accepted and
/// the limits it holds.
///
/// A document is the same as the copy when it differs from it only in a limit the reading refuses:
/// that limit is held at the number in force, as the copy holds it, so a refused number left in
/// the file does not make the file new at every start. Any other difference, a change to an
/// accepted limit included, makes it new.
#[must_use]
pub fn unaccepted(
    accepted: Option<&configuration::ConfigurationDocument>,
    on_disk: Option<&configuration::ConfigurationDocument>,
    held: AcceptedLimits,
) -> bool {
    accepted != on_disk.map(|document| held_in(document, held)).as_ref()
}

/// For each limit that carries words, whether a number below its compiled maximum has been in
/// force at any time since this daemon started.
///
/// A connection that was made under a lower number keeps it until it reconnects, and this host does
/// not know the history of its connections, so a limit that was lower and is at its maximum again
/// still owes the words about connections that are already open. The flags are held in memory and
/// never stored. A restart ends the daemon's own connections. It need not end those of a session's
/// worker, which keeps its endpoint across a restart (a worker that holds a lease withdraws only
/// the local connections that hold an attachment or a subscription, when it meets the newer
/// daemon): so a daemon that starts at the maximum still owes the words while a session that an
/// earlier run started is open ([`ceilings::LimitWorkers::earlier_run`]), whether or not it held a
/// lower number. A row's words about open connections go when its own flag is clear and no such
/// session is open. While the registry cannot be read they stay when the start found any such
/// session, because it cannot be told whether that session is still open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitsNarrowed {
    /// The control frame.
    pub control_frame_bytes: bool,
    /// The input frame.
    pub input_frame_bytes: bool,
    /// The changes in flight.
    pub outstanding_mutations: bool,
    /// The send queue.
    pub send_queue_bytes: bool,
}

impl LimitsNarrowed {
    /// The limits that are below their compiled maximum in `held`.
    #[must_use]
    pub fn of(held: AcceptedLimits) -> Self {
        let maxima = AcceptedLimits::default();
        Self {
            control_frame_bytes: held.control_frame_bytes < maxima.control_frame_bytes,
            input_frame_bytes: held.input_frame_bytes < maxima.input_frame_bytes,
            outstanding_mutations: held.outstanding_mutations < maxima.outstanding_mutations,
            send_queue_bytes: held.send_queue_bytes < maxima.send_queue_bytes,
        }
    }

    /// These flags, and those of the limits that are below their maximum in `held`.
    #[must_use]
    pub fn with(self, held: AcceptedLimits) -> Self {
        let now = Self::of(held);
        Self {
            control_frame_bytes: self.control_frame_bytes || now.control_frame_bytes,
            input_frame_bytes: self.input_frame_bytes || now.input_frame_bytes,
            outstanding_mutations: self.outstanding_mutations || now.outstanding_mutations,
            send_queue_bytes: self.send_queue_bytes || now.send_queue_bytes,
        }
    }
}

/// The limits this host last accepted, and the order they were accepted in.
///
/// The document's revision cannot order them, because a document edited by hand keeps its
/// revision. `sequence` starts at 1 when the daemon starts and advances by one exactly when an
/// acceptance changes a number, so a later acceptance always holds a higher one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldLimits {
    /// The acceptance that put these numbers in force, counted from the daemon's start.
    pub sequence: u64,
    /// The numbers in force.
    pub accepted: AcceptedLimits,
    /// The limits that were below their maximum at any time since this daemon started.
    pub narrowed: LimitsNarrowed,
}

/// The owner's five limits in force, and where they came from.
///
/// The session number's rule: a reading that loaded a document decides them, and one that decided
/// nothing - no file, or one this build cannot read - leaves the limits this host last accepted in
/// force.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnforcedLimits {
    /// The numbers in force.
    pub value: AcceptedLimits,
    /// True when the document this report describes decided them.
    pub from_document: bool,
    /// The limits that were below their maximum at any time since this daemon started.
    pub narrowed: LimitsNarrowed,
}

/// The rights ceiling a paired device's request is decided against, and where it came from.
///
/// Written by every acceptance whose reading produced a document, before the fence that reading
/// owes is raised, so a narrower ceiling decides every request from that moment. A reading that
/// produced none - no file, a file this build cannot read, a version it does not know - decides
/// nothing, and the ceiling already in force stays: a restriction an owner accepted is not lifted
/// because a later reading could not use the file it was in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnforcedRights {
    /// The rights a grant may carry on this host, when a ceiling is in force.
    pub ceiling: Option<kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>>,
    /// True when the document this report describes decided it.
    pub from_document: bool,
}

impl Accepted {
    /// Returns what this host's workers still owe the fence a ceiling here raised.
    ///
    /// `None` once every one of them has acknowledged it, which is what a completed revocation
    /// is. A revision that advanced is not one: a worker that has not answered still holds work
    /// admitted under the ceiling that was withdrawn.
    ///
    /// The answer is [`Self::fence_owed`], which is a reading of this environment's durable
    /// authority record. The barrier only supplies the names: an announcement this acceptance made
    /// knows which workers did not answer, and one made by a daemon that has since stopped does
    /// not, and a debt is owed either way.
    #[must_use]
    pub fn fence_outstanding(&self) -> Option<Sentence> {
        let revision = self.fence_owed?;
        let pending: Vec<kr_protocol::ids::SessionId> = self
            .barrier
            .as_ref()
            .filter(|barrier| !barrier.holds())
            .map(|barrier| barrier.pending().to_vec())
            .unwrap_or_default();
        let line = Sentence::new()
            .stated("authority revision ")
            .number(revision.get())
            .stated(" is in force for everything admitted from now on, and ");
        if pending.is_empty() {
            return Some(
                line.stated("this host's record of it has not been answered by every worker yet"),
            );
        }
        let mut line = line
            .number(pending.len() as u64)
            .stated(" of this host's workers have not acknowledged the fence yet (");
        for (index, session_id) in pending.iter().enumerate() {
            if index > 0 {
                line = line.stated(", ");
            }
            line = line.identifier(session_id);
        }
        Some(line.stated(")"))
    }

    /// The state of a host acting on exactly what this document says.
    ///
    /// What the daemon's acceptance comes to when every effect landed, and what a report built
    /// without one describes: one reading, nothing outstanding, and this document's own numbers
    /// in force.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn in_force(resolver: Resolver, limits: HardLimits) -> Self {
        let sessions = session_limit_in_force(&resolver, limits).map_or(
            Enforced {
                value: kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64,
                from_document: false,
            },
            |value| Enforced {
                value,
                from_document: true,
            },
        );
        let rights = EnforcedRights {
            ceiling: ceilings::configured_rights(&resolver.ceilings()),
            from_document: resolver.loaded().document.is_some(),
        };
        let description_budgets = description_budgets_in_force(&resolver).map_or(
            EnforcedDescriptionBudgets::default(),
            |value| EnforcedDescriptionBudgets {
                value,
                from_document: true,
            },
        );
        let limits = limits_in_force(&resolver, AcceptedLimits::default()).map_or(
            EnforcedLimits::default(),
            |value| EnforcedLimits {
                value,
                from_document: true,
                narrowed: LimitsNarrowed::of(value),
            },
        );
        let budgets = catalogue::budgets_in_force(&resolver).map_or(
            EnforcedBudgets {
                value: configuration::EnrolmentBudgets::default(),
                from_document: false,
            },
            |value| EnforcedBudgets {
                value,
                from_document: true,
            },
        );
        let disable_policy = catalogue::disable_policy_in_force(&resolver).map_or(
            EnforcedDisablePolicy {
                value: Some(kr_protocol::admission::RevocationPolicy::WarnOnly),
                from_document: false,
            },
            |value| EnforcedDisablePolicy {
                value: Some(value),
                from_document: true,
            },
        );
        let push_gateways = resolver
            .loaded()
            .document
            .as_ref()
            .map_or_else(Vec::new, |document| document.push.gateways().to_vec());
        Self {
            resolver,
            sessions,
            budgets,
            disable_policy,
            owed: configuration::Owed::default(),
            barrier: None,
            fence_owed: None,
            effects_applied: true,
            not_in_force: None,
            rights,
            push_gateways,
            description_budgets,
            limits,
        }
    }
}

/// The session number admission enforces, and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Enforced {
    /// The number admission enforces right now.
    pub value: u64,
    /// True when the document this report describes is what decided it.
    ///
    /// A document that is absent, one this build cannot read and one whose effects failed all
    /// leave the restriction the owner accepted exactly where it was, and then this is false and
    /// the number is the retained one. Reporting the product default in that case would print a
    /// number nothing is enforcing.
    pub from_document: bool,
}

/// The enrolment budgets the catalogue enforces, and where they came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnforcedBudgets {
    /// The budgets each enrolment and synchronisation is held to right now.
    pub value: configuration::EnrolmentBudgets,
    /// True when the document this report describes decided them. A document that decided
    /// nothing leaves the budgets the owner accepted where they were, and then this is false.
    pub from_document: bool,
}

/// The disable policy the catalogue enforces, and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnforcedDisablePolicy {
    /// What happens to a live binding whose release is revoked, right now, or `None` where this
    /// host holds a policy it could not read.
    pub value: Option<kr_protocol::admission::RevocationPolicy>,
    /// True when the document this report describes decided it and it is in force.
    pub from_document: bool,
}

/// What this daemon last accepted, so the next acceptance can tell what moved.
#[derive(Clone, Debug, Default)]
pub struct AcceptedState {
    /// The revision whose effects are in force.
    pub revision: u64,
    /// The document those effects came from, when this host could use one.
    pub document: Option<configuration::ConfigurationDocument>,
    /// The session number admission enforces because of it.
    ///
    /// Written as soon as the registry takes it, before the effects after it are attempted, so a
    /// later failure cannot leave this describing a number admission has stopped enforcing.
    pub sessions: u64,
}

/// The ordinary preferences in force, for the effects that act on them.
///
/// A preference takes effect by being read, and the things that read one - the sleep inhibitor,
/// the desktop reading a session is created in - run outside the acceptance that decided it. This
/// is the value they read, written from the document that was accepted, so an effect acts on the
/// reading the report describes rather than on a second reading taken a moment later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InForce {
    /// Whether this host keeps itself awake for work it has admitted, and on which power source.
    pub sleep_inhibition: SleepInhibitionSetting,
    /// The execution context a session is created in, where the configuration chooses one.
    ///
    /// The product default is the platform's own answer, which is established when the desktop is
    /// read rather than here, so this is the choice above it rather than the resolved value.
    pub worker_profile: Option<WorkerProfile>,
    /// The installed packages whose command integration a session created now applies.
    pub command_integrations: Vec<String>,
    /// The variables a session started now with this host's environment is given beside it. The
    /// values are the owner's own and are printed by nothing.
    pub environment_additions: configuration::EnvironmentAdditions,
    /// The test suites a workflow's `run_tests` node can name, by name.
    pub test_suites: std::collections::BTreeMap<String, configuration::TestSuite>,
    /// Why this host fails closed, when it cannot use its configuration document.
    pub unusable: Option<Unusable>,
}

impl InForce {
    /// Reads the preferences from one configuration.
    #[must_use]
    pub fn of(resolver: &Resolver) -> Self {
        Self {
            sleep_inhibition: resolver.sleep_inhibition(None).value,
            worker_profile: resolver.chosen_worker_profile(),
            command_integrations: resolver.command_integrations().value,
            environment_additions: resolver.environment_additions().value,
            test_suites: resolver
                .loaded()
                .document
                .as_ref()
                .map(|document| document.automation.suites().clone())
                .unwrap_or_default(),
            unusable: Unusable::of(resolver.loaded()),
        }
    }
}

/// A configuration document this host cannot use, and what it says about it.
///
/// While one is in force the host takes the narrowest value of each preference and selection: its
/// descriptions are off, it creates no new session (the owner's choice between the two worker
/// profiles is in the document, and neither is inside the other), and its proxy-bound transports
/// are closed from the next start. The restrictions the host accepted from the document before stay
/// in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unusable {
    /// How the document turned out.
    pub state: configuration::DocumentState,
    /// What was found, what happens meanwhile and how to put it right, as the document's status
    /// says it.
    pub detail: String,
}

impl Unusable {
    /// What a document this host cannot use is, or `None` for one it can use or that is absent.
    #[must_use]
    pub fn of(loaded: &configuration::Loaded) -> Option<Self> {
        loaded.fails_closed().then(|| Self {
            state: loaded.status.state,
            detail: loaded.status.detail.as_str().to_owned(),
        })
    }

    /// The refusal of a new session. It names the document by its file name, as the daemon's other
    /// refusals do, because a paired device reads it too.
    #[must_use]
    pub fn refusal(&self) -> String {
        format!(
            "this host's configuration document ({}) cannot be used ({}), so it creates no new \
             session, whatever execution context the request names: {}",
            configuration::FILE_NAME,
            self.state.as_str(),
            self.detail
        )
    }

    /// The refusal of a request that would leave this host through a proxy the document may have
    /// named. It is what the daemon says for as long as it runs: the route is read when it starts,
    /// so a document put right since opens it at the next start and not before.
    #[must_use]
    pub fn outbound_refusal(&self) -> String {
        format!(
            "this host's control daemon started over a configuration document it could not use \
             ({}, {}), so it sends nothing through the proxy that document may name and nothing \
             around it, until it starts again over one it can use: {}",
            configuration::FILE_NAME,
            self.state.as_str(),
            self.detail
        )
    }
}

/// How this daemon's connections to services leave the host (HTTPS, and mail submission), as it read
/// the document when it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    /// Directly: the document named no proxy.
    Direct,
    /// Through the proxy the document named.
    Through(kr_transport::config::ProxyUrl),
    /// Not at all: the document could not be used, so a proxy it may have named is not known, and
    /// "nothing goes around it" means nothing goes. Carries the refusal a request is given.
    Closed(String),
}

impl Outbound {
    /// The proxy a client is built with, or the refusal when nothing may leave.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::NotConfigured`] when the route is closed.
    pub fn proxy(&self) -> Result<Option<&kr_transport::config::ProxyUrl>> {
        match self {
            Self::Direct => Ok(None),
            Self::Through(proxy) => Ok(Some(proxy)),
            Self::Closed(refusal) => Err(ControllerError::NotConfigured(refusal.clone())),
        }
    }
}

/// The selections this daemon read when it started, which are what it acts on until it next starts.
///
/// The network endpoint, the voice service, the backup uploader, the authority feed, the mailbox
/// placement and the relay lease keeper are built once, at startup, from the document on disk
/// then. A later edit applies at the next start, and `kr doctor` compares the two so an owner who
/// changed one can see that it is not in force yet. Two readings are equal when they select the
/// same and both leave the outbound route open or both close it: why a document could not be used
/// is not a selection, and neither is what the platform said.
///
/// The sections are held as two views (see [`declared`]). [`Started::declared`] is the document's
/// own, which every decision about stored state reads; [`Started::served`] is what the daemon
/// builds services from, and is empty while [`Started::route_closed`] is set.
#[derive(Clone, Debug, Default)]
pub struct Started {
    /// The seven sections as the document says them.
    pub declared: declared::Declared,
    /// Why every outbound route the proxy governs is closed, when the document could not be used.
    pub unusable: Option<Unusable>,
    /// Why the route is closed, when the document is usable and follows the platform's proxy
    /// settings and the platform's setting cannot be followed or read. It is no reason to refuse a
    /// session: the host serves its local socket and says that the route is closed.
    pub route_closed: Option<platform_proxy::Closed>,
    /// What the platform's settings held when the daemon started, or that it did not read them.
    pub reading: platform_proxy::Reading,
    /// The route the document and that reading gave.
    pub followed: platform_proxy::Followed,
    /// The login the stored item holds for the proxy the route goes through, read once at the
    /// start. Every client that goes through the proxy holds a clone, so they share one verdict.
    /// It is no selection: the written equality below does not compare it.
    pub proxy_login: Option<kr_transport::proxy::ProxyCredential>,
    /// What reading the stored login at the start found, kept after any state of the check.
    pub proxy_item: ProxyItem,
}

impl PartialEq for Started {
    fn eq(&self, other: &Self) -> bool {
        let (this, that) = (&self.declared, &other.declared);
        network_selects_alike(&this.network, &that.network)
            && this.voice == that.voice
            && this.own_voice == that.own_voice
            && this.storage == that.storage
            && this.authority == that.authority
            && this.mailbox == that.mailbox
            && this.relay == that.relay
            && self.unusable.is_some() == other.unusable.is_some()
            && self.route_closed.is_some() == other.route_closed.is_some()
    }
}

impl Eq for Started {}

/// Whether two readings of the network section select the same thing.
///
/// An option the document leaves out and the default the section gives it are one selection: a
/// document that did not name `enabled` and one that says `false` both keep the host off the
/// network, and relaunching the daemon over the second changes nothing. So the readings are
/// compared by what they select, through the section's own accessors, and not by how they spell it.
/// The destructuring names every field, so a field added to the section is a compile error here
/// until it is compared.
fn network_selects_alike(
    one: &configuration::NetworkSelection,
    other: &configuration::NetworkSelection,
) -> bool {
    let configuration::NetworkSelection {
        enabled: _,
        bind_address: _,
        relay_urls: _,
        pkarr_publisher_url: _,
        pkarr_resolver_url: _,
        dns_origin: _,
        relay_trust_anchors: _,
        relay_only: _,
        local_discovery: _,
        mainline_dht: _,
        proxy_url: _,
        platform_proxy: _,
    } = one;
    one.joins() == other.joins()
        && one.bind_address() == other.bind_address()
        && one.relay_urls() == other.relay_urls()
        && one.pkarr_publisher_url() == other.pkarr_publisher_url()
        && one.pkarr_resolver_url() == other.pkarr_resolver_url()
        && one.dns_origin() == other.dns_origin()
        && one.relay_trust_anchors() == other.relay_trust_anchors()
        && one.relay_only() == other.relay_only()
        && one.local_discovery() == other.local_discovery()
        && one.mainline_dht() == other.mainline_dht()
        && one.proxy_url() == other.proxy_url()
        && one.platform_proxy() == other.platform_proxy()
}

impl Started {
    /// Reads the selections from one reading of the document and one reading of the platform: the
    /// document's own when it is usable, and the narrowest, selecting nothing and sending
    /// nothing, when this host cannot use it. A document that is absent selects nothing and
    /// leaves the outbound route direct.
    ///
    /// `reading` is what the platform's settings held, or [`platform_proxy::Reading::NotRead`]
    /// when the start did not follow them. A followed setting that cannot be followed closes the
    /// route and leaves the document's sections as they are.
    #[must_use]
    pub fn of(loaded: &configuration::Loaded, reading: &platform_proxy::Reading) -> Self {
        let Some(document) = loaded.document.as_ref() else {
            return Self {
                unusable: Unusable::of(loaded),
                ..Self::default()
            };
        };
        let declared = declared::Declared {
            network: document.network.clone(),
            voice: document.voice.clone(),
            own_voice: document.own_voice.clone(),
            storage: document.storage.clone(),
            authority: document.authority.clone(),
            mailbox: document.mailbox.clone(),
            relay: document.relay.clone(),
        };
        let followed = platform_proxy::route_of(&declared.network, reading);
        let route_closed = match &followed {
            platform_proxy::Followed::Closed(closed) => Some(*closed),
            _ => None,
        };
        Self {
            declared,
            unusable: None,
            route_closed,
            reading: reading.clone(),
            followed,
            proxy_login: None,
            proxy_item: ProxyItem::Absent,
        }
    }

    /// The sections this daemon starts services from: the document's while the route is open,
    /// and none while it is closed.
    #[must_use]
    pub fn served(&self) -> declared::Served<'_> {
        declared::Served::over(&self.declared, self.route_closed.is_some())
    }

    /// What a refusal says of a closed route (clause S of the sentences a person reads), or none
    /// while the route is open.
    #[must_use]
    pub fn route_closed_clause(&self) -> Option<String> {
        self.route_closed
            .as_ref()
            .map(platform_proxy::Closed::refusal)
    }

    /// What a request that needs a network says of a closed route: clause S, and clause N when the
    /// document selects no network either, which a restart would not change.
    #[must_use]
    pub fn route_closed_network_clause(&self) -> Option<String> {
        self.route_closed_clause().map(|clause| {
            if self.declared.network.joins() {
                clause
            } else {
                format!("{clause}; this host's configuration selects no network either")
            }
        })
    }
}

/// What one applied edit did.
///
/// Every field but the first two is what the acceptance path observed, not what the request
/// intended: a change that names the value the document already held fences nothing and
/// invalidates nothing, and this says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The revision now in force.
    pub revision: u64,
    /// Whether it applies immediately or only to sessions created afterwards.
    pub effect: ValueEffect,
    /// The capability evidence this change invalidated.
    ///
    /// Invalidated, never migrated: a running worker keeps the profile it was created in, and the
    /// new value applies to sessions created afterwards.
    pub invalidated: Vec<CapabilityInvalidation>,
    /// True when this change moved the authority ceiling, so dispatch was fenced before it was
    /// acknowledged.
    pub fences_dispatch: bool,
    /// The revision the fence was raised at, when one was.
    pub authority_revision: Option<kr_protocol::ids::AuthorityRevision>,
    /// True when every affected worker's barrier held before this returned.
    ///
    /// A revision that advanced is not a completed revocation. A worker that has not acknowledged
    /// its fence still holds work admitted under the old authority, and a caller told the change
    /// is in force would be told something that is not yet true of that worker.
    pub barrier_holds: bool,
    /// How many workers had not acknowledged the fence when this returned.
    pub pending_workers: u64,
}

/// Applies one validated edit to this environment's configuration document.
///
/// The order matters and is the whole of section 26's "validate edits before applying a versioned
/// revision".
///
/// 1. Take this environment's edit lock, and hold it to the end.
/// 2. Read the document. One this build cannot use is not edited at all.
/// 3. Apply the change and validate the result. A result that does not validate is refused here,
///    with nothing written.
/// 4. Read the document again, immediately before the write, and refuse when its revision or its
///    condition has moved.
/// 5. Write, atomically and owner-only.
///
/// The lock is what makes steps 2 to 5 one edit; the second read is what catches a writer that
/// ran without the lock, which is what a document restored from a backup underneath a running
/// host looks like.
///
/// Putting the written document into force is the caller's, because every effect needs the running
/// daemon, and it happens through the one acceptance path an externally edited document also takes
/// rather than through a second one built from the request.
///
/// # Errors
///
/// Returns [`ControllerError::Configuration`] when the document may not be edited, when the result
/// does not validate, or when another writer moved the revision first.
#[cfg(any(test, feature = "testing"))]
pub fn apply(paths: &EnvironmentPaths, change: &Change, limits: HardLimits) -> Result<WrittenEdit> {
    apply_standing(paths, change, limits, &|write| write())
}

/// The write an edit makes, handed to the admission that decides whether it may be made.
pub type Write<'a> = &'a mut dyn FnMut() -> Result<()>;

/// What decides whether an edit's write is made: it is given the write, and runs it or refuses.
pub type Standing<'a> = &'a (dyn Fn(Write<'_>) -> Result<()> + Sync);

/// `apply` for an edit made under an admission: `standing` runs the write, and decides whether it
/// runs at all.
///
/// The admission is asked at the last moment, once the edit lock is held and the edit is read,
/// validated and ready, and held until the write is done: whatever the edit waited for before that
/// (another writer's lock, the document's own read) happened before the question, so an admission
/// that lapsed during it is refused here with nothing written.
///
/// # Errors
///
/// As `apply`, and whatever `standing` refuses with, in which case nothing was written.
pub fn apply_standing(
    paths: &EnvironmentPaths,
    change: &Change,
    limits: HardLimits,
    standing: Standing<'_>,
) -> Result<WrittenEdit> {
    // Held across the read, the edit and the replacement, and handed back to the caller so the
    // effects of the edit land before another writer can prepare one.
    let lock = kr_worker::config::lock(paths).map_err(ControllerError::Configuration)?;
    let loaded = kr_worker::config::load(paths);
    let edited = configuration::edit(&loaded, change).map_err(refused)?;
    // A ceiling the intersection would refuse is refused here, before it is written. Section 26
    // rejects a more permissive value; a document that recorded one and was then quietly read back
    // narrower would be a rejection nobody was told about, and an owner who lowered a number and
    // then raised it past the limit would find the low number gone.
    let held = loaded.document.as_ref().map(|document| &document.ceilings);
    if let Some(problem) = refused_ceiling(&edited.document.ceilings, held, limits) {
        return Err(ControllerError::Configuration(problem.render()));
    }
    standing(&mut || write(paths, &edited))?;
    Ok(WrittenEdit {
        revision: edited.revision,
        effect: edited.effect,
        lock,
    })
}

/// Returns why a document's ceilings would not be applied as written, when one would not.
///
/// `held` is what the document held before the edit. A description budget or a limit is refused
/// only when the edit changes it: a reserve the owner wrote that this machine's memory has since
/// made the lesser of the two stays in the document, and must not stop the owner editing anything
/// else.
fn refused_ceiling(
    ceilings: &kr_protocol::hostinfo::configuration::ConfigurationCeilings,
    held: Option<&kr_protocol::hostinfo::configuration::ConfigurationCeilings>,
    limits: HardLimits,
) -> Option<Sentence> {
    let sessions = ceilings::session_limit(ceilings, limits);
    if sessions.refused {
        let mut line = Sentence::new().stated("a session number of ");
        line = match sessions.configured {
            Some(asked) => line.number(asked),
            None => line.stated("none"),
        };
        let line = line.stated(" is more permissive than what is in force: ");
        return Some(match sessions.narrowed_by {
            Some(why) => line.sentence(&why),
            None => line.stated("this host's own limit"),
        });
    }
    let enrolment = ceilings::enrolment(ceilings);
    if enrolment.refused {
        return Some(enrolment.narrowed_by.unwrap_or_else(|| {
            Sentence::new()
                .stated("this enrolment budget is more permissive than section 11 allows")
        }));
    }
    let description = ceilings::description_budgets(ceilings, limits);
    let before = held
        .and_then(|held| held.description_budgets)
        .unwrap_or_default();
    let after = ceilings.description_budgets.unwrap_or_default();
    for (altered, budget) in [
        (
            before.process_memory_bytes != after.process_memory_bytes,
            &description.process_memory,
        ),
        (
            before.reserve_bytes != after.reserve_bytes,
            &description.reserve,
        ),
    ] {
        if altered && budget.refused {
            return Some(budget.narrowed_by.clone().unwrap_or_else(|| {
                Sentence::new()
                    .stated("this description budget is more permissive than this host allows")
            }));
        }
    }
    ceilings::refused_limit(
        held.and_then(|held| held.limits),
        ceilings,
        ceilings::HOST_WIDE_COUNT_BUILT,
    )
}

/// Writes an edit whose base revision is still the one on disk.
fn write(paths: &EnvironmentPaths, edited: &Edited) -> Result<()> {
    // Read again, here, rather than trusting the read the edit was built from. Between the two a
    // second writer may have applied its own edit, and writing over it would lose a choice
    // somebody made rather than change one.
    configuration::still_current(edited, &kr_worker::config::load(paths)).map_err(refused)?;
    write_document(
        &kr_worker::config::document_path(paths),
        edited.contents.as_bytes(),
    )
}

/// Writes the configuration document at `path`. The directories it needs are made owner-only
/// whatever the mask of the process, and so is the document: it decides how this host behaves.
fn write_document(path: &std::path::Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        let _ = kr_ipc::paths::create_dir_all_owner_only(parent);
    }
    kr_ipc::paths::write_owner_only_file(path, contents).map_err(ControllerError::Ipc)
}

/// Turns a refusal into this crate's error.
fn refused(refused: EditRefused) -> ControllerError {
    ControllerError::Configuration(format!("{refused}"))
}

/// Returns one reported location: the rule this platform follows, or the variable that replaced it.
/// An environment whose state directory was named by `KR_STATE_DIR` keeps its document inside that
/// directory on every platform, so `chosen_by_variable` is what decides whether the documented rule
/// still describes where a file is.
fn location(
    what: &'static str,
    chosen_by_variable: bool,
    documented: &'static str,
) -> kr_protocol::hostinfo::ReportedLocation {
    kr_protocol::hostinfo::ReportedLocation {
        what: what.to_owned(),
        documented: kr_protocol::hostinfo::export::Stated::new(if chosen_by_variable {
            configuration::DOCUMENTED_BY_VARIABLE
        } else {
            documented
        }),
    }
}

/// Builds the effective-value report for one environment.
///
/// Every ordinary preference with its source and its effect, every ceiling with what narrowed it,
/// the precedence ladder in order, the documented overrides, the secure-store references by name,
/// and any document beside this one that this build no longer reads.
#[must_use]
pub fn effective(
    accepted: &Accepted,
    limits: HardLimits,
    platform_profile: WorkerProfile,
    workers: ceilings::LimitWorkers,
    followed: &platform_proxy::Followed,
) -> EffectiveConfiguration {
    let resolver = &accepted.resolver;
    let ceilings = resolver.ceilings();
    let power = resolver.sleep_inhibition(None);
    let profile = resolver.worker_profile(None, platform_profile);
    let shell_mode = resolver.shell_mode(None);
    let integrations = resolver.command_integrations();
    let additions = resolver.environment_additions();
    let runtime = resolver.runtime_directory();
    let state = resolver.state_directory();
    // Each row carries what its value is made of. The two settings resolve to one of this build's
    // own words; the command integrations to packages the owner named; the two directories resolve
    // to a path this host composed from a home directory, an environment variable or an owner's
    // own choice, and a path is not this build's to publish to anybody but the owner.
    let mut values: Vec<EffectiveValue> = vec![
        effective_value(&power, &Declared::term(power.value.as_str())),
        effective_value(&profile, &Declared::term(profile.value.as_str())),
        effective_value(&shell_mode, &Declared::term(shell_mode.value.as_str())),
        // The packages are names the owner wrote down, so an export carries their class and
        // length rather than which agents this host runs.
        effective_value(
            &integrations,
            &if integrations.value.is_empty() {
                Declared::stated("none")
            } else {
                Declared::names(integrations.value.iter().map(String::as_str))
            },
        ),
        // The variables are names the owner chose and their values are the owner's own, written
        // in the document and nowhere else: the row says which are added and never what to.
        effective_value(
            &additions,
            &if additions.value.is_empty() {
                Declared::stated("none")
            } else {
                Declared::names(additions.value.keys().map(String::as_str))
            },
        ),
        effective_value(
            &runtime,
            &Declared::path(std::path::Path::new(&runtime.value)),
        ),
        effective_value(&state, &Declared::path(std::path::Path::new(&state.value))),
    ];
    // The network and the voice broker: what the document selects, where it said so, and that it
    // applies at the next start. A location and a path are each declared as what they are, so the
    // owner reading their own report sees the address and an export carries its class and length.
    values.extend(configuration::selection_rows(
        resolver.loaded().document.as_ref(),
        &resolver.document().display().to_string(),
    ));
    // The proxy this host follows from its machine's settings, as it read them when it started.
    // Nothing in it comes from the document as it stands now, so it stays what is in force until
    // the next start whatever the document says.
    if let platform_proxy::Followed::Through(proxy, _, source) = followed {
        values.push(configuration::platform_proxy_origin_row(
            &proxy.to_string(),
            source.label(),
        ));
    }
    // The owner's two settings for descriptions, read by the daemon through the same resolver, and
    // applied as soon as they are written.
    values.extend(configuration::descriptions_rows(
        &resolver.description_settings(),
        &resolver.document().display().to_string(),
    ));
    // The ownership the owner wrote down for each package's agent. Nothing acts on it, and the
    // row says so.
    values.push(configuration::agents_row(
        resolver.loaded().document.as_ref(),
        &resolver.document().display().to_string(),
    ));
    // The test suites workflows can run, by name and declared output paths, and never by command.
    values.extend(configuration::automation_rows(
        resolver.loaded().document.as_ref(),
        &resolver.document().display().to_string(),
    ));
    // The push gateways besides the official one that a credential may name, which the host takes
    // whenever the document is put into force.
    values.push(configuration::push_row(
        &accepted.push_gateways,
        resolver.loaded().document.as_ref(),
        &resolver.document().display().to_string(),
    ));
    // The members of a document of a higher level that this build ignores. The row is how the
    // report, and the check that reads it, know that this build applies less than the document
    // says and will not edit it.
    if let Some(newer) = &resolver.loaded().newer {
        values.push(configuration::ignored_row(
            newer,
            &resolver.document().display().to_string(),
        ));
    }
    // What the document asks for, narrowed by what this machine allows, and then replaced by the
    // number admission is actually enforcing. The two are the same on an ordinary host; where they
    // differ - an unusable document, or effects that failed - the report prints the one in force
    // and says why it is not the one written down.
    let sessions = ceilings::enforced(
        ceilings::session_limit(&ceilings, limits),
        accepted.sessions,
    );
    let enrolment = ceilings::enforced_budgets(ceilings::enrolment(&ceilings), accepted.budgets);

    let doc_path = resolver.document().display().to_string();
    let (session_source, session_origin) = if !accepted.sessions.from_document {
        // The document in front of this report did not decide the number. Saying it came from the
        // host configuration would name the wrong document; saying it is the product default
        // would be a number nothing is enforcing.
        (
            if sessions.value == kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64 {
                configuration::ValueSource::Default
            } else {
                configuration::ValueSource::HostConfiguration
            },
            None,
        )
    } else if ceilings.session_limit.is_present() {
        (
            configuration::ValueSource::HostConfiguration,
            Some(doc_path.clone()),
        )
    } else {
        (configuration::ValueSource::Default, None)
    };

    // An enrolment section may name one budget and leave the other nine out, so "the document
    // supplied this" is per budget rather than per section, and it is presence that answers it: a
    // budget written with the number the schema already uses was still chosen by whoever wrote it.
    let supplied_budgets = ceilings
        .enrolment
        .as_ref()
        .map(configuration::ConfiguredEnrolmentBudgets::supplied)
        .unwrap_or_default();
    // Where this reading decided nothing, the budgets in force are the ones this host last
    // accepted, and no document in front of this report is their origin.
    let budgets_decided = accepted.budgets.from_document;
    let (enrolment_source, enrolment_origin) = if !budgets_decided {
        (
            if enrolment.value == configuration::EnrolmentBudgets::default() {
                configuration::ValueSource::Default
            } else {
                configuration::ValueSource::HostConfiguration
            },
            None,
        )
    } else if supplied_budgets.is_empty() {
        (configuration::ValueSource::Default, None)
    } else {
        (
            configuration::ValueSource::HostConfiguration,
            Some(doc_path.clone()),
        )
    };

    // The disable policy, as the budgets are reported: where this reading decided nothing, the
    // policy in force is the one this host last accepted, and no document in front of this report
    // is its origin.
    let disable_policy = ceilings::enforced_disable_policy(
        ceilings::disable_policy(&ceilings),
        accepted.disable_policy,
    );
    let (policy_source, policy_origin) = if !accepted.disable_policy.from_document {
        (
            if disable_policy.value == Some(kr_protocol::admission::RevocationPolicy::WarnOnly) {
                configuration::ValueSource::Default
            } else {
                configuration::ValueSource::HostConfiguration
            },
            None,
        )
    } else if ceilings.disable_policy.is_some() {
        (
            configuration::ValueSource::HostConfiguration,
            Some(doc_path.clone()),
        )
    } else {
        (configuration::ValueSource::Default, None)
    };
    // The owner's description budgets: each is the owner's where the budgets in force name it, and
    // the number in force is the intersection's, never the one the owner wrote when it is refused.
    // A reading that decided nothing leaves the budgets this host last accepted, which no document
    // in front of this report names.
    let chosen = accepted.description_budgets.value;
    let description = ceilings::enforced_description_budgets(
        ceilings::intersect_description_budgets(chosen, limits),
        accepted.description_budgets.from_document,
    );
    let described = |written: bool| {
        if written {
            (
                configuration::ValueSource::HostConfiguration,
                accepted
                    .description_budgets
                    .from_document
                    .then(|| doc_path.clone()),
            )
        } else {
            (configuration::ValueSource::Default, None)
        }
    };
    let (process_memory_source, process_memory_origin) =
        described(chosen.process_memory_bytes.is_present());
    let (reserve_source, reserve_origin) = described(chosen.reserve_bytes.is_present());
    // The owner's five limits, each the owner's where the document wrote one. The number in force is
    // the document's where this reading decided it (the compiled maximum where it wrote none), and
    // the number last accepted where the reading decided nothing or refused the limit.
    let owner_limits = ceilings::enforced_limits(
        ceilings::limits(&ceilings, ceilings::HOST_WIDE_COUNT_BUILT),
        accepted.limits,
        workers,
    );
    let limits_document = doc_path.clone();
    let limit_row = |key: &str, limit: &ceilings::Ceiling<u64>| {
        let (source, origin) = if limit.configured.is_some() {
            (
                configuration::ValueSource::HostConfiguration,
                Some(limits_document.clone()),
            )
        } else {
            (configuration::ValueSource::Default, None)
        };
        ceilings::report(
            key,
            limit,
            source,
            origin,
            configuration::ValueEffect::Immediately,
            |bytes| Sentence::new().number(*bytes),
        )
    };
    let policy_line = |policy: &Option<kr_protocol::admission::RevocationPolicy>| match policy {
        None => Sentence::new().stated("not known: the policy this host holds could not be read"),
        Some(kr_protocol::admission::RevocationPolicy::WarnOnly) => Sentence::new()
            .stated("warn only: a live binding on a revoked release keeps serving, and says so"),
        Some(kr_protocol::admission::RevocationPolicy::DisableAtNextAdmission) => Sentence::new()
            .stated(
                "disable at the next admission: a live binding on a revoked release keeps \
                 observing and admits nothing more",
            ),
        Some(kr_protocol::admission::RevocationPolicy::DisableAtOnce) => Sentence::new().stated(
            "disable at once: a live binding on a revoked release closes at its next admission \
             boundary",
        ),
    };

    // What the document asks for, and the ceiling a paired device's request is decided against.
    // They are the same on an ordinary host. Where this reading decided nothing - no document, one
    // this build cannot read, one at a version it does not know - the ceiling this host last
    // accepted is still the one in force, and the report says so rather than printing a lifted
    // ceiling nothing is enforcing.
    let configured_rights = ceilings::configured_rights(&ceilings);
    let enforced_rights = &accepted.rights;
    let (rights_source, rights_origin) = if !enforced_rights.from_document {
        (
            if enforced_rights.ceiling.is_some() {
                configuration::ValueSource::HostConfiguration
            } else {
                configuration::ValueSource::Default
            },
            None,
        )
    } else if ceilings.grant_rights.is_present() {
        (
            configuration::ValueSource::HostConfiguration,
            Some(doc_path),
        )
    } else {
        (configuration::ValueSource::Default, None)
    };
    let rights_line =
        |rights: &kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>| {
            if rights.is_empty() {
                Sentence::new().stated("no right")
            } else {
                Sentence::new().terms(rights.iter().map(|right| right.as_str()), ", ")
            }
        };
    EffectiveConfiguration {
        schema_version: U64::new(configuration::VERSION),
        revision: U64::new(resolver.revision()),
        document: resolver.document().display().to_string(),
        status: resolver.status().clone(),
        runtime_directory: runtime.value.clone(),
        state_directory: state.value.clone(),
        // The rule this platform follows, not one account's answer to it. A location an
        // allowlisted variable chose says so instead, because there is no rule left to quote.
        locations: vec![
            location(
                "document",
                state.variable.is_some(),
                configuration::DOCUMENTED_DOCUMENT,
            ),
            location(
                "runtime_directory",
                runtime.variable.is_some(),
                configuration::DOCUMENTED_RUNTIME_ROOT,
            ),
            location(
                "state_directory",
                state.variable.is_some(),
                configuration::DOCUMENTED_STATE_ROOT,
            ),
        ],
        precedence: configuration::PRECEDENCE
            .iter()
            .map(|source| kr_protocol::hostinfo::export::Stated::new(source.describe()))
            .collect(),
        overrides: resolver.overrides(),
        values,
        ceilings: vec![
            ceilings::report(
                "session_limit",
                &sessions,
                session_source,
                session_origin,
                configuration::ValueEffect::Immediately,
                |limit| Sentence::new().number(*limit),
            ),
            ceilings::report(
                "enrolment",
                &enrolment,
                enrolment_source,
                enrolment_origin,
                configuration::ValueEffect::Immediately,
                |budgets| {
                    let mut line = Sentence::new()
                        .number(budgets.metadata_bytes)
                        .stated(" metadata bytes, ")
                        .number(budgets.metadata_entries)
                        .stated(" entries, ")
                        .number(budgets.retained_generations)
                        .stated(" generations retained, ")
                        .number(budgets.retained_metadata_bytes)
                        .stated(" retained metadata bytes, ")
                        .number(budgets.cached_payload_bytes)
                        .stated(" cached payload bytes, ")
                        .number(budgets.package_bytes)
                        .stated(" per package, ")
                        .number(budgets.object_count)
                        .stated(" objects, ")
                        .number(budgets.expanded_pack_bytes)
                        .stated(" expanded, ")
                        .number(budgets.transfer_bytes)
                        .stated(" per transfer, ")
                        .number(budgets.compilation_ms)
                        .stated(" ms to compile");
                    if budgets.full_offline_mirror {
                        line = line.stated(", full offline mirror");
                    }
                    // Which of the eleven this host's configuration chose, so one budget raised
                    // in a document cannot read as eleven budgets the owner set. Where this
                    // reading decided nothing, they are the budgets this host last accepted,
                    // whatever they were.
                    if !budgets_decided {
                        line.stated("; the budgets this host last accepted")
                    } else if supplied_budgets.is_empty() {
                        line.stated("; every budget is the default")
                    } else {
                        line.stated("; configured here: ")
                            .terms(supplied_budgets.iter().copied(), ", ")
                    }
                },
            ),
            ceilings::report(
                "disable_policy",
                &disable_policy,
                policy_source,
                policy_origin,
                configuration::ValueEffect::Immediately,
                policy_line,
            ),
            ceilings::report(
                configuration::DESCRIPTION_PROCESS_MEMORY_KEY,
                &description.process_memory,
                process_memory_source,
                process_memory_origin,
                configuration::ValueEffect::Immediately,
                |bytes| Sentence::new().number(*bytes),
            ),
            ceilings::report(
                configuration::DESCRIPTION_RESERVE_KEY,
                &description.reserve,
                reserve_source,
                reserve_origin,
                configuration::ValueEffect::Immediately,
                |bytes| Sentence::new().number(*bytes),
            ),
            limit_row(
                configuration::LIMITS_CONTROL_FRAME_KEY,
                &owner_limits.control_frame_bytes,
            ),
            limit_row(
                configuration::LIMITS_INPUT_FRAME_KEY,
                &owner_limits.input_frame_bytes,
            ),
            limit_row(
                configuration::LIMITS_OUTSTANDING_MUTATIONS_KEY,
                &owner_limits.outstanding_mutations,
            ),
            limit_row(
                configuration::LIMITS_ATTACHMENTS_PER_HOST_KEY,
                &owner_limits.attachments_per_host,
            ),
            limit_row(
                configuration::LIMITS_SEND_QUEUE_KEY,
                &owner_limits.send_queue_bytes,
            ),
            kr_protocol::hostinfo::CeilingValue {
                key: "grant_rights".to_owned(),
                configured: kr_protocol::scalars::Nullable(
                    configured_rights.as_ref().map(rights_line),
                ),
                value: enforced_rights.ceiling.as_ref().map_or_else(
                    || Sentence::new().stated("every right the grant and the host policy allow"),
                    rights_line,
                ),
                source: rights_source,
                origin: kr_protocol::scalars::Nullable(rights_origin),
                effect: configuration::ValueEffect::Immediately,
                // What the ceiling in force removes, named right by right from the vocabulary, so
                // an owner reading the report sees what a device can no longer do here.
                narrowed_by: kr_protocol::scalars::Nullable(enforced_rights.ceiling.as_ref().map(
                    |ceiling| {
                        let removed = ceilings::removed_by(ceiling);
                        let line = if enforced_rights.from_document {
                            Sentence::new()
                        } else {
                            Sentence::new().stated(
                                "this host is still enforcing the ceiling it last accepted, \
                                 because this document did not decide it; ",
                            )
                        };
                        let line = if removed.is_empty() {
                            line.stated("this ceiling removes no right")
                        } else {
                            line.stated("this ceiling removes ")
                                .terms(removed.iter().map(|right| right.as_str()), ", ")
                                .stated(" from every grant on this host")
                        };
                        line.stated(
                            "; the grant and the host policy are intersected first, and a right \
                             named here that a grant does not carry adds nothing",
                        )
                    },
                )),
                refused: false,
            },
        ],
        secrets: resolver
            .loaded()
            .document
            .as_ref()
            .map(|document| document.secrets.clone())
            .unwrap_or_default(),
        stale_documents: resolver
            .stale_documents()
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        not_in_force: kr_protocol::scalars::Nullable(accepted.not_in_force.clone()),
        fence_outstanding: kr_protocol::scalars::Nullable(accepted.fence_outstanding()),
    }
}

/// The diagnostics this host's configuration contributes.
///
/// Five checks, each with the evidence `kr doctor --verbose` prints: where the document is and
/// what it turned out to be, whether this host put it into force, the precedence order and the
/// locations, the documented overrides and which of them are set, and the ceilings with what
/// narrowed them. A stale document beside the configuration is one line inside the first of them.
#[must_use]
pub fn checks(effective: &EffectiveConfiguration) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    let status = &effective.status;
    let mut detail = Sentence::new()
        .field("EffectiveConfiguration", "document", &effective.document)
        .stated(": ")
        .stated_value(&status.detail);
    for stale in &effective.stale_documents {
        detail = detail
            .stated("; ")
            .field("EffectiveConfiguration", "stale_documents", stale)
            .stated(" is a document this build no longer reads and is ignored");
    }
    let ignores_members = effective
        .values
        .iter()
        .any(|value| value.key == configuration::IGNORED_MEMBERS_KEY);
    let wrong =
        status.state.is_a_problem() || ignores_members || !effective.stale_documents.is_empty();
    checks.push(DoctorCheck::new(
        "configuration-document",
        "This host's configuration document",
        // A warning rather than a pass, so the default output prints the line. A stale document
        // the owner still believes is doing something is exactly what a person needs told, and
        // evidence only a `--verbose` run shows is evidence nobody reads.
        if wrong {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        detail,
        wrong.then_some(if status.state.is_a_problem() {
            "While this document cannot be used, descriptions are off, this host creates no new \
             session, and its network, voice, storage and proxy selections are closed from the \
             next start of the control daemon; every restriction this host already enforces stays \
             in force. The file is left exactly as it is: nothing here rewrites it. The line above \
             says how to put it right."
        } else if ignores_members {
            "Move to a release that reads this document's level; the settings in the members this \
             release does not know do not apply while it is older, and this release will not edit \
             the document. To edit it here, remove those members and lower `level` to the level \
             this release reads."
        } else {
            "That document has no effect. Remove it once you have moved anything you still want \
             into the configuration above."
        }),
    ));
    // Whether the values below are what this host is acting on. A report that described a
    // document nothing is enforcing would be worse than no report, so this says which it is.
    checks.push(DoctorCheck::new(
        "configuration-in-force",
        "This host is acting on the configuration it reports",
        // Three answers, because there are three states. The values do not describe what is
        // enforced: a failure. They do, and a worker has not yet acknowledged the fence one of
        // them raised: worth knowing, and not a failure, because everything admitted from now on
        // is under the new ceiling. Neither: a pass.
        if effective.not_in_force.is_present() {
            DoctorStatus::Failed
        } else if effective.fence_outstanding.is_present() {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        match effective
            .not_in_force
            .as_ref()
            .map(|problem| ("not_in_force", problem))
            .or_else(|| {
                effective
                    .fence_outstanding
                    .as_ref()
                    .map(|pending| ("fence_outstanding", pending))
            }) {
            Some((_, line)) => Sentence::new().stated_value(line),
            None => Sentence::new()
                .stated("revision ")
                .number(effective.revision.get())
                .stated(" is in force; every value below is the one this host acts on"),
        },
        if effective.not_in_force.is_present() {
            Some(
                "The values below are what this host is acting on, which can be less than the \
                 document asks for: the line above says what it asked for and did not get. Fix \
                 what the line above names and run this again.",
            )
        } else if effective.fence_outstanding.is_present() {
            Some(
                "A revocation is complete for a worker once it acknowledges the revision or is \
                 confirmed ended. Nothing here has to be repeated: this host asks again each time \
                 it reads its configuration.",
            )
        } else {
            None
        },
    ));
    let mut precedence = Sentence::new();
    for (index, rung) in effective.precedence.iter().enumerate() {
        if index > 0 {
            precedence = precedence.stated(", then ");
        }
        precedence = precedence.stated_value(rung);
    }
    for location in &effective.locations {
        precedence = precedence
            .stated("; ")
            .field("ReportedLocation", "what", &location.what)
            .stated(" ")
            .stated_value(&location.documented);
    }
    checks.push(DoctorCheck::new(
        "configuration-precedence",
        "Where each effective value comes from",
        DoctorStatus::Ok,
        precedence,
        None,
    ));
    let set: Vec<&str> = effective
        .overrides
        .iter()
        .filter(|entry| entry.set)
        .map(|entry| entry.variable.as_str())
        .collect();
    let ungoverned = configuration::ungoverned_here();
    let mut overrides = Sentence::new();
    for (index, entry) in effective.overrides.iter().enumerate() {
        if index > 0 {
            overrides = overrides.stated("; ");
        }
        overrides = overrides
            .field("OverrideReport", "variable", &entry.variable)
            .stated(" supplies ")
            .field("OverrideReport", "preference", &entry.preference)
            .stated(" as ")
            .stated(entry.position.describe());
    }
    overrides = overrides.stated("; set here: ");
    overrides = if set.is_empty() {
        overrides.stated("none")
    } else {
        overrides.terms(set.iter().copied(), ", ")
    };
    overrides = overrides
        .stated(
            ". No other inherited variable takes part in the precedence. This build also \
                 reads ",
        )
        .number(configuration::UNGOVERNED.len() as u64)
        .stated(" outside it: ");
    overrides = if ungoverned.is_empty() {
        overrides.stated("none of them is set here")
    } else {
        let mut line = overrides;
        for (index, entry) in ungoverned.iter().enumerate() {
            if index > 0 {
                line = line.stated("; ");
            }
            line = line
                .term(entry.variable)
                .stated(" selects ")
                .stated(entry.selects);
        }
        line
    };
    // The certificate store variables other programs read are named even when none is set,
    // because an owner whose authority is given only through one needs to hear where it goes.
    let stores = configuration::certificate_store_variables_here();
    overrides = overrides
        .stated(
            ". The managed-service, rendezvous, delivery, plugin repository and mail clients \
             verify a server against the platform's own store, and ",
        )
        .terms(configuration::CERTIFICATE_STORE_VARIABLES, " and ")
        .stated(
            " are not read: an authority given only through them is not trusted by those clients \
             until it is installed in the system store; set here: ",
        );
    overrides = if stores.is_empty() {
        overrides.stated("none")
    } else {
        overrides.terms(stores, ", ")
    };
    overrides = overrides.stated(
        ". The network endpoint verifies its relays and discovery servers against the public \
         anchors and network.relay_trust_anchors",
    );
    checks.push(DoctorCheck::new(
        "configuration-overrides",
        "Which environment variables participate",
        // What is read outside the precedence is the platform's naming of its locations and its
        // login, and the hosts file variable the endpoint's library reads for its lookups. No
        // proxy variable is read. Every provider origin this host uses is its configuration
        // document's, the certificates it trusts are the platform store's and, for the endpoint,
        // the public and document anchors, and its owner is recorded by pairing, so no inherited
        // variable here reaches authority, an origin or whom this host trusts.
        DoctorStatus::Ok,
        overrides,
        None,
    ));
    let refused: Vec<&str> = effective
        .ceilings
        .iter()
        .filter(|ceiling| ceiling.refused)
        .map(|ceiling| ceiling.key.as_str())
        .collect();
    let mut ceilings = Sentence::new();
    for (index, ceiling) in effective.ceilings.iter().enumerate() {
        if index > 0 {
            ceilings = ceilings.stated("; ");
        }
        ceilings = ceilings
            .field("CeilingValue", "key", &ceiling.key)
            .stated(" is ")
            .stated_value(&ceiling.value);
        if let Some(why) = ceiling.narrowed_by.as_ref() {
            ceilings = ceilings.stated(" (").stated_value(why).stated(")");
        }
    }
    checks.push(DoctorCheck::new(
        "configuration-ceilings",
        "Ceilings intersect; they are not defaults a flag can raise",
        if refused.is_empty() {
            DoctorStatus::Ok
        } else {
            DoctorStatus::Warning
        },
        ceilings,
        (!refused.is_empty()).then_some(
            "A configured ceiling was more permissive than what is in force and was refused. \
             Lower it, or ask for the explicit setting the limit names.",
        ),
    ));
    checks
}

/// What the running host's network and voice services are doing, read from the services
/// themselves rather than from a record of what they were asked to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Running {
    /// The endpoint this host is on the network with, when it is.
    pub network: Option<RunningNetwork>,
    /// Whether the voice service names a managed broker to paired devices.
    pub names_a_broker: bool,
    /// What this host reads of the login its proxy asks for.
    pub proxy: ProxyReading,
}

/// What the endpoint a running host built holds and selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunningNetwork {
    /// How many sockets it is bound to.
    pub sockets: usize,
    /// How many relays its relay map holds.
    pub relays: usize,
    /// How many discovery services it publishes to or resolves from: the Pkarr publisher and
    /// resolver, the DNS origin, local discovery and the Mainline DHT.
    pub discovery: usize,
}

impl RunningNetwork {
    /// Reads the facts of an endpoint this host built, bound to `sockets` sockets.
    #[must_use]
    pub fn of(endpoint: &kr_transport::config::EndpointConfig, sockets: usize) -> Self {
        let discovery = &endpoint.discovery;
        Self {
            sockets,
            relays: endpoint.relay_urls.len(),
            discovery: [
                discovery.pkarr_publisher_url.is_some(),
                discovery.pkarr_resolver_url.is_some(),
                discovery.dns_origin.is_some(),
                discovery.local_discovery,
                discovery.mainline_dht,
            ]
            .into_iter()
            .filter(|selected| *selected)
            .count(),
        }
    }
}

/// Whether this host is acting on the network and voice broker its configuration selects.
///
/// Both are read once, when the daemon starts, so what is in force is what the running services
/// were built with, and `running` is read from those services: whether the endpoint is up, how
/// many sockets it holds and how many relays and discovery services it was built with, and
/// whether the voice service names a managed broker. When the document now selects something
/// other than what this daemon started with, the check warns that the edit applies at the next
/// start, rather than leaving an owner to wonder why nothing changed.
///
/// `loaded` is the reading of the document the rest of the report was made from. A document this
/// host cannot use selects nothing and closes the outbound route, which is also what the daemon
/// started with if it could not use it then.
#[must_use]
pub fn network_check(
    started: &Started,
    loaded: &configuration::Loaded,
    running: Running,
) -> DoctorCheck {
    let mut detail = match running.network {
        Some(network) => Sentence::new()
            .stated("this host is on the network: its endpoint holds ")
            .number(network.sockets as u64)
            .stated(" sockets, with ")
            .number(network.relays as u64)
            .stated(" relays and ")
            .number(network.discovery as u64)
            .stated(" discovery services selected"),
        None => Sentence::new()
            .stated("this host is not on the network, and serves its local endpoint alone"),
    };
    detail = detail.stated(if running.names_a_broker {
        "; its voice service names a managed broker to paired devices"
    } else {
        "; its voice service names no managed broker"
    });
    // Compared with what the document says now.
    let moved = Started::of(loaded, &started.reading) != *started;
    let unusable_now = loaded.fails_closed();
    if started.unusable.is_some() {
        detail = detail.stated(
            "; this host started over a configuration document it could not use, so it sends \
             nothing through a proxy and nothing around one until it starts again over one it \
             can use",
        );
    }
    if started.route_closed.is_some() {
        detail = detail.stated(
            "; this host's route to its services is closed (see the check of the proxy), so it is \
             not on the network and serves its local endpoint alone",
        );
    }
    // Whether the document, as it stands now, makes the next start follow the platform's setting,
    // which only the check of the proxy can say the outcome of.
    let follows_now = loaded
        .document
        .as_ref()
        .is_some_and(|document| platform_proxy::follows(&document.network));
    if moved {
        detail = detail.stated(if unusable_now {
            "; the configuration document cannot be used now, so the next start closes the \
             network, the voice broker, storage and every route a proxy governs"
        } else if started.unusable.is_some() && follows_now {
            "; the configuration document can be used now, so what it selects is read again at \
             the next start; whether every route a proxy governs opens then depends on the proxy \
             setting it follows, which the configuration-proxy check says"
        } else if started.unusable.is_some() {
            "; the configuration document can be used now, so what it selects and every route a \
             proxy governs open at the next start"
        } else {
            "; the configuration document now selects a different network, voice broker, storage \
             service, authority feed, mailbox service or relay lease service from the one this \
             host started with, which applies at the next start"
        });
    }
    if moved && started.route_closed.is_some() && !unusable_now && !follows_now {
        detail = detail.stated(
            "; the configuration document now lets every route a proxy governs open at the next \
             start",
        );
    }
    let proxy = proxy_login::words(detail, started, running.proxy);
    DoctorCheck::new(
        "configuration-network",
        "This host started with the network and voice broker its configuration selects",
        if moved || proxy.warns {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        proxy.detail,
        proxy.remedy.or_else(|| {
            moved.then_some(if unusable_now {
                "Put the configuration document right before this host next starts; the check of \
                 that document says how."
            } else {
                "Restart this host to put what the document now selects into force."
            })
        }),
    )
}

/// The secure-store references this configuration names, as one line for a diagnostic.
///
/// Names only: the store and the item, never a value. There is no field in the schema a value
/// would fit in, so this cannot print one however it is called.
#[must_use]
pub fn secret_line(effective: &EffectiveConfiguration) -> Sentence {
    if effective.secrets.is_empty() {
        return Sentence::new().stated("no secure-store references are configured");
    }
    // A reference is three names a person wrote, and a name is where an owner who did not read
    // section 26 put the secret itself. What the line says is how many there are and how long each
    // one is; the store holds the names it was given and nothing here changes them.
    let mut line = Sentence::new()
        .number(effective.secrets.len() as u64)
        .stated(" secure-store references are configured: ");
    for (index, reference) in effective.secrets.iter().enumerate() {
        if index > 0 {
            line = line.stated("; ");
        }
        line = line
            .field("SecretReference", "name", &reference.name)
            .stated(" is ")
            .field("SecretReference", "item", &reference.item)
            .stated(" in ")
            .field("SecretReference", "store", &reference.store);
    }
    line
}

/// Returns this host's sleep policy as the configuration resolves it.
///
/// The one reader the power module and the diagnostics both use, so the setting and the report
/// about it can never disagree.
#[must_use]
#[cfg(any(test, feature = "testing"))]
pub fn sleep_inhibition(paths: &EnvironmentPaths) -> SleepInhibitionSetting {
    Resolver::open(paths).sleep_inhibition(None).value
}

/// Returns the session number a document puts in force, when it decides one.
///
/// A document this host can use decides it whether it names a number or leaves it to the product
/// default: both are things the document says, and an owner who removes a ceiling has removed it.
///
/// `None` is a document that decides nothing at all - one that is absent, and one this build
/// cannot read. Then the number the environment already admits against stays exactly as it is: a
/// restriction an owner accepted must not be lifted because a later build could not read the file
/// it was in.
///
/// One rule, used by the daemon's startup and by every acceptance after it, so a restart can
/// never put a different number in force from the one a running daemon would.
#[must_use]
pub fn session_limit_in_force(resolver: &Resolver, limits: HardLimits) -> Option<u64> {
    if resolver.status().state != configuration::DocumentState::Loaded {
        return None;
    }
    Some(ceilings::session_limit(&resolver.ceilings(), limits).value)
}

/// Returns the description budgets a reading of this host's configuration puts in force, or `None`
/// when it decides nothing.
///
/// The rule the session number follows ([`session_limit_in_force`]): a document this host loaded
/// decides them, whether it names them or leaves them to section 22's defaults, and one that is
/// absent, unreadable, of a version this build does not know or invalid decides nothing, so the
/// budgets already in force stay. One rule for the daemon's startup and every acceptance after it.
#[must_use]
pub fn description_budgets_in_force(
    resolver: &Resolver,
) -> Option<configuration::DescriptionBudgets> {
    if resolver.status().state != configuration::DocumentState::Loaded {
        return None;
    }
    Some(resolver.ceilings().description_budgets.unwrap_or_default())
}

/// Returns the limits a reading of this host's configuration puts in force, or `None` when it
/// decides nothing.
///
/// The rule the description budgets follow ([`description_budgets_in_force`]): a document this
/// host loaded decides them, whether it names them or leaves them to the compiled maxima, and one
/// that is absent, unreadable, of a version this build does not know or invalid decides nothing.
/// A limit the document holds outside its range is not decided either: `held`, the number last
/// accepted, stays in force for it, and the report says why.
#[must_use]
pub fn limits_in_force(resolver: &Resolver, held: AcceptedLimits) -> Option<AcceptedLimits> {
    if resolver.status().state != configuration::DocumentState::Loaded {
        return None;
    }
    Some(AcceptedLimits::decided(
        &ceilings::limits(&resolver.ceilings(), ceilings::HOST_WIDE_COUNT_BUILT),
        held,
    ))
}

#[cfg(test)]
mod tests;
