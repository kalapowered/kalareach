//! Owner confirmation: the host's half of section 10's sensitive-action ceremony.
//!
//! Six actions need a fresh owner confirmation bound to the exact action digest, destination keys
//! and rights, host, nonce and a short expiry. This module is where those confirmations are asked
//! for, listed, answered and spent, and three rules shape it:
//!
//! * **The host describes the action.** A caller names a subject; [`OwnerAuthority::request`]
//!   takes the challenge's action, digest, destination and rights from the host's own resolution of
//!   it, never from the caller.
//! * **An answer is not a spend.** [`OwnerAuthority::complete`] verifies a proof against an enrolled
//!   signer and records the answer; the sensitive effect spends it later through
//!   [`OwnerAuthority::spend`], once, and only a challenge whose members equal the effect's own
//!   expectation can be spent. No effect takes a confirmation reference, so nothing a caller names
//!   can point one action at another's approval.
//! * **Who may sign is the host's record.** The enrolled signers are the authorisation keys of the
//!   live paired devices whose grant holds `host.manage`. The one exception is the initial
//!   bootstrap: while this host has no owner, a local caller at an interactive terminal outside a
//!   KalaReach session may establish the first one, or establish the host's clock, with a proof
//!   signed by a key it presents. That key proves possession and nothing else, and once the first
//!   owner is committed the exception is over for good.
//!
//! What is not a confirmation, and is refused here: a proof carried by a session, plugin or
//! contact-tool channel; the operating-system credentials a local caller connected with; anything a
//! terminal printed; and a newly issued invitation, whose code or QR confirms nothing.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use kr_pairing::confirm::{
    ConfirmationExpectation, ConfirmationLedger, HostEnrolment, Verifier, request_confirmation,
    verify_confirmation,
};
use kr_pairing::host::{OwnerApproval, OwnerContext};
use kr_pairing::platform::PairingClock;
use kr_protocol::actor::ActorIngress;
use kr_protocol::confirmation::{
    CLOCK_PURPOSE, ConfirmationDisplay, ConfirmationSubject, HostClockEstablishResult,
    OwnerConfirmationCompleteParams, OwnerConfirmationCompleteResult,
    OwnerConfirmationPendingResult, OwnerConfirmationRequestResult, PendingConfirmation,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ActorId, BootEpoch, ConfirmationId, DeviceId};
use kr_protocol::pairing::{
    ConfirmationChannel, DevicePublicKeys, KeyPurpose, OwnerConfirmationProof,
    OwnerConfirmationRequest, SensitiveAction,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{AuthorisationKey, CanonicalSet, Digest256, EndpointKey, KeyId};
use kr_transport::clock::ContinuousInstant;

use super::devices::{CommitFn, DeviceDirectory, DeviceRecord};
use super::invitations::{
    AcceptanceRow, ActionSubject, Admission, InvitationRows, PairingAction, Standing,
    TerminalStanding, another_subject, claim_effect, consume, noted_as_a_copy,
};
use super::landing::{Landing, no_landing};
use super::lifetimes::GrantLifetimes;
use super::pairing::HostPairingClock;
use crate::error::{ControllerError, Result};
use crate::grants::policy::HeldBound;
use crate::sharing::ConfirmedAction;

/// Who is asking, as the host authenticated them.
#[derive(Clone, Debug)]
pub struct Caller {
    pub(super) setup_negotiated: bool,
    /// The host-issued principal.
    pub actor_id: ActorId,
    /// How the caller reached the host.
    pub ingress: ActorIngress,
    /// The caller's device record, for a paired device.
    pub device: Option<DeviceRecord>,
    /// Whether the request was decided while this boot's clock continuity is lost, which serves
    /// the owner's confirmation of the clock and no other
    /// ([`crate::grants::Permitted::confirms_the_clock_only`]).
    pub confirms_the_clock_only: bool,
    /// Whether the request was decided as an owner's device that no lease serves on an
    /// exclusively organisation-managed host, which serves the owner's confirmations of the clock
    /// and of ending exclusive management and no other
    /// ([`crate::grants::Permitted::confirms_recovery_only`]).
    pub confirms_recovery_only: bool,
    /// Asks whether the host's local owner has no live lease now, for a local caller the door
    /// decided as one that is served ([`Self::decided_now`]); none for any other caller.
    scope_now: Option<ScopeNow>,
    /// What the door that decided this caller handed its mutation to land with: the authority
    /// feed's ask, the footing made once at the door and the held bound of the local owner's lease
    /// ([`Landing`]). A caller no door landed has none, and the records of an owner's request and
    /// of its answer refuse it.
    landing: Option<Landing>,
}

/// What a reading of the host's local owner's lease finds: whether it has no live lease, and the
/// lease a mutation is held to when there is one.
#[derive(Debug)]
pub struct LocalScope {
    /// Whether the local owner has no live lease on an exclusively organisation-managed host.
    pub closed: bool,
    /// The bound of the lease that the mutation is held to, which a policy commit can end before
    /// the lease's own time. A host that is not exclusively managed, and a local owner with no live
    /// lease, hold none.
    pub held: Option<HeldBound>,
    /// When that lease ends on the continuous clock, as the door found it: a renewal that the bound
    /// publishes later does not lengthen what the mutation was admitted under.
    pub end: Option<ContinuousInstant>,
}

/// The owner's outstanding confirmations as the host lists them: the list the caller was decided
/// for, the list under the scope that no lease serves, and the bound of the lease the first was
/// decided under. Both lists are made by `listed` from the same entries, so that they differ by
/// the scope's filter alone.
#[derive(Debug)]
pub struct Listed {
    /// The list under the scope the caller was decided for.
    pub full: OwnerConfirmationPendingResult,
    /// The list under the scope that no lease serves: what a lease that ended before the list was
    /// written shows.
    pub closed: OwnerConfirmationPendingResult,
    /// The bound of the lease that `full` was decided under; none where no lease limits it.
    pub held: Option<HeldBound>,
}

/// The challenges `entries` holds, oldest first, that `scope` may be shown: the one function that
/// makes either list.
fn listed(entries: &[(u64, PendingConfirmation)], scope: Scope) -> OwnerConfirmationPendingResult {
    OwnerConfirmationPendingResult {
        pending: entries
            .iter()
            .filter(|(_, entry)| scope.may_confirm_display(&entry.display))
            .map(|(_, entry)| entry.clone())
            .collect(),
    }
}

/// Reads the host's local owner's lease at this moment.
#[derive(Clone)]
struct ScopeNow(std::sync::Arc<dyn Fn() -> LocalScope + Send + Sync>);

/// What a caller may be asked for, shown or answer: the two limits its request was decided under.
///
/// A scope is plain data, so deciding a subject again under another scope reads two flags and
/// allocates nothing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scope {
    clock_only: bool,
    recovery_only: bool,
}

impl Scope {
    /// This scope once the host's local owner has no live lease: the recovery set.
    pub(crate) const fn closed(self) -> Self {
        Self {
            recovery_only: true,
            ..self
        }
    }

    /// Whether the confirmation `subject` names may be asked for, shown or answered under this
    /// scope.
    pub(crate) const fn may_confirm(self, subject: &ConfirmationSubject) -> bool {
        match subject {
            ConfirmationSubject::EstablishClock => true,
            ConfirmationSubject::SetExclusiveManagement { exclusive: false } => !self.clock_only,
            _ => !self.clock_only && !self.recovery_only,
        }
    }

    /// Whether a challenge described as `display` may be shown or answered under this scope.
    pub(crate) const fn may_confirm_display(self, display: &ConfirmationDisplay) -> bool {
        match display {
            ConfirmationDisplay::EstablishClock => true,
            ConfirmationDisplay::ExclusiveManagement {
                exclusive: false, ..
            } => !self.clock_only,
            _ => !self.clock_only && !self.recovery_only,
        }
    }

    /// What a caller under this scope is told for a subject it may not confirm.
    pub(crate) fn refusal(self) -> ControllerError {
        if self.clock_only {
            crate::grants::continuity_lost()
        } else {
            ControllerError::PermissionDenied {
                detail: "a device that no membership lease serves confirms only the clock and \
                         the end of exclusive management"
                    .to_owned(),
            }
        }
    }
}

impl std::fmt::Debug for ScopeNow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ScopeNow")
    }
}

impl Caller {
    pub(crate) const fn with_setup(mut self, negotiated: bool) -> Self {
        self.setup_negotiated = negotiated;
        self
    }

    fn initiated_setup(&self, plan: &kr_protocol::confirmation::PluginSetupPlan) -> bool {
        self.ingress == ActorIngress::PairedDevice
            && self.actor_id == plan.actor_id
            && self.device.as_ref().is_some_and(|device| {
                device.device_id == plan.params.device_id
                    && device.grant.grant_id == plan.params.grant_id
                    && kr_protocol::confirmation::PluginSetupPlan::pairing_digest(&device.grant)
                        .ok()
                        == Some(plan.pairing_digest)
            })
    }

    /// Describes a local caller authenticated by its operating-system identity.
    #[must_use]
    pub const fn local(actor_id: ActorId) -> Self {
        Self {
            actor_id,
            ingress: ActorIngress::LocalIpc,
            device: None,
            setup_negotiated: false,
            confirms_the_clock_only: false,
            confirms_recovery_only: false,
            scope_now: None,
            landing: None,
        }
    }

    /// Describes a paired device on an authorised connection.
    #[must_use]
    pub fn device(record: DeviceRecord) -> Self {
        Self {
            actor_id: record.principal(),
            ingress: ActorIngress::PairedDevice,
            device: Some(record),
            setup_negotiated: false,
            confirms_the_clock_only: false,
            confirms_recovery_only: false,
            scope_now: None,
            landing: None,
        }
    }

    /// Marks a request decided while this boot's clock continuity is lost, which serves the
    /// owner's confirmation of the clock and no other.
    #[must_use]
    pub const fn confirming_the_clock_only(mut self, only: bool) -> Self {
        self.confirms_the_clock_only = only;
        self
    }

    /// Marks a request decided as an owner's device that no lease serves on an exclusively
    /// organisation-managed host, which serves the owner's confirmations of the clock and of
    /// ending exclusive management and no other.
    #[must_use]
    pub const fn confirming_recovery_only(mut self, only: bool) -> Self {
        self.confirms_recovery_only = only;
        self
    }

    /// Marks a local caller as one whose scope is read again where its request is recorded or
    /// answered: `scope_now` reads the host's local owner's lease at that moment
    /// ([`Self::decided_now`]).
    #[must_use]
    pub fn asking_again_where_it_stands(
        mut self,
        scope_now: impl Fn() -> LocalScope + Send + Sync + 'static,
    ) -> Self {
        self.scope_now = Some(ScopeNow(std::sync::Arc::new(scope_now)));
        self
    }

    /// This caller as the door decides it at this moment, with the lease that it was decided under.
    /// A local caller the door decided as one that is served is limited to the recovery set from
    /// the moment the host's local owner has no live lease on an exclusively organisation-managed
    /// host, which it can come to in the waits between the door's decision and the record of what
    /// the caller asked or answered. Any other caller is as it was decided, and holds no bound.
    ///
    /// The reading takes no lock: the host's standing is published whole, and the lease is the
    /// one the door found. A policy commit holds the policy's lock while it writes to the device
    /// directory, so this may be asked inside a transaction on it. The owner's request, answer
    /// and pending list ask it holding the challenges' lock, and take no other lock for it.
    #[must_use]
    pub fn decided_now(&self) -> Self {
        self.decided_holding().0
    }

    /// [`Self::decided_now`], and the bound of the local owner's lease that the decision was taken
    /// under, for a reply that is written under it later.
    #[must_use]
    pub(crate) fn decided_holding(&self) -> (Self, Option<HeldBound>) {
        let mut now = self.clone();
        let mut kept = None;
        if let Some(scope_now) = &self.scope_now
            && !self.confirms_recovery_only
        {
            let LocalScope { closed, held, end } = (scope_now.0)();
            now.confirms_recovery_only = closed;
            now.landing = now
                .landing
                .map(|landing| landing.holding(held.clone(), end));
            kept = held;
        }
        (now, kept)
    }

    /// What this caller is limited to.
    pub(crate) const fn scope(&self) -> Scope {
        Scope {
            clock_only: self.confirms_the_clock_only,
            recovery_only: self.confirms_recovery_only,
        }
    }

    /// What the door tells a caller that may not confirm the subject it asked for or answered.
    #[must_use]
    pub fn refusal_to_confirm(&self) -> ControllerError {
        self.scope().refusal()
    }

    /// Whether this caller may be asked for, shown or answer the confirmation `subject` names.
    ///
    /// A caller whose request was decided while the clock is unproven serves the confirmation of
    /// the clock alone; one that no lease serves on an exclusive host serves the clock's and that
    /// of ending exclusive management.
    #[must_use]
    pub fn may_confirm(&self, subject: &ConfirmationSubject) -> bool {
        self.scope().may_confirm(subject)
    }

    /// Whether this caller may be shown or answer a challenge that was described as `display`:
    /// [`Self::may_confirm`] for what the host described.
    #[must_use]
    pub fn may_confirm_display(&self, display: &ConfirmationDisplay) -> bool {
        self.scope().may_confirm_display(display)
    }

    /// This caller with the landing its door made, or none where the mutation carries no
    /// freshness.
    #[must_use]
    pub(crate) fn landed(mut self, landing: Option<Landing>) -> Self {
        self.landing = landing;
        self
    }

    /// The landing the door made for this caller.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a mutation that carries no freshness where the caller has none.
    pub(crate) fn landing(&self) -> Result<&Landing> {
        self.landing.as_ref().ok_or_else(no_landing)
    }

    /// The admission of the pairing methods that ask their standing inside their own writes, from
    /// this caller's landing; a caller with none is refused.
    pub(crate) fn admission(&self) -> Admission {
        self.landing.as_ref().map_or_else(
            || Arc::new(|| Err(no_landing())) as Admission,
            Landing::admission,
        )
    }

    /// This caller with a landing that stands for ever, for a case of the pairing records that
    /// runs no daemon.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn landed_for_ever(self) -> Self {
        self.landed(Some(Landing::standing_for_ever()))
    }

    /// Returns the owner context an invitation this caller issues is bound to.
    #[must_use]
    pub fn owner_context(&self) -> OwnerContext {
        OwnerContext {
            actor_id: self.actor_id.clone(),
            ingress: self.ingress,
        }
    }

    /// Returns true when this caller holds owner authority on this host now.
    ///
    /// A local caller is the host's own account. A paired device is an owner device while its
    /// record stands, its grant holds `host.manage`, and that grant is in force under the host
    /// time contract.
    ///
    /// # Errors
    ///
    /// Returns an error when the grant's lifetime cannot be read or recorded.
    pub fn is_owner(&self, lifetimes: &GrantLifetimes) -> Result<bool> {
        match (&self.device, self.ingress) {
            (None, ActorIngress::LocalIpc) => Ok(true),
            (Some(device), ActorIngress::PairedDevice) => Ok(device.is_paired()
                && device.grant.permits(ActionRight::HostManage)
                && lifetimes.in_force(device)?),
            _ => Ok(false),
        }
    }

    /// Whether this caller holds owner authority on this host at this moment, read as the
    /// lifetimes judge a grant without a connection ([`GrantLifetimes::in_force_now`]): for a
    /// record's transaction, which holds the pairing records' write lock and reads nothing that
    /// would write.
    #[must_use]
    pub(crate) fn is_owner_now(&self, lifetimes: &GrantLifetimes) -> bool {
        match (&self.device, self.ingress) {
            (None, ActorIngress::LocalIpc) => true,
            (Some(device), ActorIngress::PairedDevice) => {
                device.is_paired()
                    && device.grant.permits(ActionRight::HostManage)
                    && lifetimes.in_force_now(device.device_id, &device.grant)
            }
            _ => false,
        }
    }
}

/// An action the host has resolved from a caller's subject: exactly what a challenge will name.
#[derive(Clone, Debug)]
pub struct Resolved {
    /// The action.
    pub action: SensitiveAction,
    /// The digest of the exact effect.
    pub digest: Digest256,
    /// The keys the effect sends authority to, when it names a device.
    pub destination: Option<DevicePublicKeys>,
    /// The rights it grants.
    pub rights: CanonicalSet<ActionRight>,
    /// What an owner device shows the owner.
    pub display: ConfirmationDisplay,
    /// True when the initial bootstrap may confirm this: the establishment of the host's first
    /// owner and the establishment of the host's clock, which are the only things it may confirm.
    pub bootstrap: bool,
}

/// One outstanding challenge, as this host holds it beside the ledger.
#[derive(Clone, Debug)]
struct Entry {
    order: u64,
    request: OwnerConfirmationRequest,
    display: ConfirmationDisplay,
    bootstrap: bool,
    answer: Option<Answer>,
}

/// A verified answer, and the signer it was verified against.
#[derive(Clone, Debug)]
struct Answer {
    proof: OwnerConfirmationProof,
    signer: Verifier,
    /// The owner device whose record answered: the standing the answer is spent under is that
    /// record's, not any record that holds the same key. A bootstrap answer has none.
    signer_device: Option<DeviceId>,
}

/// The challenges this host has issued: kr-pairing's ledger, which consumes each once, and what
/// this host holds beside each one.
pub struct Challenges {
    ledger: ConfirmationLedger,
    entries: BTreeMap<[u8; 16], Entry>,
    issued: u64,
    setup_spends: BTreeMap<(ActorId, ActionId), u64>,
}

/// The host's owner-confirmation service.
pub struct OwnerAuthority {
    host_device_id: DeviceId,
    /// The endpoint every challenge names as the host's: the one the host's listener serves.
    /// Bound at start from the host's keys and rebound once by the network's registration
    /// ([`Self::rebind_endpoint`]).
    host_endpoint_id: Mutex<EndpointKey>,
    clock: HostPairingClock,
    rows: InvitationRows,
    state: Mutex<Challenges>,
    /// What the host tells this service of its exclusive organisation management, so the terminal
    /// can confirm its end when nothing else can. Absent until the host binds it.
    recovery: Option<Recovery>,
    /// Where this host's own tests stop the establishment of the clock: after it has chosen the
    /// confirmation it spends and before it takes the clock, and inside its commit.
    #[cfg(test)]
    pub(crate) pauses: EstablishPauses,
    /// Where this host's own tests stop a request for an owner confirmation after every lookup of
    /// its action and before it takes the challenges' lock, so that a copy of the action can be
    /// recorded in that wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_the_challenges: crate::service::ThreadPause,
}

/// What decides whether the controlling terminal can confirm the end of exclusive management.
struct Recovery {
    /// The environment the host serves, which a device's grant has to reach to recover it.
    environment_id: kr_protocol::ids::EnvironmentId,
    /// Whether the host is exclusively organisation-managed now.
    exclusive: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    /// The rights ceiling this host's configuration has in force, which narrows what a device's
    /// grant can do.
    ceiling: RightsCeiling,
}

/// The rights ceiling a host's configuration has in force, shared with the daemon that replaces it.
pub type RightsCeiling = std::sync::Arc<
    Mutex<Option<kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>>>,
>;

/// A point this host's own tests stop a blocking step at: the step says it has arrived and waits
/// there until the test lets it go. Armed once, it fires once.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct SyncPause(
    Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
);

#[cfg(test)]
impl SyncPause {
    /// Arms the pause. Returns the end that says the step has arrived, and the end that lets it
    /// go.
    pub(crate) fn arm(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (go, going) = tokio::sync::oneshot::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, going));
        (arrival, go)
    }

    /// Waits here, blocking this thread, when the pause is armed.
    pub(crate) fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.blocking_recv();
        }
    }
}

/// The places the establishment of the clock can be stopped at in a test, and the count of those
/// that have reached the challenges.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct EstablishPauses {
    /// How many establishments are about to take the challenges, which a test reads to know that
    /// its copies of one action are waiting for them.
    pub(crate) entered: std::sync::atomic::AtomicUsize,
    /// After the confirmation is chosen, before the clock is taken.
    pub(crate) before_the_transaction: SyncPause,
    /// Where the effect has been handed to its commit's guard, before the guard takes the
    /// registration's hold, and before the clock trust state and the directory's connection are
    /// taken.
    pub(crate) before_the_registration_hold: SyncPause,
    /// Inside the commit's guard, after every row is written and checked, before the commit.
    pub(crate) inside_the_commit: SyncPause,
}

impl std::fmt::Debug for OwnerAuthority {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerAuthority")
            .field("host", &self.host_device_id)
            .finish_non_exhaustive()
    }
}

/// A confirmation that matched an effect's expectation, ready to be consumed by it.
#[derive(Debug)]
pub struct Spendable {
    request: OwnerConfirmationRequest,
    proof: OwnerConfirmationProof,
    signer: Verifier,
    enrolment: HostEnrolment,
}

impl Spendable {
    /// Returns the approval kr-pairing consumes, bound to `owner`.
    #[must_use]
    pub const fn approval<'a>(&'a self, owner: &'a OwnerContext) -> OwnerApproval<'a> {
        OwnerApproval {
            owner,
            signer: &self.signer,
            enrolment: self.enrolment,
            request: &self.request,
            proof: &self.proof,
        }
    }

    /// Returns the proof, which the acceptance record names.
    #[must_use]
    pub const fn proof(&self) -> &OwnerConfirmationProof {
        &self.proof
    }

    /// Returns the challenge the proof answers.
    #[must_use]
    pub const fn request(&self) -> &OwnerConfirmationRequest {
        &self.request
    }
}

impl OwnerAuthority {
    /// Moves the monotonic clock the challenges' deadlines are decided on by `by`.
    #[cfg(any(test, feature = "testing"))]
    pub fn pass(&self, by: std::time::Duration) {
        self.clock.pass(by);
    }

    /// Arms the pause the next request for an owner confirmation stops at after every lookup of its
    /// action, before it takes the challenges' lock. Returns the end that says it has arrived, and
    /// the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub(crate) fn pause_before_the_challenges(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        self.before_the_challenges.arm()
    }

    /// Builds the service for one host.
    #[must_use]
    pub fn new(
        host_device_id: DeviceId,
        host_endpoint_id: EndpointKey,
        clock: HostPairingClock,
        rows: InvitationRows,
    ) -> Self {
        Self {
            host_device_id,
            host_endpoint_id: Mutex::new(host_endpoint_id),
            clock,
            rows,
            state: Mutex::new(Challenges {
                ledger: ConfirmationLedger::new(),
                entries: BTreeMap::new(),
                issued: 0,
                setup_spends: BTreeMap::new(),
            }),
            recovery: None,
            #[cfg(test)]
            pauses: EstablishPauses::default(),
            #[cfg(feature = "testing")]
            before_the_challenges: crate::service::ThreadPause::default(),
        }
    }

    /// Binds what decides the recovery of an exclusive host: the environment it serves, whether
    /// the host is exclusively organisation-managed now, and the rights ceiling its configuration
    /// has in force.
    ///
    /// `exclusive` reads the policy under its lock, so [`Self::recovery_open`] and everything that
    /// asks it must never run with the policy lock held.
    #[must_use]
    pub fn with_recovery(
        mut self,
        environment_id: kr_protocol::ids::EnvironmentId,
        exclusive: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
        ceiling: RightsCeiling,
    ) -> Self {
        self.recovery = Some(Recovery {
            environment_id,
            exclusive,
            ceiling,
        });
        self
    }

    /// Whether the host is exclusively organisation-managed, has an owner, and has no device left
    /// that can confirm for it: the state in which the interactive controlling terminal confirms
    /// the end of exclusive management and nothing else.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the owner or the device records cannot be read.
    pub fn recovery_open(&self) -> Result<bool> {
        let Some(recovery) = &self.recovery else {
            return Ok(false);
        };
        Ok(self.enrolment()? == HostEnrolment::Enrolled
            && (recovery.exclusive)()
            && !self.an_owner_device_can_recover(recovery.environment_id)?)
    }

    /// The rights ceiling in force now, when this authority is bound to a host's configuration.
    fn ceiling_in_force(
        &self,
    ) -> Option<kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>> {
        self.recovery.as_ref().and_then(|recovery| {
            recovery
                .ceiling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
    }

    /// What the terminal can confirm for the challenge `entry` holds, now.
    ///
    /// Before the host has an owner it confirms what the first-owner bootstrap does. Afterwards it
    /// confirms one challenge only: the end of exclusive management, which was asked for in the
    /// state [`Self::recovery_open`] describes, and only while that state holds.
    fn standing_of(&self, entry: &Entry) -> Result<HostEnrolment> {
        Ok(match self.enrolment()? {
            HostEnrolment::InitialBootstrap => HostEnrolment::InitialBootstrap,
            _ if entry.bootstrap
                && matches!(
                    entry.display,
                    ConfirmationDisplay::ExclusiveManagement {
                        exclusive: false,
                        ..
                    }
                )
                && self.recovery_open()? =>
            {
                HostEnrolment::Recovery
            }
            _ => HostEnrolment::Enrolled,
        })
    }

    /// What the terminal is accepted under for spending a proof, as the consuming transaction
    /// checks it.
    fn terminal_standing(&self, enrolment: HostEnrolment) -> TerminalStanding {
        match (enrolment, &self.recovery) {
            (HostEnrolment::Recovery, Some(recovery)) => TerminalStanding::Recovery {
                environment_id: recovery.environment_id,
                ceiling: self.ceiling_in_force(),
            },
            _ => TerminalStanding::Bootstrap,
        }
    }

    /// Moves the pairing clock's wall reading on by `by`, for a test of an expiry decided on it.
    #[cfg(feature = "testing")]
    pub fn pass_the_wall(&self, by: std::time::Duration) {
        self.clock.pass_the_wall(by);
    }

    /// Returns whether this host has an owner yet.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the owner record cannot be read.
    pub fn enrolment(&self) -> Result<HostEnrolment> {
        Ok(match self.rows.host_owner()? {
            Some(_) => HostEnrolment::Enrolled,
            None => HostEnrolment::InitialBootstrap,
        })
    }

    /// Whether a paired device can confirm for this host when its organisation's lease serves
    /// nothing: one whose grant carries host management, never expires, requires no organisation
    /// and reaches `environment_id`, under the rights ceiling this host has in force.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the device records cannot be read.
    pub fn an_owner_device_can_recover(
        &self,
        environment_id: kr_protocol::ids::EnvironmentId,
    ) -> Result<bool> {
        let ceiling = self.ceiling_in_force();
        Ok(self.devices().devices()?.iter().any(|device| {
            device.is_paired()
                && crate::grants::can_recover(
                    &ceiling.as_ref().map_or_else(
                        || device.grant.clone(),
                        |ceiling| crate::config::ceilings::narrowed_by(&device.grant, ceiling),
                    ),
                    environment_id,
                )
        }))
    }

    /// Returns the endpoint a challenge names as the host's: the one the host's own identity
    /// serves, which a proof of this host's key names too.
    pub(crate) fn endpoint(&self) -> EndpointKey {
        *self
            .host_endpoint_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Binds the endpoint a challenge names to the one the network's listener serves.
    ///
    /// The authority is built at start from the host's keys, before the network is registered, and
    /// the listener's identity is loaded from the network's own key store, which can differ from
    /// it on a host with a recorded file fallback. Registration calls this once, before the
    /// listener accepts anything; a production daemon registers inside its start, before any
    /// client is served, so no challenge has named the earlier endpoint.
    ///
    /// # Errors
    ///
    /// Returns an error while any challenge is outstanding: one issued for the earlier endpoint
    /// would name a host that no device pinned.
    pub fn rebind_endpoint(&self, endpoint: EndpointKey) -> Result<()> {
        let mut state = self.state();
        self.sweep(&mut state);
        if !state.entries.is_empty() {
            return Err(ControllerError::NotConfigured(
                "this host's owner confirmations name the endpoint it started with, and some are \
                 outstanding"
                    .to_owned(),
            ));
        }
        *self
            .host_endpoint_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = endpoint;
        Ok(())
    }

    /// Returns the expectation an effect of `action` over `digest` builds, for this host.
    #[must_use]
    pub fn expectation<'a>(
        &self,
        action: SensitiveAction,
        digest: Digest256,
        destination: Option<&'a DevicePublicKeys>,
        rights: &'a CanonicalSet<ActionRight>,
    ) -> ConfirmationExpectation<'a> {
        ConfirmationExpectation {
            action,
            action_digest: digest,
            host_device_id: self.host_device_id,
            host_endpoint_id: self.endpoint(),
            destination_keys: destination,
            destination_rights: rights,
        }
    }

    /// Checks that a confirmation this host spent still covers the effect it is about to commit:
    /// that it is about `action_digest` on this host, in this boot, and inside the challenge's own
    /// deadline.
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` naming `subject` when it does not.
    pub fn covers(
        &self,
        confirmed: &ConfirmedAction,
        action_digest: Digest256,
        subject: &str,
    ) -> Result<()> {
        confirmed.covers(action_digest, self.host_device_id, &self.clock, subject)
    }

    /// Refuses a caller that is not this host's owner, which is whom owner confirmations are
    /// asked for.
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for a caller without owner authority, and an error when the
    /// owner records cannot be read.
    pub fn require_owner(&self, caller: &Caller) -> Result<()> {
        if caller.is_owner(self.rows.lifetimes())? {
            Ok(())
        } else {
            Err(ControllerError::PermissionDenied {
                detail: "only this host's owner asks for an owner confirmation".to_owned(),
            })
        }
    }

    /// Issues the challenge for one resolved action.
    ///
    /// `action` is the caller's action and the digest of its whole mutation. The challenge an
    /// action asked for is recorded with the action before it is issued, so a retry of that
    /// mutation gets the same challenge, outstanding or not and across a restart, and the same
    /// identifier with another payload is `ID_CONFLICT`, whichever pairing method it was spent on.
    /// The caller's landing is asked in the record's own transaction, with nothing allocated or
    /// awaited between its question and the write
    /// ([`InvitationRows::record_requested`](super::invitations::InvitationRows::record_requested)).
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for a caller without owner authority, `ID_CONFLICT` for a
    /// reused action, the refusal of the caller's landing (that of a caller no door landed, of
    /// the feed and of the footing), and an error when the random generator or the records are
    /// unavailable.
    ///
    /// `copied` is set when the answer is the one an earlier submission of the action recorded.
    pub fn request(
        &self,
        caller: &Caller,
        resolved: Resolved,
        action: (ActionId, Digest256),
        copied: &AtomicBool,
    ) -> Result<OwnerConfirmationRequestResult> {
        self.require_owner(caller)?;
        // Whether the terminal can confirm this one: before the host has an owner, or when it asks
        // to end exclusive management on a host that no device can confirm for.
        let initial_bootstrap = self.enrolment()? == HostEnrolment::InitialBootstrap
            || (resolved.bootstrap
                && matches!(
                    resolved.display,
                    ConfirmationDisplay::ExclusiveManagement {
                        exclusive: false,
                        ..
                    }
                )
                && self.recovery_open()?);
        #[cfg(feature = "testing")]
        self.before_the_challenges.wait();
        let mut state = self.state();
        // Asked under the lock every challenge is issued under, so two copies of one request meet
        // here and the second is given the challenge the first recorded. The copy is answered from
        // the guard this holds: the lock is not taken again.
        if let Some(requested) = self.requested_in(&mut state, caller, action) {
            return noted_as_a_copy(requested, copied);
        }
        self.sweep(&mut state);
        let request = request_confirmation(
            &self.clock,
            resolved.action,
            resolved.digest,
            resolved.destination,
            resolved.rights.iter().copied().collect(),
            self.host_device_id,
            self.endpoint(),
        )
        .map_err(refusal)?;
        // The caller's scope as the door decides it now, with the lease it was decided under: the
        // lease the door found can end in the waits before this, and the refusal is the door's own.
        // The read takes no lock.
        let now = caller.decided_now();
        if !now.may_confirm_display(&resolved.display) {
            return Err(now.refusal_to_confirm());
        }
        // A pending list hides other devices. Unanswered and answered challenges
        // both reserve the same prior state until consumption or expiry.
        if let ConfirmationDisplay::PluginSetup(next) = &resolved.display {
            // A frame sent just before challenge expiry can still arrive under its
            // original window. Restart retires all windows with this ledger.
            let now_ms = self.clock.monotonic_ms();
            state.setup_spends.retain(|_, until| now_ms < *until);
            if state.setup_spends.len() >= 4096
                || state
                    .setup_spends
                    .contains_key(&(next.actor_id.clone(), next.params.action_id))
                || state.entries.values().any(|entry| {
                    matches!(&entry.display,
                        ConfirmationDisplay::PluginSetup(old)
                            if old.params.environment_id == next.params.environment_id
                                && old.params.plugin_id == next.params.plugin_id)
                })
            {
                return Err(confirmation_required("setup is unavailable at present"));
            }
        }
        // The standing is asked inside the transaction that records the request, after every wait
        // before it; nothing is issued unless that record is written.
        let recorded = self.rows.record_requested(
            &PairingAction {
                actor: caller.actor_id.clone(),
                action_id: action.0,
                digest: action.1,
                subject: ActionSubject::Requested(Box::new(request.clone())),
            },
            &now,
            &resolved.display,
        )?;
        if let Some(request) = recorded {
            copied.store(true, Ordering::Release);
            return Ok(OwnerConfirmationRequestResult {
                request,
                initial_bootstrap,
            });
        }
        self.issue(&mut state, &request, resolved.display, resolved.bootstrap);
        Ok(OwnerConfirmationRequestResult {
            request,
            initial_bootstrap,
        })
    }

    /// Puts a challenge in the ledger and beside it what an owner is shown.
    fn issue(
        &self,
        state: &mut Challenges,
        request: &OwnerConfirmationRequest,
        display: ConfirmationDisplay,
        bootstrap: bool,
    ) {
        state.ledger.issue(request, &self.clock);
        if let ConfirmationDisplay::PluginSetup(plan) = &display {
            let until =
                state
                    .ledger
                    .deadline(request.confirmation_id)
                    .map_or(u64::MAX, |(_, deadline)| {
                        deadline.saturating_add(kr_protocol::limits::MAX_ACTION_WINDOW.get())
                    });
            state
                .setup_spends
                .insert((plan.actor_id.clone(), plan.params.action_id), until);
        }
        state.issued += 1;
        let order = state.issued;
        state.entries.insert(
            *request.confirmation_id.get().as_bytes(),
            Entry {
                order,
                request: request.clone(),
                display,
                bootstrap,
                answer: None,
            },
        );
    }

    /// Issues the challenge for an effect whose caller presents the owner's proof itself: the
    /// project service's decisions about repository locations.
    ///
    /// The challenge is this host's like every other: in the same ledger, with the same lifetime,
    /// and listed by `owner.confirmation.pending` with what it approves, so an owner device reads
    /// exactly what it is asked to sign. The service keeps its own action identity, so no pairing
    /// action is recorded for it. A host with no owner device refuses it, because nothing on the
    /// host could answer it: the terminal bootstrap establishes the first owner and the host's
    /// clock, and confirms nothing else.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` for a host with no owner device, and an error when the random
    /// generator or the records are unavailable.
    pub fn challenge(&self, resolved: Resolved) -> Result<OwnerConfirmationRequest> {
        if matches!(resolved.display, ConfirmationDisplay::PluginSetup(_)) {
            return Err(confirmation_required("setup requires a paired request"));
        }
        if self.owner_devices()?.is_empty() {
            return Err(ControllerError::NotConfigured(
                "this host has no owner device to confirm this; pair one first".to_owned(),
            ));
        }
        let request = request_confirmation(
            &self.clock,
            resolved.action,
            resolved.digest,
            resolved.destination,
            resolved.rights.iter().copied().collect(),
            self.host_device_id,
            self.endpoint(),
        )
        .map_err(refusal)?;
        let mut state = self.state();
        self.sweep(&mut state);
        self.issue(&mut state, &request, resolved.display, false);
        Ok(request)
    }

    /// Returns whether the ledger still holds exactly this challenge, inside its deadline.
    ///
    /// The deadline is the ledger's own, on the machine's continuous clock and bound to this boot,
    /// so a wall clock moved back does not keep a challenge alive.
    #[must_use]
    pub fn outstanding(&self, request: &OwnerConfirmationRequest) -> bool {
        let mut state = self.state();
        self.sweep(&mut state);
        state.ledger.outstanding(request.confirmation_id) == Some(request)
    }

    /// Verifies a proof a caller presents for an effect: an answer to an outstanding challenge
    /// that equals `expectation`, signed by a live owner device of this host after its own
    /// ceremony. Nothing is spent.
    ///
    /// A challenge an owner device already answered through `owner.confirmation.complete` is
    /// answered: the proof on record is the only one that spends it, so what the acceptance record
    /// says was verified is what is consumed.
    ///
    /// The signers are the ones every other confirmation on this host is verified against: the
    /// authorisation keys of the live paired devices whose grant holds `host.manage` and is in
    /// force. A key the caller presents is never one, and neither is the terminal bootstrap.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` for a challenge that is not this one or not
    /// outstanding, another channel than an owner device's, or a signer that is not an owner
    /// device, and `PAIRING_AUTH_FAILED` when the signature fails.
    pub fn verify_presented(
        &self,
        expectation: &ConfirmationExpectation<'_>,
        proof: &OwnerConfirmationProof,
    ) -> Result<()> {
        expectation.require(&proof.request).map_err(refusal)?;
        if !matches!(
            proof.channel,
            ConfirmationChannel::OwnerDevicePresence | ConfirmationChannel::PairedOwnerDevice
        ) {
            return Err(confirmation_required(
                "this is confirmed by an owner device's own ceremony and nothing else",
            ));
        }
        let signer = self.owner_device_key(proof.signer_key_id)?;
        let mut state = self.state();
        self.sweep(&mut state);
        if state.ledger.outstanding(proof.request.confirmation_id) != Some(&proof.request) {
            return Err(confirmation_required(
                "that challenge is not outstanding on this host",
            ));
        }
        answered_otherwise(&state, proof)?;
        verify_confirmation(
            &self.clock,
            &proof.request,
            proof,
            &Verifier::Key(signer),
            HostEnrolment::Enrolled,
        )
        .map_err(refusal)
    }

    /// Spends a presented proof for `effect`, once, immediately before the effect, and returns the
    /// evidence of it.
    ///
    /// Authority can change between the verification and the spend, so the signer is looked up
    /// among the owner devices again, the proof verified again and the challenge consumed; the
    /// consumption is then written to the acceptance record, whose transaction reads the signer's
    /// authority once more. A crash between the two wastes the confirmation and never leaves an
    /// effect without its record. The evidence carries the challenge's own boot and deadline, for
    /// an effect that asks again at its commit whether the confirmation still covers it.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` when the proof no longer answers an outstanding
    /// challenge equal to `expectation` or its signer is no longer an owner device, and a registry
    /// error when the consumption cannot be recorded.
    pub fn spend_presented(
        &self,
        expectation: &ConfirmationExpectation<'_>,
        proof: &OwnerConfirmationProof,
        effect: &str,
    ) -> Result<ConfirmedAction> {
        if !matches!(
            proof.channel,
            ConfirmationChannel::OwnerDevicePresence | ConfirmationChannel::PairedOwnerDevice
        ) {
            return Err(confirmation_required(
                "this is confirmed by an owner device's own ceremony and nothing else",
            ));
        }
        let signer = self.owner_device_key(proof.signer_key_id)?;
        let mut state = self.state();
        answered_otherwise(&state, proof)?;
        let confirmed = ConfirmedAction::verify(
            expectation,
            &mut state.ledger,
            &self.clock,
            &proof.request,
            proof,
            &Verifier::Key(signer),
            HostEnrolment::Enrolled,
        )
        .map_err(|error| confirmation_required(&error.to_string()))?;
        state
            .entries
            .remove(proof.request.confirmation_id.get().as_bytes());
        drop(state);
        self.rows.record_consumed(proof, effect, kr_ipc::now_ms())?;
        Ok(confirmed)
    }

    /// Spends, once, the oldest answered challenge that equals `expectation` and was shown to the
    /// owner device as `shows` accepts, and returns the evidence of it, for an effect whose caller
    /// presents no proof of its own.
    ///
    /// An effect that is spent from a recorded answer takes only a challenge the host described
    /// from the request itself: a challenge a caller described has the same action and digest
    /// and was shown to the owner as the caller's own words, so `shows` is what keeps one from
    /// standing in for the other.
    ///
    /// What an owner device recorded through `owner.confirmation.complete` is verified again here
    /// against the owner devices of this host as they stand now, the challenge is consumed, and
    /// the consumption is written to the acceptance record before the effect is performed, so a
    /// crash between the two wastes the confirmation and never leaves an effect without its
    /// record. The evidence carries the challenge's own boot and deadline, for an effect that asks
    /// again at its commit whether the confirmation still covers it.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` when no answered challenge equals `expectation`, or
    /// the one that did was answered under authority this host no longer holds, and a registry
    /// error when the consumption cannot be recorded.
    pub fn spend_answered(
        &self,
        expectation: &ConfirmationExpectation<'_>,
        shows: &dyn Fn(&ConfirmationDisplay) -> bool,
        effect: &str,
    ) -> Result<ConfirmedAction> {
        let (spendable, mut state) = self.spend(expectation, shows)?;
        let confirmed = ConfirmedAction::verify(
            expectation,
            &mut state.ledger,
            &self.clock,
            &spendable.request,
            &spendable.proof,
            &spendable.signer,
            spendable.enrolment,
        )
        .map_err(|error| confirmation_required(&error.to_string()))?;
        state
            .entries
            .remove(spendable.request.confirmation_id.get().as_bytes());
        drop(state);
        self.rows.record_consumed_under(
            spendable.proof(),
            effect,
            kr_ipc::now_ms(),
            self.terminal_standing(spendable.enrolment),
        )?;
        Ok(confirmed)
    }

    /// Returns the authorisation key of the live owner device whose key `signer` identifies.
    fn owner_device_key(&self, signer: KeyId) -> Result<AuthorisationKey> {
        self.owner_devices()?
            .into_iter()
            .find(|device| key_id(&device.authorisation) == signer)
            .map(|device| device.authorisation)
            .ok_or_else(|| confirmation_required("the signer is not an owner device of this host"))
    }

    /// Returns the answer an action that already asked for a challenge is owed, when it did.
    ///
    /// # Errors
    ///
    /// The inner result is `ID_CONFLICT` when the identifier was used with another payload, for
    /// this method or any other pairing method, and a registry error when the record cannot be
    /// read.
    #[must_use]
    pub fn requested(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
    ) -> Option<Result<OwnerConfirmationRequestResult>> {
        self.requested_answering(caller, action, |request| self.answer_requested(request))
    }

    /// [`Self::requested`] for a caller that holds the challenges' lock, which `state` is: the
    /// answer is given from that guard, and the lock is not taken again.
    fn requested_in(
        &self,
        state: &mut Challenges,
        caller: &Caller,
        action: (ActionId, Digest256),
    ) -> Option<Result<OwnerConfirmationRequestResult>> {
        self.requested_answering(caller, action, |request| {
            self.answer_requested_in(state, request)
        })
    }

    /// The challenge an action recorded, given to `answer`, and the refusal an action recorded for
    /// another payload or another subject is owed.
    fn requested_answering(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
        answer: impl FnOnce(OwnerConfirmationRequest) -> Result<OwnerConfirmationRequestResult>,
    ) -> Option<Result<OwnerConfirmationRequestResult>> {
        let subject = match self.rows.answered(&caller.actor_id, action.0, action.1)? {
            Ok(subject) => subject,
            Err(error) => return Some(Err(error)),
        };
        Some(match subject {
            ActionSubject::Requested(request) => answer(*request),
            _ => Err(another_subject()),
        })
    }

    /// Returns what an action that asked for `request` is answered with.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the owner record cannot be read.
    pub fn answer_requested(
        &self,
        request: OwnerConfirmationRequest,
    ) -> Result<OwnerConfirmationRequestResult> {
        let mut state = self.state();
        self.answer_requested_in(&mut state, request)
    }

    /// [`Self::answer_requested`] for a caller that holds the challenges' lock, which `state` is.
    fn answer_requested_in(
        &self,
        state: &mut Challenges,
        request: OwnerConfirmationRequest,
    ) -> Result<OwnerConfirmationRequestResult> {
        let mut initial_bootstrap = self.enrolment()? == HostEnrolment::InitialBootstrap;
        if !initial_bootstrap {
            self.sweep(state);
            if let Some(entry) = state
                .entries
                .get(request.confirmation_id.get().as_bytes())
                .cloned()
            {
                initial_bootstrap = self.standing_of(&entry)?.terminal_confirms();
            }
        }
        Ok(OwnerConfirmationRequestResult {
            request,
            initial_bootstrap,
        })
    }

    /// Returns the answer an action that already completed a confirmation is owed, when it did.
    ///
    /// The action's record says which confirmation, and the acceptance record says what was
    /// accepted, so this holds after the challenge was spent and across a restart. It is given for
    /// the same action and payload and nothing else: the same proof under another action is a
    /// completion of its own, checked as one.
    ///
    /// # Errors
    ///
    /// The inner result is `ID_CONFLICT` when the identifier was used with another payload, for
    /// this method or any other pairing method, and a registry error when a record cannot be read.
    #[must_use]
    pub fn completed(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
    ) -> Option<Result<OwnerConfirmationCompleteResult>> {
        let subject = match self.rows.answered(&caller.actor_id, action.0, action.1)? {
            Ok(subject) => subject,
            Err(error) => return Some(Err(error)),
        };
        Some(match subject {
            ActionSubject::Completed(confirmation_id) => self.answer_completed(confirmation_id),
            _ => Err(another_subject()),
        })
    }

    /// Returns what an action that completed `confirmation_id` is answered with, from the
    /// acceptance record.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the acceptance record cannot be read or has no row for it.
    pub fn answer_completed(
        &self,
        confirmation_id: ConfirmationId,
    ) -> Result<OwnerConfirmationCompleteResult> {
        let acceptance = self.rows.acceptance(confirmation_id)?.ok_or_else(|| {
            ControllerError::registry("a completed confirmation has no acceptance record")
        })?;
        Ok(OwnerConfirmationCompleteResult {
            confirmation_id,
            channel: acceptance.proof.channel,
            answered_at_ms: acceptance.answered_at_ms,
        })
    }

    /// Lists the challenges an owner can still answer, oldest first, as two lists made from the
    /// same entries before anything is asked of the lease again: the one the caller is decided
    /// for now, and the one under the scope that no lease serves. The writer of the reply chooses
    /// between them with the footing's question alone ([`Listed`]).
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for a caller without owner authority.
    pub fn pending(&self, caller: &Caller) -> Result<Listed> {
        self.pending_for(caller, false)
    }

    pub(crate) fn pending_for(&self, caller: &Caller, setup: bool) -> Result<Listed> {
        if !caller.is_owner(self.rows.lifetimes())? {
            return Err(ControllerError::PermissionDenied {
                detail: "only this host's owner reads its outstanding confirmations".to_owned(),
            });
        }
        let mut state = self.state();
        self.sweep(&mut state);
        // The scope the door decides now: a lease that ended while the lock was waited for limits
        // what is shown.
        let (caller, held) = caller.decided_holding();
        let mut entries: Vec<(u64, PendingConfirmation)> = state
            .entries
            .values()
            .filter(|entry| match &entry.display {
                ConfirmationDisplay::PluginSetup(plan) => {
                    setup && caller.setup_negotiated && caller.initiated_setup(plan)
                }
                _ => true,
            })
            .map(|entry| {
                (
                    entry.order,
                    PendingConfirmation {
                        request: entry.request.clone(),
                        display: entry.display.clone(),
                        answered: entry.answer.is_some(),
                    },
                )
            })
            .collect();
        drop(state);
        entries.sort_by_key(|(order, _)| *order);
        let scope = caller.scope();
        Ok(Listed {
            full: listed(&entries, scope),
            closed: listed(&entries, scope.closed()),
            held,
        })
    }

    /// Verifies a proof for an outstanding challenge and records the answer, with the action that
    /// completed it.
    ///
    /// A proof is accepted once. The same proof completed again under another action, while its
    /// challenge is outstanding, records that action and is answered with the acceptance as it
    /// already stands; once the challenge is spent it answers nothing.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` when the proof answers no outstanding challenge,
    /// arrived through a channel that is never a confirmation, or comes from a signer this host
    /// does not accept for that channel, `PAIRING_AUTH_FAILED` when its signature fails, and
    /// `ID_CONFLICT` for a reused action.
    ///
    /// `copied` is set when the answer is the one an earlier submission of the action recorded.
    pub fn complete(
        &self,
        caller: &Caller,
        params: &OwnerConfirmationCompleteParams,
        action: (ActionId, Digest256),
        copied: &AtomicBool,
    ) -> Result<OwnerConfirmationCompleteResult> {
        let proof = &params.proof;
        // Section 10: noninteractive confirmation from a session, plugin or contact-tool channel is
        // rejected, whoever carries it and whatever it is signed with.
        if !matches!(
            proof.channel,
            ConfirmationChannel::OwnerDevicePresence
                | ConfirmationChannel::PairedOwnerDevice
                | ConfirmationChannel::EnrolledPresenceSigner
                | ConfirmationChannel::LocalBootstrapTerminal
        ) {
            return Err(confirmation_required(
                "a session, plugin or contact-tool channel never carries an owner confirmation",
            ));
        }
        let mut state = self.state();
        // Asked under the lock every answer is recorded under, so two copies of one completion meet
        // here and the second is given what the first recorded.
        if let Some(completed) = self.completed(caller, action) {
            return noted_as_a_copy(completed, copied);
        }
        self.sweep(&mut state);
        let key = *proof.request.confirmation_id.get().as_bytes();
        let entry = state.entries.get(&key).ok_or_else(|| {
            confirmation_required("that challenge is not outstanding on this host")
        })?;
        // What the terminal can confirm is decided for this challenge, now.
        let enrolment = self.standing_of(entry)?;
        if entry.request != proof.request {
            return Err(confirmation_required(
                "the proof answers a challenge this host did not issue",
            ));
        }
        if let ConfirmationDisplay::PluginSetup(plan) = &entry.display
            && (!caller.setup_negotiated
                || !caller.initiated_setup(plan)
                || proof.channel != ConfirmationChannel::OwnerDevicePresence)
        {
            return Err(confirmation_required(
                "only the initiating owner can confirm setup on this device",
            ));
        }
        if !caller.may_confirm_display(&entry.display) {
            return Err(caller.refusal_to_confirm());
        }
        let display = entry.display.clone();
        let (signer, signer_device) = self.signer_for(caller, proof, entry, enrolment, params)?;
        verify_confirmation(&self.clock, &entry.request, proof, &signer, enrolment)
            .map_err(refusal)?;
        let already = entry.answer.as_ref().map(|answer| &answer.proof == proof);
        if already == Some(false) {
            return Err(confirmation_required(
                "that challenge has already been answered with another proof",
            ));
        }
        // The caller's scope as the door decides it now, with the bound of the lease the door
        // found: that lease can end while the challenges' lock and the record's lock are waited
        // for. The scope is read here, outside the transaction that records the answer, and takes
        // no lock. The refusal is the door's own.
        let now = caller.decided_now();
        if !now.may_confirm_display(&display) {
            return Err(now.refusal_to_confirm());
        }
        let terminal = self.terminal_standing(enrolment);
        // The signer's standing is read inside the transaction that records the answer, and the
        // confirmation is verified again there, after every wait before it.
        let verified = || {
            verify_confirmation(&self.clock, &entry.request, proof, &signer, enrolment)
                .map_err(refusal)
        };
        let answered_at_ms = self.rows.record_answered(
            proof,
            &PairingAction {
                actor: caller.actor_id.clone(),
                action_id: action.0,
                digest: action.1,
                subject: ActionSubject::Completed(proof.request.confirmation_id),
            },
            kr_ipc::now_ms(),
            signer_device,
            &now,
            &display,
            terminal,
            &verified,
        )?;
        // The first completion of a proof binds its answer to the record that signed it. A later
        // completion of the same proof, under another action, is a copy of that answer: the record
        // that holds the key now is not the one that answered, and does not become it.
        if let Some(entry) = state.entries.get_mut(&key)
            && entry.answer.is_none()
        {
            entry.answer = Some(Answer {
                proof: proof.clone(),
                signer,
                signer_device,
            });
        }
        Ok(OwnerConfirmationCompleteResult {
            confirmation_id: proof.request.confirmation_id,
            channel: proof.channel,
            answered_at_ms,
        })
    }

    /// Takes the oldest answered challenge that equals `expectation`, member for member, and was
    /// shown to the owner device as `shows` accepts.
    ///
    /// The challenge stays in the ledger: the effect consumes it through the approval, and does so
    /// exactly once. The returned guard is the ledger it consumes it from.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` when no answered challenge matches.
    pub fn spend(
        &self,
        expectation: &ConfirmationExpectation<'_>,
        shows: &dyn Fn(&ConfirmationDisplay) -> bool,
    ) -> Result<(Spendable, MutexGuard<'_, Challenges>)> {
        let mut state = self.state();
        let spendable = self.select(&mut state, expectation, shows)?;
        Ok((spendable, state))
    }

    /// Selects the oldest answered challenge that equals `expectation` and was shown as `shows`
    /// accepts, from the challenges the caller holds.
    fn select(
        &self,
        state: &mut Challenges,
        expectation: &ConfirmationExpectation<'_>,
        shows: &dyn Fn(&ConfirmationDisplay) -> bool,
    ) -> Result<Spendable> {
        self.sweep(state);
        let mut candidates: Vec<&Entry> = state
            .entries
            .values()
            .filter(|entry| {
                entry.answer.is_some()
                    && shows(&entry.display)
                    && expectation.require(&entry.request).is_ok()
            })
            .collect();
        if candidates.is_empty() {
            return Err(confirmation_required(
                "this action needs a fresh owner confirmation naming it",
            ));
        }
        candidates.sort_by_key(|entry| entry.order);
        // Each answer was verified when it arrived; the authority behind it is checked again now,
        // because a device can be revoked, or its grant run out, between the two. An answer whose
        // authority has gone is passed over, never spent, and the oldest answer that still stands
        // is the one taken. The store checks once more inside the transaction that records the
        // effect.
        let owner_records: Vec<(KeyId, DeviceId)> = self
            .owner_devices()?
            .iter()
            .map(|device| (key_id(&device.authorisation), device.device_id))
            .collect();
        let mut chosen = None;
        for entry in candidates {
            let Some(answer) = entry.answer.as_ref() else {
                continue;
            };
            // What the terminal can confirm is decided for this challenge, now.
            let enrolment = self.standing_of(entry)?;
            let standing = match answer.proof.channel {
                ConfirmationChannel::LocalBootstrapTerminal => enrolment.terminal_confirms(),
                // An answer is taken only while the record that answered it stands, not while some
                // record holds the same key.
                _ => answer.signer_device.is_some_and(|device| {
                    owner_records.contains(&(answer.proof.signer_key_id, device))
                }),
            };
            if standing {
                chosen = Some((entry.request.clone(), answer.clone(), enrolment));
                break;
            }
        }
        let (request, answer, enrolment) = chosen.ok_or_else(|| {
            confirmation_required(
                "the owner confirmation that answered this was given under authority this \
                     host no longer holds; confirm again",
            )
        })?;
        Ok(Spendable {
            request,
            proof: answer.proof,
            signer: answer.signer,
            enrolment,
        })
    }

    /// Issues the challenge for establishing this host's clock again.
    ///
    /// Every host can be asked, networked or not: the terminal bootstrap confirms it on a host with
    /// no owner, and an owner device confirms it on one that has one.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::request`] returns.
    pub fn request_clock(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
        copied: &AtomicBool,
    ) -> Result<OwnerConfirmationRequestResult> {
        self.request(
            caller,
            Resolved {
                action: SensitiveAction::ChangeHostAuthority,
                digest: clock_digest()?,
                destination: None,
                rights: CanonicalSet::new(),
                display: ConfirmationDisplay::EstablishClock,
                bootstrap: true,
            },
            action,
            copied,
        )
    }

    /// Returns what a `host.clock.establish` that already established the clock is answered with,
    /// when its action did.
    ///
    /// # Errors
    ///
    /// The inner result is `ID_CONFLICT` when the identifier was used with another payload, for
    /// this method or any other pairing method, and a registry error when the record cannot be
    /// read.
    #[must_use]
    pub fn established(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
    ) -> Option<Result<HostClockEstablishResult>> {
        let subject = match self.rows.answered(&caller.actor_id, action.0, action.1)? {
            Ok(subject) => subject,
            Err(error) => return Some(Err(error)),
        };
        Some(match subject {
            ActionSubject::ClockEstablished(confirmation_id) => {
                Ok(HostClockEstablishResult { confirmation_id })
            }
            _ => Err(another_subject()),
        })
    }

    /// Establishes this host's clock again: spends an answered `EstablishClock` confirmation, ends
    /// the host's distrust of its clock, its holds and a lost clock continuity, and records the
    /// action, in one transaction.
    ///
    /// The challenges are held from the first read to the end, so two copies of one action meet
    /// at the record and the second is answered with the first's result, and a confirmation is
    /// never spent by two effects. The whole effect runs under `guarded`, which takes the
    /// connection's registration and holds it standing from before the clock trust state and the
    /// directory's connection are taken to the end of the commit, and asks it once on the way in.
    /// `admission` asks it again inside the transaction, after those waits and before anything is
    /// written. Inside it the signer's standing is read again, a terminal proof needs the host to
    /// still have no owner, the action is claimed, and the challenge is checked, without being
    /// consumed, to be still outstanding inside its own deadline. A failure anywhere before the
    /// commit changes nothing and leaves the same confirmation answered. Only after the commit is
    /// the challenge consumed from the ledger.
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for a caller without owner authority,
    /// `OWNER_CONFIRMATION_REQUIRED` when no answered confirmation of the clock stands,
    /// `ID_CONFLICT` for a reused action, and whatever the caller's landing or the records refuse with.
    ///
    /// `copied` is set when the answer is the one an earlier submission of the action recorded.
    pub fn establish_clock(
        &self,
        caller: &Caller,
        action: (ActionId, Digest256),
        boot: BootEpoch,
        guarded: &CommitFn,
        admission: &dyn Fn() -> Result<()>,
        copied: &AtomicBool,
    ) -> Result<HostClockEstablishResult> {
        self.require_owner(caller)?;
        let rights = CanonicalSet::new();
        let expectation = self.expectation(
            SensitiveAction::ChangeHostAuthority,
            clock_digest()?,
            None,
            &rights,
        );
        #[cfg(test)]
        self.pauses
            .entered
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut state = self.state();
        if let Some(answered) = self.established(caller, action) {
            return noted_as_a_copy(answered, copied);
        }
        let spendable = self.select(&mut state, &expectation, &|display| {
            matches!(display, ConfirmationDisplay::EstablishClock)
        })?;
        let confirmation_id = spendable.request.confirmation_id;
        let claimed = PairingAction {
            actor: caller.actor_id.clone(),
            action_id: action.0,
            digest: action.1,
            subject: ActionSubject::ClockEstablished(confirmation_id),
        };
        #[cfg(test)]
        self.pauses.before_the_transaction.wait();
        let lifetimes = self.rows.lifetimes();
        let established = guarded(&mut || {
            lifetimes.clock_trust().establish_with(
                self.rows.directory(),
                boot,
                admission,
                |transaction, established| {
                    consume(
                        transaction,
                        lifetimes,
                        self.rows.refusal(),
                        &spendable.proof,
                        "establish this host's clock",
                        established,
                        Standing {
                            terminal: TerminalStanding::Bootstrap,
                            acceptance: AcceptanceRow::Optional,
                        },
                    )?;
                    claim_effect(transaction, &claimed)?;
                    self.still_covers(&state, &spendable, &expectation)?;
                    #[cfg(test)]
                    self.pauses.inside_the_commit.wait();
                    Ok(())
                },
            )?;
            Ok(())
        });
        if let Err(error) = established {
            // What the attempt found owed to the record is written whether or not it committed.
            drop(state);
            lifetimes.settle();
            return Err(error);
        }
        // Committed. The ledger forgets the challenge now, and what it answers cannot matter: the
        // record says the confirmation was spent, and a challenge that outlives that is not
        // spendable, because its answer is consumed in the record.
        let _ = state.ledger.consume(&spendable.request, &self.clock);
        state.entries.remove(confirmation_id.get().as_bytes());
        drop(state);
        lifetimes.settle();
        Ok(HostClockEstablishResult { confirmation_id })
    }

    /// Checks, without consuming it, that the challenge a spend selected is still outstanding
    /// inside its own boot and monotonic deadline, and that its proof still answers exactly the
    /// expectation. The spend consumes it from the ledger only once its transaction has committed.
    fn still_covers(
        &self,
        state: &Challenges,
        spendable: &Spendable,
        expectation: &ConfirmationExpectation<'_>,
    ) -> Result<()> {
        let id = spendable.request.confirmation_id;
        if state.ledger.outstanding(id) != Some(&spendable.request) {
            return Err(confirmation_required(
                "that confirmation is not outstanding on this host any more",
            ));
        }
        let covered = state.ledger.deadline(id).is_some_and(|(boot, deadline)| {
            boot == self.clock.boot_identity() && self.clock.monotonic_ms() < deadline
        });
        if !covered {
            return Err(confirmation_required(
                "the owner's confirmation of the clock has run out",
            ));
        }
        expectation.require(&spendable.request).map_err(refusal)?;
        verify_confirmation(
            &self.clock,
            &spendable.request,
            &spendable.proof,
            &spendable.signer,
            spendable.enrolment,
        )
        .map_err(refusal)
    }

    /// Consumes an answered challenge for an effect outside the pairing records.
    ///
    /// The consumption is written durably before the caller performs the effect, so a crash between
    /// the two wastes the confirmation and never leaves the effect without its record.
    ///
    /// # Errors
    ///
    /// Returns `OWNER_CONFIRMATION_REQUIRED` when no answered challenge matches, and a registry
    /// error when the consumption cannot be recorded.
    #[cfg(any(test, feature = "testing"))]
    pub fn consume_for(
        &self,
        expectation: &ConfirmationExpectation<'_>,
        effect: &str,
    ) -> Result<()> {
        let (spendable, mut state) = self.spend(expectation, &|_| true)?;
        kr_pairing::confirm::accept_confirmation(
            &mut state.ledger,
            &self.clock,
            &spendable.request,
            &spendable.proof,
            &spendable.signer,
            spendable.enrolment,
            expectation,
        )
        .map_err(refusal)?;
        state
            .entries
            .remove(spendable.request.confirmation_id.get().as_bytes());
        drop(state);
        self.rows.record_consumed_under(
            spendable.proof(),
            effect,
            kr_ipc::now_ms(),
            self.terminal_standing(spendable.enrolment),
        )
    }

    /// Returns the signer a proof must be verified against, and refuses a signer this host does
    /// not accept for the proof's channel.
    fn signer_for(
        &self,
        caller: &Caller,
        proof: &OwnerConfirmationProof,
        entry: &Entry,
        enrolment: HostEnrolment,
        params: &OwnerConfirmationCompleteParams,
    ) -> Result<(Verifier, Option<DeviceId>)> {
        match proof.channel {
            ConfirmationChannel::LocalBootstrapTerminal => {
                if !enrolment.terminal_confirms() {
                    return Err(confirmation_required(
                        "this host has an owner, so the terminal bootstrap is over; confirm on an \
                         owner device",
                    ));
                }
                if caller.ingress != ActorIngress::LocalIpc || caller.device.is_some() {
                    return Err(confirmation_required(
                        "the terminal bootstrap is local to this host",
                    ));
                }
                if !entry.bootstrap {
                    return Err(confirmation_required(
                        "the terminal bootstrap establishes this host's first owner and its clock \
                         and confirms nothing else",
                    ));
                }
                let signer = params.bootstrap_signer.0.ok_or_else(|| {
                    confirmation_required("a bootstrap proof names the key it was signed with")
                })?;
                if key_id(&signer) != proof.signer_key_id {
                    return Err(confirmation_required(
                        "the bootstrap proof was signed with another key",
                    ));
                }
                Ok((Verifier::Key(signer), None))
            }
            ConfirmationChannel::OwnerDevicePresence | ConfirmationChannel::PairedOwnerDevice => {
                if params.bootstrap_signer.is_present() {
                    return Err(confirmation_required(
                        "only a bootstrap proof presents its own key",
                    ));
                }
                let owner = self
                    .owner_devices()?
                    .into_iter()
                    .find(|device| key_id(&device.authorisation) == proof.signer_key_id)
                    .ok_or_else(|| {
                        confirmation_required("the signer is not an owner device of this host")
                    })?;
                // A paired device answers for its own ceremony. It cannot carry another device's
                // proof in, because the ceremony it vouches for is the one on its own screen.
                if let Some(device) = &caller.device
                    && device.device_id != owner.device_id
                {
                    return Err(confirmation_required(
                        "a device completes the confirmations it signed itself",
                    ));
                }
                Ok((Verifier::Key(owner.authorisation), Some(owner.device_id)))
            }
            ConfirmationChannel::EnrolledPresenceSigner => Err(confirmation_required(
                "this host has no enrolled presence signer",
            )),
            ConfirmationChannel::Session
            | ConfirmationChannel::Plugin
            | ConfirmationChannel::ContactTool => Err(confirmation_required(
                "a session, plugin or contact-tool channel never carries an owner confirmation",
            )),
        }
    }

    /// Returns the live paired devices whose grant holds host management and is in force under
    /// the host time contract.
    ///
    /// Asking anchors each such grant's deadline, which is what the check inside the consuming
    /// transaction compares with the clock read there.
    fn owner_devices(&self) -> Result<Vec<DeviceRecord>> {
        let lifetimes = self.rows.lifetimes();
        let mut owners = Vec::new();
        for device in self.devices().devices()? {
            if device.is_paired()
                && device.grant.permits(ActionRight::HostManage)
                && lifetimes.in_force(&device)?
            {
                owners.push(device);
            }
        }
        Ok(owners)
    }

    pub(crate) fn setup_pairing(
        &self,
        params: &kr_protocol::catalogue::PluginSetupParams,
        actor: &ActorId,
    ) -> Result<Digest256> {
        let record = self
            .devices()
            .record_for_device(params.device_id)?
            .ok_or_else(|| confirmation_required("this device has no pairing"))?;
        if record.principal() != *actor
            || record.grant.grant_id != params.grant_id
            || record.grant.recipient_device_id != params.device_id
            || !Caller::device(record.clone()).is_owner(self.rows.lifetimes())?
        {
            return Err(confirmation_required(
                "setup requires the initiating owner's grant",
            ));
        }
        kr_protocol::confirmation::PluginSetupPlan::pairing_digest(&record.grant)
            .map_err(ControllerError::registry)
    }

    pub(crate) fn spend_setup(
        &self,
        plan: &kr_protocol::confirmation::PluginSetupPlan,
        digest: Digest256,
    ) -> Result<ConfirmedAction> {
        if self.setup_pairing(&plan.params, &plan.actor_id)? != plan.pairing_digest {
            return Err(confirmation_required(
                "the initiating owner's grant changed",
            ));
        }
        let rights = CanonicalSet::new();
        let expected = self.expectation(
            SensitiveAction::GrantExecutableCapability,
            digest,
            None,
            &rights,
        );
        let exact = |display: &ConfirmationDisplay| matches!(display, ConfirmationDisplay::PluginSetup(shown) if shown.as_ref() == plan);
        self.spend_answered(&expected, &exact, "catalogue")
    }

    pub(crate) fn under_setup_owner<T>(
        &self,
        plan: &kr_protocol::confirmation::PluginSetupPlan,
        confirmed: &ConfirmedAction,
        verify: impl FnOnce() -> Result<()>,
        commit: impl FnOnce() -> T,
    ) -> Result<T> {
        self.devices().try_setup(|transaction| {
            let record = DeviceDirectory::record_in(transaction, plan.params.device_id)
                .map_err(ControllerError::registry)?
                .transpose()?
                .ok_or_else(|| confirmation_required("this device has no pairing"))?;
            if confirmed.channel() != ConfirmationChannel::OwnerDevicePresence
                || key_id(&record.authorisation) != confirmed.signer
            {
                return Err(confirmation_required(
                    "setup requires this device's presence proof",
                ));
            }
            let caller = Caller::device(record);
            verify()?;
            if !caller.initiated_setup(plan) || !caller.is_owner_now(self.rows.lifetimes()) {
                return Err(confirmation_required(
                    "the owner's setup grant has changed or expired",
                ));
            }
            Ok(commit())
        })
    }

    fn devices(&self) -> &DeviceDirectory {
        self.rows.directory()
    }

    /// Drops entries whose challenge the ledger no longer holds: spent, expired or from before a
    /// reboot.
    fn sweep(&self, state: &mut Challenges) {
        state.ledger.expire(&self.clock);
        let Challenges {
            ledger, entries, ..
        } = state;
        entries.retain(|_, entry| ledger.outstanding(entry.request.confirmation_id).is_some());
    }

    fn state(&self) -> MutexGuard<'_, Challenges> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Challenges {
    /// Returns the ledger an effect consumes its confirmation from.
    pub fn ledger(&mut self) -> &mut ConfirmationLedger {
        &mut self.ledger
    }

    /// Forgets an entry whose challenge an effect consumed.
    pub fn forget(&mut self, request: &OwnerConfirmationRequest) {
        if self.ledger.outstanding(request.confirmation_id).is_none() {
            self.entries
                .remove(request.confirmation_id.get().as_bytes());
        }
    }
}

/// Refuses a presented proof for a challenge an owner device already answered with another.
///
/// The answer on record is the verified one, and the acceptance record keeps it, so spending a
/// different proof would consume one confirmation while the record names another. A refusal here
/// spends nothing: the answer on record still confirms the challenge.
fn answered_otherwise(state: &Challenges, proof: &OwnerConfirmationProof) -> Result<()> {
    let answered = state
        .entries
        .get(proof.request.confirmation_id.get().as_bytes())
        .and_then(|entry| entry.answer.as_ref());
    match answered {
        Some(answer) if &answer.proof != proof => Err(confirmation_required(
            "that challenge has already been answered with another proof",
        )),
        _ => Ok(()),
    }
}

/// Returns the key identifier of an authorisation key, as a proof names its signer.
fn key_id(key: &AuthorisationKey) -> KeyId {
    kr_crypto::keys::key_id(KeyPurpose::Authorisation, key.as_bytes())
}

/// Returns an `OWNER_CONFIRMATION_REQUIRED` refusal with the host's reason.
fn confirmation_required(detail: &str) -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::OwnerConfirmationRequired,
        detail: detail.to_owned(),
    }
}

/// Returns a pairing failure under kr-pairing's own stable code.
///
/// The mapping is kr-pairing's, in one place, so the daemon cannot report a pairing outcome under a
/// code the rest of the build reports differently.
#[must_use]
pub fn refusal(error: kr_pairing::PairingError) -> ControllerError {
    ControllerError::Refused {
        code: error.code(),
        detail: error.to_string(),
    }
}

/// Returns the digest an owner confirms to establish this host's clock again: of the purpose
/// alone, because the effect takes no parameter, so a confirmation of it is one confirmation of
/// one action.
pub(super) fn clock_digest() -> Result<Digest256> {
    kr_pairing::confirm::action_digest(&CLOCK_PURPOSE).map_err(refusal)
}
