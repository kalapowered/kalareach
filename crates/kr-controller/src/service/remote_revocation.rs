//! What this host does with a revocation request a remote owner published in its authority feed.
//!
//! Section 10 makes the target host the judge of owner authority: the feed stores the request and
//! decides nothing about who may make it. So the host checks, from its own records, that the
//! request is addressed to it, that the device that signed it is paired, signed what it published
//! and is, now, a device this host would let manage it (decided as a paired device's own call of
//! [`MANAGEMENT_PROBE`] is, by its grant, this host's policy and its configuration), and that it
//! names something this host knows and has not withdrawn. A request that passes is carried out as
//! the owner at this machine's own revocation is, through the same barrier, so the revision it
//! takes is the one the registry allocates and the completion it reports is the barrier's.

use kr_client::services::authority::RejectionReason;
use std::sync::Arc;

use kr_protocol::actor::ActorIngress;
use kr_protocol::ids::{AuthorityRevision, ConnectionId, DeviceId, GrantId};
use kr_protocol::method::Method;
use kr_protocol::pairing::{KeyPurpose, RevocationCompletion, RevocationRequest, RevocationTarget};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{KeyId, Nullable, TimestampMs, U64};
use kr_transport::clock::ContinuousInstant;

use super::revocation::Audience;
use super::{Controller, FeedStanding};
use crate::config::ceilings::CeilingRefusal;
use crate::error::Result;
use crate::grants::restored::Target;
use crate::grants::{AccessRequest, GrantRecord, Refusal, RemoteRefusal, StoredRemoval};
use crate::service::net::devices::{DeviceRecord, LockProbe, Unwritable};

/// The method whose decision stands for "this device holds `host.manage` at the paired-device
/// door". It is not asked for to list devices.
///
/// `device.revoke` is the owner's at this machine and is not listed for a paired device, so a
/// paired device's right to manage the host cannot be asked of it, and a remote owner's revocation
/// reaches the host through the feed instead. `device.list` is listed at the paired-device door
/// and requires `host.manage` and no other right, so the decision made for it is the grant's
/// rights, its selectors, this host's policy, the ceiling and the clock, and nothing else. A test
/// holds it to that.
pub const MANAGEMENT_PROBE: Method = Method::DeviceList;

/// How long a wait for the pairing records' write lock pauses after the registry could not take
/// the lock for a reason other than another write holding it. A write that holds the lock makes the
/// wait itself take as long as the database's busy timeout, so it needs no pause.
const DRAIN_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long one ask of the wait for the pairing records' write lock may go on before the wait is
/// said to be stuck. The database's busy timeout is five seconds, so an ask that is held up by a
/// write is answered before this; one that is still going has not been answered by the database
/// at all, as a stalled disk or a runtime with no thread free for it leaves it.
const DRAIN_ASK_DUE: std::time::Duration = std::time::Duration::from_secs(7);

/// One ask of the wait for the pairing records' write lock: whether no write is under way, or why
/// the registry could not say.
pub(crate) type LockAsk = dyn Fn() -> std::result::Result<bool, Unwritable> + Send + Sync;

/// A wait for the pairing records' write lock that has gone on past the database's busy timeout,
/// which `kr doctor` says while it goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StuckDrain {
    /// When the wait first failed to take the lock, in wall-clock milliseconds.
    pub(crate) since_ms: u64,
    /// When the reason that stands now was first found, in wall-clock milliseconds. The wait can
    /// have gone on for longer than its reason has.
    pub(crate) why_since_ms: u64,
    /// Why it has not taken it.
    pub(crate) why: DrainWhy,
}

impl StuckDrain {
    /// What the wait is at `now_ms` for a failed attempt that found `why`, when it was `before`:
    /// the wait keeps the time of its first failed attempt, and a reason keeps its own time for as
    /// long as it stands.
    pub(crate) fn found(before: Option<Self>, why: DrainWhy, now_ms: u64) -> Self {
        Self {
            since_ms: before.map_or(now_ms, |before| before.since_ms),
            why_since_ms: before
                .filter(|before| before.why == why)
                .map_or(now_ms, |before| before.why_since_ms),
            why,
        }
    }
}

/// Why a wait for the pairing records' write lock has not taken it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainWhy {
    /// A write has held the lock for longer than the database's busy timeout.
    Held,
    /// The ask has not been answered within the bound, which a stalled disk or a runtime with no
    /// thread free for it can bring about without any write.
    Unanswered,
    /// The database could not take the lock, for the reason given in words this build writes.
    Failed(&'static str),
}

/// The most keys a host may name as permitted to remove its feed.
pub const MOST_REMOVAL_KEYS: usize = kr_client::services::authority::MAX_REMOVAL_KEYS;

/// A task that ends when the value that holds it is dropped.
#[derive(Debug)]
pub(crate) struct EndsWithTheDaemon(tokio::task::JoinHandle<()>);

impl Drop for EndsWithTheDaemon {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What a request is carried out as: the devices and the grants it names that this host knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    devices: Vec<DeviceId>,
    grants: Vec<GrantId>,
}

/// What a refusal of a request rests on, for a host whose policy was found restored: a restore and
/// the person's later acts can change what the registry says about an issuer, and cannot change
/// what the issuer's own record fixed when it was paired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ground {
    /// A fact the issuer's own record fixes and the registry never rewrites: the request is
    /// addressed to another host, the device the registry holds for the issuer holds a key that did
    /// not sign it, or its pairing grant does not hold the right to manage this host. A refusal on
    /// it says nothing a restore can undo.
    Immutable,
    /// Anything else the registry says about an issuer or a request: the issuer is not held, not
    /// paired, revoked or expired; the ceiling, the policy, the clock or the withheld keys exclude
    /// it; or the request names nothing the registry holds. It may be a fact about the registry
    /// after the restore, and not about the request.
    Mutable,
}

/// What this host decided about a request it read from the feed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Judged {
    /// This host will not apply it, for a reason the feed's publisher can read, on evidence of the
    /// kind given.
    Refuse(RejectionReason, Ground),
    /// This host applies it.
    Apply(Plan),
    /// This host cannot decide whether the device that made it may manage the host: the clock is
    /// unproven, or the floor or an expiry the decision stands on is not recorded. The request is
    /// judged again by a scan that can decide.
    Undecided(Refusal),
}

/// Whether a paired device may, now, manage this host.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Standing {
    /// It may.
    Holds,
    /// It may not.
    Not,
    /// This host cannot say: the clock reading the decision stands on is not written down, or this
    /// boot's clock is not proven. Nothing about the device decides it, so the request waits for a
    /// scan that can say, and a device is not named as one that may remove the feed meanwhile.
    Undecided(Refusal),
}

/// What carrying a request out came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The revision the registry allocated for it, or the one in force when nothing was withdrawn.
    pub revision: AuthorityRevision,
    /// Whether the dispatch barrier has held for every worker it affected.
    pub completion: RevocationCompletion,
}

/// What carrying out again a request the feed shows this host acknowledged came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Replay {
    /// Nothing more is to be done for the request: what it names is withdrawn here, or its owner is
    /// known and it is not a request this host could have carried out.
    Done,
    /// The whole request of a record acknowledged Pending was applied, which withdraws nothing
    /// already withdrawn and reports the barrier as it stands, and the barrier stands at this.
    Applied(RevocationCompletion),
    /// The request names something live here, and its owner is not one this host knows.
    Unverified(Unverified),
    /// While a wait for a restored policy stands: the request names something live here, and this
    /// host can neither carry it out nor dismiss it on evidence a restore cannot change. Its issuer
    /// is revoked, or the ceiling now removes the right, or the registry holds a refusal of the
    /// same request that the feed's acknowledgement contradicts. What it names is owed.
    Owed,
}

/// What withdrawals the feed shows complete, and this host cannot verify, name: the owners that
/// made them as far as they say who they are, and what they would withdraw if they were the
/// owners' words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Unverified {
    /// The identifier and the key each request names for its issuer.
    pub(crate) issuers: std::collections::BTreeSet<(DeviceId, KeyId)>,
    /// The devices this host holds live that the requests name, the holders of a pairing grant a
    /// request names among them, each with the place in the feed (the record's sequence) of the
    /// first request that names it.
    pub(crate) devices: std::collections::BTreeMap<DeviceId, u64>,
    /// The grants in the grant store, live, that the requests name.
    pub(crate) grants: std::collections::BTreeSet<GrantId>,
}

impl Unverified {
    /// What one request at `place` in the feed that names `plan` and says it was made by `issuer`,
    /// with `key`, comes to.
    fn of(issuer: DeviceId, key: KeyId, plan: &Plan, place: u64) -> Self {
        Self {
            issuers: [(issuer, key)].into_iter().collect(),
            devices: plan.devices.iter().map(|device| (*device, place)).collect(),
            grants: plan.grants.iter().copied().collect(),
        }
    }

    /// Adds what `other` found. A device keeps the earliest place that names it.
    pub(crate) fn extend(&mut self, other: &Self) {
        self.issuers.extend(other.issuers.iter().copied());
        for (device, place) in &other.devices {
            self.devices
                .entry(*device)
                .and_modify(|held| *held = (*held).min(*place))
                .or_insert(*place);
        }
        self.grants.extend(other.grants.iter().copied());
    }

    /// Whether no request was found.
    pub(crate) fn is_empty(&self) -> bool {
        self.issuers.is_empty()
    }
}

/// What a withdrawal this host cannot verify takes from the devices it names: the devices, and the
/// keys they hold, which a feed removes by. Found again at every scan, like the refusal.
#[derive(Debug, Default)]
pub(crate) struct Withheld {
    found: Unverified,
    /// The keys of the named devices, each with the earliest place in the feed that names a device
    /// holding it.
    keys: std::collections::BTreeMap<kr_protocol::scalars::AuthorisationKey, u64>,
    /// The keys among `keys` that the feed is known not to list as permitted to remove it: the
    /// feed answered a change of its list that left them out, or showed a list without them.
    unlisted: std::collections::BTreeSet<kr_protocol::scalars::AuthorisationKey>,
    /// Whether the keys of some device `found` names could not be read, so that `keys` is short.
    keys_unresolved: bool,
}

/// What the registry shows of who made a request the feed shows complete.
enum Issuer {
    /// A device that could have made it, and the host could have carried it out.
    Could,
    /// The registry holds the device that made it and the key it holds did not sign the request,
    /// or its pairing grant does not hold the right to manage this host, or holds devices that
    /// hold the key it names and none of them signed it: no request this host could have carried
    /// out, on evidence its own record fixes.
    CouldNotEver,
    /// The registry holds the device that made it, which signed it and whose grant holds the
    /// right, and it is revoked now or the ceiling removes the right now: a fact about the
    /// registry as it stands, which a restore or a later act may have made.
    CouldNotNow,
    /// The registry cannot show who made it.
    Unknown,
}

impl Controller {
    /// Judges a request read from the feed: whether this host applies it, and to what.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read.
    pub(crate) fn judge_feed_request(
        &self,
        request: &RevocationRequest,
        now_ms: u64,
        place: u64,
    ) -> Result<Judged> {
        let host = self.host_device_id();
        if request.host_device_id != host {
            return Ok(Judged::Refuse(
                RejectionReason::UnknownTarget,
                Ground::Immutable,
            ));
        }
        let held = self.devices.record_for_device(request.issuer_device_id)?;
        // A device row is inserted once and its key never changes: the key it holds not having
        // signed the request is a fact about the issuer, whatever else the row says.
        if held.as_ref().is_some_and(|record| {
            kr_pairing::grants::verify_revocation_request(request, host, &record.authorisation)
                .is_err()
        }) {
            return Ok(Judged::Refuse(
                RejectionReason::NoOwnerAuthority,
                Ground::Immutable,
            ));
        }
        // A grant is written once, when the device pairs: lacking the right to manage this host is
        // the grant's own fact, and not the configuration's ceiling, which can change. It holds of
        // a device that is revoked or expired now as it did on the day it paired.
        if held
            .as_ref()
            .is_some_and(|record| !record.grant.actions.contains(&ActionRight::HostManage))
        {
            return Ok(Judged::Refuse(
                RejectionReason::NoOwnerAuthority,
                Ground::Immutable,
            ));
        }
        let Some(issuer) = held.filter(DeviceRecord::is_paired) else {
            return Ok(Judged::Refuse(
                RejectionReason::NoOwnerAuthority,
                Ground::Mutable,
            ));
        };
        match self.standing_to_manage(&issuer, now_ms, Some(place)) {
            Standing::Holds => {}
            Standing::Not => {
                return Ok(Judged::Refuse(
                    RejectionReason::NoOwnerAuthority,
                    Ground::Mutable,
                ));
            }
            Standing::Undecided(refusal) => return Ok(Judged::Undecided(refusal)),
        }
        let plan = self.plan_of(request)?;
        if plan.devices.is_empty() && plan.grants.is_empty() {
            return Ok(Judged::Refuse(
                RejectionReason::UnknownTarget,
                Ground::Mutable,
            ));
        }
        Ok(Judged::Apply(plan))
    }

    /// Whether carrying out again the request the feed shows complete would revoke one of
    /// `devices` that the registry holds live. Its issuer is judged as a replay judges it first:
    /// a live device the registry holds, or one that holds the key the request names, could have
    /// made it. Whether this host refused the request is not asked, which a replay asks last, so a
    /// request the host refused counts all the same and waits for that replay. A request names a
    /// device by its identifier or by the pairing grant the device holds; a share is no device, and
    /// is not counted.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory or the grant store cannot be read.
    pub(crate) fn would_revoke_one_of(
        &self,
        request: &RevocationRequest,
        devices: &std::collections::BTreeSet<DeviceId>,
    ) -> Result<bool> {
        if request.host_device_id != self.host_device_id() {
            return Ok(false);
        }
        let held = self.devices.devices()?;
        if !matches!(
            self.issuer_of_a_completed_request(request, &held),
            Issuer::Could
        ) {
            return Ok(false);
        }
        Ok(self.plan_of(request)?.devices.iter().any(|named| {
            devices.contains(named)
                && held
                    .iter()
                    .any(|record| record.device_id == *named && record.revoked_at_ms.is_none())
        }))
    }

    /// The identifiers of the keys of the devices the registry holds live.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read.
    pub(crate) fn live_key_ids(&self) -> Result<std::collections::BTreeSet<KeyId>> {
        Ok(self
            .devices
            .devices()?
            .into_iter()
            .filter(DeviceRecord::is_paired)
            .map(|record| {
                kr_crypto::keys::key_id(KeyPurpose::Authorisation, record.authorisation.as_bytes())
            })
            .collect())
    }

    /// The error a standing this host could not decide comes to, for the pass that could not
    /// finish because of it.
    pub(crate) fn undecided_standing(refusal: &Refusal) -> crate::error::ControllerError {
        match refusal {
            Refusal::ClockUnproven => crate::grants::continuity_lost(),
            other => crate::error::ControllerError::Storage {
                operation: "decide who may manage this host",
                detail: other.detail(),
            },
        }
    }

    /// The rights ceiling this host's configuration puts in force, when it puts one.
    fn configured_rights_ceiling(&self) -> Option<kr_protocol::scalars::CanonicalSet<ActionRight>> {
        self.rights_ceiling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether `device`'s grant holds the right to manage this host, and the rights `ceiling` this
    /// host's configuration puts in force leaves it. Nothing of the clock, the policy or the
    /// device's pairing: what a request of a device that held it is judged by, now or later.
    fn holds_the_right_to_manage(
        device: &DeviceRecord,
        ceiling: Option<&kr_protocol::scalars::CanonicalSet<ActionRight>>,
    ) -> bool {
        device.grant.actions.contains(&ActionRight::HostManage)
            && ceiling.is_none_or(|ceiling| ceiling.contains(&ActionRight::HostManage))
    }

    /// Whether `device` may manage this host now, decided as its own call of [`MANAGEMENT_PROBE`]
    /// is: by its grant, this host's policy and the rights ceiling this host's configuration put
    /// in force.
    ///
    /// Two things differ. A bounded offline validity is what stops personal remote access while
    /// the authority feed cannot be reached, and the caller has just read the feed, so the bound is
    /// left out of this decision; and the refusal a withdrawal the host cannot verify puts on remote
    /// grants is left out, because the feed is how a known owner reaches the host then. Everything
    /// else, the rights, the selectors, an organisation's lease, an exclusive management, the
    /// ceiling and the clock, is decided as it is for the device's own request.
    fn standing_to_manage(
        &self,
        device: &DeviceRecord,
        now_ms: u64,
        place: Option<u64>,
    ) -> Standing {
        // A device a withdrawal this host cannot verify names keeps no standing over the feed, nor
        // does one that holds a key it holds, because a feed removes by key. Else the device the
        // withdrawal would take its standing from could end the refusal by removing the feed. A
        // request at `place` in the feed is judged by the standing its issuer had there: a
        // withdrawal that comes later in the feed took nothing from it yet.
        if self.withheld_from_the_feed(device, place) {
            return Standing::Not;
        }
        let ceiling = self.configured_rights_ceiling();
        // A device whose grant, narrowed by this host's ceiling, holds no right to manage this host
        // is turned away whatever the clock says. Asking the clock first would leave the pass
        // unable to say anything about it while the clock is unproven, and stop every request
        // behind it for a device that could never have been heard.
        if !Self::holds_the_right_to_manage(device, ceiling.as_ref()) {
            return Standing::Not;
        }
        let record = GrantRecord {
            grant: device.grant.clone(),
            session_id: None,
            issued_at_ms: device.paired_at_ms.get(),
            activated_at_ms: Some(device.paired_at_ms.get()),
            revoked_at_ms: device.revoked_at_ms.map(|at| at.get()),
            revoked_by_parent: None,
        };
        let request = AccessRequest {
            method: MANAGEMENT_PROBE,
            ingress: ActorIngress::PairedDevice,
            environment_id: self.paths().environment_id(),
            session_id: None,
            claims_geometry: false,
            own_subject: None,
            now_ms: now_ms.max(self.wall_now_ms()),
            continuous_now: self.clock.now(),
        };
        let live = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A floor still owed its record is written before anything is decided on it.
        self.write_owed_floor(&live);
        let mut policy = live.clone();
        policy.set_offline_validity(None);
        // A withdrawal the host cannot verify refuses remote grants, and a device that manages the
        // host acts by this decision on the feed it reads, which the refusal does not close.
        policy.set_withdrawal_unverified(false);
        // A policy restored from an earlier state waits for the person at this machine and refuses
        // remote grants, and the feed is how a known owner reaches the host then too: a request on
        // it can only revoke, and a key it lists can only remove the host from the feed. Left in,
        // the wait would refuse every request on the feed as lacking owner authority, and the
        // host would name no owner's key to the feed.
        policy.set_restored_policy_waits(false);
        let decided = crate::config::ceilings::decide_with_ceiling(
            ceiling.as_ref(),
            &device.grant,
            &record,
            &mut policy,
            request,
        );
        match decided {
            Ok(_) => Standing::Holds,
            Err(CeilingRefusal::RemovedByConfiguration { .. }) => Standing::Not,
            Err(CeilingRefusal::Refused(refusal)) => {
                if refusal.is_clock_decided() {
                    // A refusal the clock decided stands only once the floor it stood on is on
                    // disk: before that, a clock wound back before the next start would decide
                    // the other way.
                    let floor = live.utc_floor_ms();
                    self.sharing.grants().record_floor(&live);
                    if self.utc_floor.written() < floor {
                        return Standing::Undecided(Refusal::FloorUnrecorded);
                    }
                }
                match refusal {
                    Refusal::FloorUnrecorded
                    | Refusal::ExpiryUnrecorded { .. }
                    | Refusal::ClockUnproven => Standing::Undecided(refusal),
                    _ => Standing::Not,
                }
            }
        }
    }

    /// What a request names that this host knows.
    ///
    /// A grant a paired device holds in its pairing record is revoked by revoking the device,
    /// because the grant store has no row for it.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory or the grant store cannot be read.
    pub(crate) fn plan_of(&self, request: &RevocationRequest) -> Result<Plan> {
        let held = self.devices.devices()?;
        let mut plan = Plan {
            devices: Vec::new(),
            grants: Vec::new(),
        };
        match &request.target {
            RevocationTarget::Devices { device_ids } => {
                plan.devices = device_ids
                    .iter()
                    .copied()
                    .filter(|id| held.iter().any(|record| record.device_id == *id))
                    .collect();
            }
            RevocationTarget::Grants { grant_ids } => {
                for grant_id in grant_ids.iter().copied() {
                    if let Some(record) =
                        held.iter().find(|record| record.grant.grant_id == grant_id)
                    {
                        if !plan.devices.contains(&record.device_id) {
                            plan.devices.push(record.device_id);
                        }
                    } else if self.sharing.grants().probe(grant_id)? != crate::grants::Probe::Absent
                    {
                        plan.grants.push(grant_id);
                    }
                }
            }
        }
        Ok(plan)
    }

    /// What a request names, as it states it: the devices and the grants by their identifiers, with
    /// nothing read from the registry, so collecting it cannot fail. A request addressed to another
    /// host names nothing. Whether a target is live is [`Self::target_liveness`].
    pub(crate) fn named_targets_of(&self, request: &RevocationRequest) -> Vec<Target> {
        if request.host_device_id != self.host_device_id() {
            return Vec::new();
        }
        match &request.target {
            RevocationTarget::Devices { device_ids } => {
                device_ids.iter().copied().map(Target::Device).collect()
            }
            RevocationTarget::Grants { grant_ids } => {
                grant_ids.iter().copied().map(Target::Grant).collect()
            }
        }
    }

    /// How many times this run has found the registry behind its feed, or put back again
    /// ([`Self::authority_feed_behind`]).
    pub(crate) fn findings(&self) -> u64 {
        self.restores_found
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Carries a plan out through the same revocations the owner at this machine makes.
    ///
    /// A revocation of what is already revoked withdraws nothing and advances no revision, so a
    /// plan carried out twice is carried out once, and the second time reports the barrier as it
    /// stands.
    ///
    /// # Errors
    ///
    /// Returns an error when a revocation cannot be written or the barrier cannot be raised.
    pub(crate) async fn apply_feed_plan(&self, plan: &Plan) -> Result<Applied> {
        // The carrier does not wake itself with the revocations it makes: the scope is the plan's,
        // so no caller can carry a plan out without it.
        crate::authority_feed::CARRYING_OUT
            .scope((), self.apply_feed_plan_unwoken(plan))
            .await
    }

    async fn apply_feed_plan_unwoken(&self, plan: &Plan) -> Result<Applied> {
        let mut revision = self.authority_revision().await?;
        let mut pending = 0_u64;
        // Every target is attempted whatever an earlier one returned: a target that fails for
        // another reason must not leave the targets after it paired. The first failure is kept and
        // returned after the revision the completed targets reached has been noted; a target that
        // completed is not repeated by the retry, because a revocation of what is withdrawn
        // withdraws nothing and advances no revision.
        let mut first_failure = None;
        for device_id in &plan.devices {
            match self.revoke_device_authority(*device_id, None, None).await {
                Ok(result) => {
                    revision = revision.max(result.authority_revision);
                    pending += result.barrier.pending().len() as u64;
                }
                Err(error) => {
                    first_failure.get_or_insert(error);
                }
            }
        }
        for grant_id in &plan.grants {
            match self
                .revoke_grant(*grant_id, Audience::Host, None, None)
                .await
            {
                Ok(result) => {
                    revision = revision.max(result.authority_revision);
                    pending += result.barrier.pending().len() as u64;
                }
                Err(error) => {
                    first_failure.get_or_insert(error);
                }
            }
        }
        self.compared_revision
            .fetch_max(revision.get(), std::sync::atomic::Ordering::SeqCst);
        if let Some(error) = first_failure {
            return Err(error);
        }
        Ok(Applied {
            revision,
            completion: if pending == 0 {
                RevocationCompletion::Complete
            } else {
                RevocationCompletion::Pending {
                    pending_workers: U64::new(pending),
                }
            },
        })
    }

    /// The identifiers of the keys this host names to its feed as permitted to remove it: the
    /// owners it is paired with, the oldest pairings first, up to what the feed takes.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read.
    pub(crate) fn owner_key_ids(&self) -> Result<(Vec<KeyId>, usize)> {
        let now_ms = self.wall_now_ms();
        let mut owners: Vec<_> = self
            .devices
            .devices()?
            .into_iter()
            .filter(|record| {
                record.is_paired()
                    && self.standing_to_manage(record, now_ms, None) == Standing::Holds
            })
            .collect();
        owners.sort_by_key(|record| (record.paired_at_ms, record.device_id));
        let beyond = owners.len().saturating_sub(MOST_REMOVAL_KEYS);
        let named = owners
            .into_iter()
            .take(MOST_REMOVAL_KEYS)
            .map(|record| {
                kr_crypto::keys::key_id(KeyPurpose::Authorisation, record.authorisation.as_bytes())
            })
            .collect();
        Ok((named, beyond))
    }

    /// The stored-envelope key of the paired device `device`, when its pairing is in force and the
    /// key is recorded: the key an announcement to that device is sealed to.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read.
    pub(crate) fn paired_stored_envelope_key(
        &self,
        device: DeviceId,
    ) -> Result<Option<kr_protocol::scalars::StoredEnvelopeKey>> {
        Ok(self
            .devices
            .record_for_device(device)?
            .filter(DeviceRecord::is_paired)
            .and_then(|record| record.stored_envelope))
    }

    /// Writes the feed's record down when anything in it is unwritten, so a host that stops
    /// anywhere finds it as it was, and a write that failed is made again by the next caller.
    pub(super) fn keep_feed(&self, feed: &mut crate::grants::AuthorityFeed) -> Result<()> {
        if !feed.is_unwritten() {
            return Ok(());
        }
        self.sharing.grants().store_feed(&feed.snapshot())?;
        feed.written();
        Ok(())
    }

    /// What this host holds of one request it took from the feed.
    pub(crate) fn authority_feed_record(
        &self,
        request_id: kr_protocol::ids::RevocationRequestId,
    ) -> Option<crate::grants::feed::RetainedRevocation> {
        self.authority_feed().record(request_id).cloned()
    }

    /// Writes down that this host begins to apply a request, before it does.
    ///
    /// # Errors
    ///
    /// Returns an error when the request is not one this host may take or the record cannot be
    /// written.
    pub(crate) async fn authority_feed_begin(
        &self,
        request: RevocationRequest,
        origin: &str,
        previous: AuthorityRevision,
        now_ms: u64,
    ) -> Result<crate::grants::feed::RetainedRevocation> {
        let registry = self.authority_revision().await?;
        let mut feed = self.authority_feed();
        let held = feed
            .begin(
                request,
                crate::grants::feed::Basis {
                    origin,
                    previous,
                    registry,
                    at_ms: now_ms,
                },
            )
            .map_err(|refusal| {
                crate::error::ControllerError::InvalidArgument(format!(
                    "the feed's request cannot be taken: {refusal:?}"
                ))
            })?
            .clone();
        self.keep_feed(&mut feed)?;
        Ok(held)
    }

    /// Stops the carrier of the authority feed where a request has been carried out and not yet
    /// written down as having taken effect. Returns the end that says it has arrived, and the end
    /// that lets it go. For a suite that stops the daemon there.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_after_a_feed_request_was_carried_out(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.after_a_feed_request_was_carried_out.arm()
    }

    /// Waits here when a suite armed the pause above.
    #[cfg(feature = "testing")]
    pub(crate) async fn feed_request_was_carried_out(&self) {
        self.after_a_feed_request_was_carried_out.wait().await;
    }

    /// Writes down the revision a request took effect under.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written or does not hold the request.
    pub(crate) fn authority_feed_took_effect(
        &self,
        request_id: kr_protocol::ids::RevocationRequestId,
        revision: AuthorityRevision,
    ) -> Result<crate::grants::feed::RetainedRevocation> {
        let mut feed = self.authority_feed();
        feed.took_effect(request_id, revision);
        self.keep_feed(&mut feed)?;
        feed.record(request_id).cloned().ok_or_else(|| {
            crate::error::ControllerError::InvalidArgument(
                "the request was not written down before it took effect".to_owned(),
            )
        })
    }

    /// Writes down that this host refuses a request it began to take, before it says so to the
    /// feed. A note that holds another request under the same identity is not changed.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be written.
    pub(crate) fn authority_feed_refusal_noted(
        &self,
        request: &RevocationRequest,
        host: DeviceId,
    ) -> Result<()> {
        let mut feed = self.authority_feed();
        feed.note_refusal(request, host);
        self.keep_feed(&mut feed)
    }

    /// Writes down that this host has nothing more to do for a request the feed holds: it was
    /// acknowledged as complete. A note that holds another request under the same identity is not
    /// changed, and a note that is not numbered is not either: an acknowledged note without a
    /// revision reads as a refusal.
    pub(crate) fn authority_feed_settled(&self, request: &RevocationRequest, host: DeviceId) {
        let mut feed = self.authority_feed();
        if !feed
            .record(request.request_id)
            .is_some_and(|record| record.request == *request && record.authority_revision.is_some())
        {
            return;
        }
        feed.acknowledge(request, host);
        if let Err(error) = self.keep_feed(&mut feed) {
            eprintln!("kr-controller: could not write the authority feed's record down: {error}");
        }
    }

    /// Writes down a successful synchronisation, and, for a host under a bounded offline-validity
    /// policy, extends the bound from it. It returns the instant on the continuous clock that the
    /// synchronisation was recorded at, which the carrier counts its next poll from.
    pub(crate) fn authority_feed_synchronised(&self) -> ContinuousInstant {
        let now = self.wall_now_ms();
        let on = {
            let mut feed = self.authority_feed();
            // The instant is read under the feed's guard, as a status's reading is, so that no
            // reader's instant is earlier than the one recorded here.
            let on = self.clock.now();
            feed.synchronised(now, on);
            if let Err(error) = self.keep_feed(&mut feed) {
                eprintln!(
                    "kr-controller: could not write the authority feed's record down: {error}"
                );
            }
            on
        };
        if self.policy().offline_validity().is_some()
            && let Err(error) = self.update_policy(|policy| policy.note_feed_synchronised(now))
        {
            eprintln!(
                "kr-controller: could not extend the bounded offline validity from the feed: \
                 {error}"
            );
        }
        on
    }

    /// Notes that the feed could not be reached or read through, so what is shown is stale.
    pub(crate) fn authority_feed_unreachable(&self) {
        self.authority_feed().unreachable();
    }

    /// What this host shows of the authority feed now: the device list and `kr doctor` read it
    /// here, so what they show is stale when the last synchronisation is older than three polls,
    /// whether or not the carrier is still running.
    ///
    /// The clock is read under the feed's guard, so a synchronisation that finishes first is never
    /// later than the reading that follows it.
    pub(crate) fn authority_feed_reading(&self) -> crate::grants::feed::FeedReading {
        self.authority_feed().reading(self.clock.now())
    }

    /// Refuses the grants that rest on the authority feed, from this moment: an organisation's
    /// lease, and personal remote access under a bounded offline-validity policy or on a host
    /// that is exclusively organisation-managed. A restriction does not wait for its record to be
    /// written, so a registry that cannot take a write restricts all the same.
    ///
    /// It rises as the other refusals do, in the order a withdrawal takes its locks in, so that
    /// work which holds the registry's guard or a registration standing from its check to its
    /// commit is wholly before it or wholly after it, and it ends the links of the connections it
    /// reaches. It does not wait for the writes to the pairing records that were under way, as the
    /// other refusals on every remote grant do. A write that read the standing before the removal
    /// rose, an owner confirmation among them, can commit after the raise has returned: nothing
    /// that follows depends on the order, and a registry that cannot take a write would keep the
    /// removal from being recorded and shown.
    async fn refuse_the_grants_that_rest_on_the_feed(&self) {
        if self
            .put_a_feed_refusal(
                RemoteRefusal::FEED_REMOVED,
                true,
                crate::grants::HostPolicy::feed_removed,
                crate::grants::HostPolicy::set_feed_removed,
            )
            .await
        {
            self.release_the_links_the_feed_refuses();
        }
    }

    /// Raises the refusal of the grants that rest on the feed as a start restores a removal, and
    /// waits for nothing: no endpoint is bound yet, so no connection holds a link and no
    /// confirmation can be under way, and a registry that cannot take a write must not keep the
    /// start from finishing.
    async fn refuse_the_grants_that_rest_on_the_feed_at_start(&self) {
        self.put_a_feed_refusal(
            RemoteRefusal::FEED_REMOVED,
            true,
            crate::grants::HostPolicy::feed_removed,
            crate::grants::HostPolicy::set_feed_removed,
        )
        .await;
    }

    /// Mirrors into the refusal word whether personal grants rest on the feed, from the policy that
    /// has just been put in force. Called with the policy's lock held.
    pub(super) fn mirror_the_feed_standing_of(&self, policy: &crate::grants::HostPolicy) {
        if policy.personal_grants_rest_on_the_feed() {
            self.feed_refusal
                .raise(RemoteRefusal::PERSONAL_GRANTS_REST_ON_THE_FEED);
        } else {
            self.feed_refusal
                .lower(RemoteRefusal::PERSONAL_GRANTS_REST_ON_THE_FEED);
        }
    }

    /// Compares the revision the authority feed holds for this host with the registry's, and
    /// refuses every grant but the owner's at this machine from this moment when the feed is
    /// ahead. Returns whether the host is behind its feed: now, or since an earlier comparison
    /// that has not been lifted ([`Self::authority_feed_caught_up`]).
    ///
    /// A registry restored together with its mirror is one earlier state this host accepts, and
    /// the feed is the one record outside both that still holds the highest revision the host
    /// issued. The refusal of being behind is not stored: a start or a pass compares again. The
    /// finding is: the policy this host holds is then written down as found restored, and waits
    /// for the person at this machine ([`Self::find_the_policy_restored`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read, or the record of the finding cannot be
    /// written.
    pub(crate) async fn authority_feed_behind(&self, feed_revision: u64) -> Result<bool> {
        let registry = self.authority_revision().await?;
        let was_behind = self.policy().behind_its_feed();
        // The highest revision this run's carrier has seen the registry at: a comparison, or a
        // request it carried out. A registry below it has been put back.
        let high = self
            .compared_revision
            .swap(registry.get(), std::sync::atomic::Ordering::SeqCst);
        // A finding is counted before anything is written, so one whose record cannot be written
        // is still found by the scan, which restarts on the count and not on this call's answer:
        // the refusal for being behind is up by the next pass, and a retry would see no change.
        if registry.get() < high || (feed_revision > registry.get() && !was_behind) {
            self.restores_found
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        if feed_revision > registry.get() {
            self.move_a_feed_refusal(
                RemoteRefusal::BEHIND_ITS_FEED,
                true,
                crate::grants::HostPolicy::behind_its_feed,
                crate::grants::HostPolicy::set_behind_its_feed,
            )
            .await;
            // Written down now, before anything is carried out again and before the registry
            // moves: once it has, the comparison finds nothing, and a stop or a failed pass
            // would lose the finding.
            self.find_the_policy_restored().await?;
            return Ok(true);
        }
        Ok(self.policy().behind_its_feed())
    }

    /// Carries out again a request the feed shows this host completed, for what the registry does
    /// not show withdrawn: a registry restored to a state from before it was carried out, or put
    /// back to one whose counter stands at the feed's, has lost it.
    ///
    /// The feed is not trusted to say that this host approved a request, so only a request this host
    /// could have carried out is: one signed with the key of a device the registry holds, that was
    /// paired with a grant that holds the right to manage this host and a ceiling that leaves it,
    /// and which this host did not refuse. Neither the clock nor the policy is asked: the request
    /// took effect when it did, and an owner whose grant has run out since, or whose organisation's
    /// lease has lapsed, did make it. A device that is revoked proves nothing, because in a history
    /// that is linear a revoked owner's request took effect before the revocation, and the
    /// registry, if it holds the revocation, holds what it withdrew. The owner is the device the
    /// request names, decided alone; when the registry holds no such device, a device that is not
    /// revoked, holds the key the request names and could have made it, which is how an owner
    /// paired again is found, and not the first that holds the key. What is already withdrawn is
    /// left alone, so a request the registry shows done raises no barrier, and carrying one out
    /// twice is carrying it out once.
    ///
    /// A request that names a device or grant the registry holds live, and whose owner the registry
    /// cannot show it to be, can be neither carried out nor dismissed: it comes back as
    /// [`Replay::Unverified`], and the host refuses every grant but the owner's at this machine
    /// until the owner at this machine has revoked what it names. The
    /// registry cannot show the owner when it holds no device of the identity the request gives
    /// and no device that is not revoked that holds the key it names, and when the devices that
    /// hold the key include one that signed it but may not manage this host. A key held only by a
    /// device that is revoked says nothing of who signed. When devices hold the key and none of
    /// them signed the request, it is no request this host could have carried out, and is
    /// dismissed.
    ///
    /// # Errors
    ///
    /// Returns an error when a record cannot be read, a revocation cannot be written or its barrier
    /// cannot be raised.
    pub(crate) async fn replay_feed_request(
        &self,
        request: &RevocationRequest,
        place: u64,
    ) -> Result<Replay> {
        self.replay(request, place, false).await
    }

    /// As [`Self::replay_feed_request`], for a request the feed shows this host acknowledged as
    /// Pending, which the registry shows no note of: a barrier left running, and a registry put
    /// back. The whole of what the request names is applied, so that an already withdrawn target
    /// withdraws nothing and the barrier is reported as it stands, and a request that has nothing
    /// live left to withdraw still has its barrier read. Only when its issuer is one that could
    /// have made it; any other issuer is judged as for a request shown complete.
    ///
    /// # Errors
    ///
    /// Returns an error when a record cannot be read, a revocation cannot be written or its barrier
    /// cannot be raised.
    pub(crate) async fn replay_a_pending_request(
        &self,
        request: &RevocationRequest,
        place: u64,
    ) -> Result<Replay> {
        self.replay(request, place, true).await
    }

    async fn replay(
        &self,
        request: &RevocationRequest,
        place: u64,
        pending: bool,
    ) -> Result<Replay> {
        let host = self.host_device_id();
        if request.host_device_id != host {
            return Ok(Replay::Done);
        }
        let named = self.plan_of(request)?;
        let held = self.devices.devices()?;
        let mut plan = Plan {
            devices: named
                .devices
                .iter()
                .copied()
                .filter(|id| {
                    held.iter()
                        .any(|record| record.device_id == *id && record.revoked_at_ms.is_none())
                })
                .collect(),
            grants: Vec::new(),
        };
        for grant_id in named.grants.iter().copied() {
            // A grant whose row cannot be read is live until a revocation has marked it: the
            // request is carried out for it, and a repeat after the mark finds it revoked.
            if matches!(
                self.sharing.grants().probe(grant_id)?,
                crate::grants::Probe::Readable { revoked: false }
                    | crate::grants::Probe::Damaged { revoked: false }
            ) {
                plan.grants.push(grant_id);
            }
        }
        let nothing_live = plan.devices.is_empty() && plan.grants.is_empty();
        if nothing_live && !pending {
            return Ok(Replay::Done);
        }
        let waits = self.restored_policy_waits();
        match self.issuer_of_a_completed_request(request, &held) {
            Issuer::Could => {}
            Issuer::CouldNotEver => return Ok(Replay::Done),
            // A revoked issuer or a narrowed ceiling is a fact about the registry as it stands.
            // In a history that is linear the request took effect before the revocation, but a
            // registry put back to an earlier state holds neither the request nor the revocation,
            // and the person's own act after the restore (revoking a lost phone) says nothing of
            // whether the request was made: what it names is owed while the wait stands.
            Issuer::CouldNotNow => {
                return Ok(if waits && !nothing_live {
                    Replay::Owed
                } else {
                    Replay::Done
                });
            }
            Issuer::Unknown => {
                if nothing_live {
                    return Ok(Replay::Done);
                }
                return Ok(Replay::Unverified(Unverified::of(
                    request.issuer_device_id,
                    request.issuer_key_id,
                    &plan,
                    place,
                )));
            }
        }
        // The registry's own line of what this host refused is the refusal of this very request,
        // and nothing else under the same identity. An acknowledgement of the request that the
        // feed holds contradicts a refusal in the same registry: the two come from different
        // states of it, and during the wait the request is neither carried out nor dismissed.
        if self
            .authority_feed_record(request.request_id)
            .is_some_and(|noted| noted.request == *request && noted.is_refused_by(host))
        {
            return Ok(if waits && !nothing_live {
                Replay::Owed
            } else {
                Replay::Done
            });
        }
        if pending {
            let applied = self.apply_feed_plan(&named).await?;
            return Ok(Replay::Applied(applied.completion));
        }
        self.apply_feed_plan(&plan).await?;
        Ok(Replay::Done)
    }

    /// What the registry shows of who made a request the feed shows complete.
    fn issuer_of_a_completed_request(
        &self,
        request: &RevocationRequest,
        held: &[DeviceRecord],
    ) -> Issuer {
        let host = self.host_device_id();
        let ceiling = self.configured_rights_ceiling();
        let signed_by = |record: &DeviceRecord| {
            kr_pairing::grants::verify_revocation_request(request, host, &record.authorisation)
                .is_ok()
        };
        let could = |record: &DeviceRecord| {
            Self::holds_the_right_to_manage(record, ceiling.as_ref()) && signed_by(record)
        };
        if let Some(record) = held
            .iter()
            .find(|record| record.device_id == request.issuer_device_id)
        {
            return if record.revoked_at_ms.is_none() && could(record) {
                Issuer::Could
            } else if !signed_by(record) || !record.grant.actions.contains(&ActionRight::HostManage)
            {
                Issuer::CouldNotEver
            } else {
                Issuer::CouldNotNow
            };
        }
        let holders: Vec<&DeviceRecord> = held
            .iter()
            .filter(|record| {
                record.revoked_at_ms.is_none()
                    && kr_crypto::keys::key_id(
                        KeyPurpose::Authorisation,
                        record.authorisation.as_bytes(),
                    ) == request.issuer_key_id
            })
            .collect();
        if holders.iter().any(|record| could(record)) {
            Issuer::Could
        } else if !holders.is_empty() && !holders.iter().any(|record| signed_by(record)) {
            // Nobody who holds the key signed it: no request this host could have carried out.
            Issuer::CouldNotEver
        } else {
            Issuer::Unknown
        }
    }

    /// Records that the feed shows complete a withdrawal this host cannot verify, which names
    /// what `found` holds, and refuses every remote grant from this moment, then waits for the
    /// writes to the pairing records that were under way. What a scan found so far is added to what
    /// the host holds, so a device is not given its standing back while the scan goes on to the
    /// request that names it.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read. The refusal is raised all the
    /// same.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) async fn note_unverified_withdrawal(&self, found: &Unverified) -> Result<()> {
        let (wait_owed, keys) = self.refuse_for_an_unverified_withdrawal(found).await;
        if wait_owed {
            self.wait_for_the_confirmations_being_spent().await;
        }
        keys
    }

    /// Records that the feed shows complete a withdrawal this host cannot verify, which names what
    /// `found` holds, and refuses every remote grant from this moment, without the wait for the
    /// writes to the pairing records that were under way. The keys of the devices the withdrawal
    /// names are known here, and the caller sends the feed the shorter list before it waits for the
    /// registry. What a scan found so far is added to what the host holds, so a device is not
    /// given its standing back while the scan goes on to the request that names it.
    ///
    /// Returns whether a refusal rose, which owes the wait
    /// ([`Self::wait_for_the_confirmations_being_spent`]), and whether the device directory could
    /// be read for the keys. A caller that goes on to anything else waits all the same: a refusal
    /// that already stands owes no wait to a later scan. The refusal is raised when the directory
    /// cannot be read, and the error is returned beside it.
    pub(crate) async fn refuse_for_an_unverified_withdrawal(
        &self,
        found: &Unverified,
    ) -> (bool, Result<()>) {
        let keys = self.keys_of_the_named(found);
        {
            let mut held = self.feed_withheld();
            held.found.extend(found);
            match &keys {
                Ok(keys) => {
                    for (key, place) in keys {
                        held.keys
                            .entry(*key)
                            .and_modify(|held| *held = (*held).min(*place))
                            .or_insert(*place);
                    }
                }
                Err(_) => held.keys_unresolved = true,
            }
        }
        let wait_owed = self
            .raise_a_feed_refusal(
                RemoteRefusal::WITHDRAWAL_UNVERIFIED,
                crate::grants::HostPolicy::withdrawal_unverified,
                crate::grants::HostPolicy::set_withdrawal_unverified,
            )
            .await;
        (wait_owed, keys.map(|_| ()))
    }

    /// Records what a scan that has read the feed through found of withdrawals this host cannot
    /// verify: what it found is what the host holds from now, and the refusal is lifted when it
    /// found none.
    ///
    /// # Errors
    ///
    /// Returns an error when the device directory cannot be read. The refusal follows what was
    /// found all the same.
    pub(crate) async fn settle_unverified_withdrawals(
        &self,
        found: Option<&Unverified>,
    ) -> Result<()> {
        let keys = found.map_or_else(|| Ok(Vec::new()), |found| self.keys_of_the_named(found));
        {
            let mut held = self.feed_withheld();
            held.found = found.cloned().unwrap_or_default();
            // Keys that could not be read leave the keys known as they are: they are all there is
            // to go on.
            match &keys {
                Ok(keys) => {
                    held.keys.clear();
                    for (key, place) in keys {
                        held.keys
                            .entry(*key)
                            .and_modify(|held| *held = (*held).min(*place))
                            .or_insert(*place);
                    }
                    held.keys_unresolved = false;
                }
                Err(_) => held.keys_unresolved = true,
            }
            // Nothing more is known of a key that stays than was.
            let kept = held.keys.clone();
            held.unlisted.retain(|key| kept.contains_key(key));
        }
        self.move_a_feed_refusal(
            RemoteRefusal::WITHDRAWAL_UNVERIFIED,
            found.is_some(),
            crate::grants::HostPolicy::withdrawal_unverified,
            crate::grants::HostPolicy::set_withdrawal_unverified,
        )
        .await;
        keys.map(|_| ())
    }

    /// What the host holds of the withdrawals it cannot verify, for `kr doctor` to name.
    pub(crate) fn unverified_withdrawals(&self) -> Unverified {
        self.feed_withheld().found.clone()
    }

    /// The identifiers of the keys a withdrawal this host cannot verify takes the right to remove
    /// the feed from.
    pub(crate) fn withheld_key_ids(&self) -> Vec<KeyId> {
        self.feed_withheld()
            .keys
            .keys()
            .map(|key| kr_crypto::keys::key_id(KeyPurpose::Authorisation, key.as_bytes()))
            .collect()
    }

    /// Notes that the feed lists none of the keys held back now as permitted to remove it.
    pub(crate) fn feed_lists_no_withheld_key(&self) {
        let mut held = self.feed_withheld();
        held.unlisted = held.keys.keys().copied().collect();
    }

    /// Whether the feed may still list a key that a withdrawal this host cannot verify takes the
    /// right to remove it from: a device the withdrawal names could then have removed the feed.
    fn a_withheld_key_may_still_remove_the_feed(&self) -> bool {
        let held = self.feed_withheld();
        held.keys_unresolved || held.keys.keys().any(|key| !held.unlisted.contains(key))
    }

    fn feed_withheld(&self) -> std::sync::MutexGuard<'_, Withheld> {
        self.feed_withheld
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The authorisation keys of the devices `found` names, as the directory holds them.
    fn keys_of_the_named(
        &self,
        found: &Unverified,
    ) -> Result<Vec<(kr_protocol::scalars::AuthorisationKey, u64)>> {
        Ok(self
            .devices
            .devices()?
            .into_iter()
            .filter_map(|record| {
                found
                    .devices
                    .get(&record.device_id)
                    .map(|place| (record.authorisation, *place))
            })
            .collect())
    }

    /// Whether `device` is one a withdrawal this host cannot verify names, or holds a key one of
    /// them holds, at `place` in the feed: the withdrawal is earlier in the feed than the place, or
    /// there is no place, for a question that is not about a request.
    fn withheld_from_the_feed(&self, device: &DeviceRecord, place: Option<u64>) -> bool {
        let held = self.feed_withheld();
        let named_at = [
            held.found.devices.get(&device.device_id),
            held.keys.get(&device.authorisation),
        ]
        .into_iter()
        .flatten()
        .min()
        .copied();
        named_at.is_some_and(|named| place.is_none_or(|place| named < place))
    }

    /// Raises or lifts one of the refusals the feed puts on every remote grant, or the wait a
    /// restored policy puts on them, and when it raises one, ends the links of the connections it
    /// reaches and waits for the writes to the pairing records that were under way
    /// ([`Self::raise_a_feed_refusal`] and [`Self::wait_for_the_confirmations_being_spent`]). The
    /// removal of the host is raised without that wait
    /// ([`Self::refuse_the_grants_that_rest_on_the_feed`]).
    ///
    /// The callers are the carrier's one pass at a time, and the confirmation of a restored
    /// policy, which takes the record's lock first ([`super::restored_policy`]).
    pub(super) async fn move_a_feed_refusal(
        &self,
        bit: u8,
        raised: bool,
        flag: fn(&crate::grants::HostPolicy) -> bool,
        set: fn(&mut crate::grants::HostPolicy, bool),
    ) {
        if !raised {
            self.put_a_feed_refusal(bit, false, flag, set).await;
        } else if self.raise_a_feed_refusal(bit, flag, set).await {
            self.wait_for_the_confirmations_being_spent().await;
        }
    }

    /// Raises one of the refusals the feed puts on every remote grant and ends the links of the
    /// connections it reaches, without the wait for the writes to the pairing records that were
    /// under way. Says whether it raised the refusal, which owes that wait; a refusal that already
    /// stood owes none.
    async fn raise_a_feed_refusal(
        &self,
        bit: u8,
        flag: fn(&crate::grants::HostPolicy) -> bool,
        set: fn(&mut crate::grants::HostPolicy, bool),
    ) -> bool {
        let raised = self.put_a_feed_refusal(bit, true, flag, set).await;
        if raised {
            self.release_the_links_the_feed_refuses();
        }
        raised
    }

    /// Raises or lifts one of the refusals the feed puts on remote grants: the policy's
    /// flag and the word that mirrors it change together, under the policy's lock, and the epoch
    /// moves after. Says whether it changed anything.
    ///
    /// A raise first takes the registry's guard, then waits for the commits that stand on a
    /// registration ([`Self::withdraw_hold`]), then takes the policy's lock and the connection
    /// table (registry, hold, policy, table), so a write that holds the registry or the
    /// registration from its check to its commit is wholly before the raise or wholly after it.
    /// It waits for a commit that is running holding the registry, and not the policy's lock. A
    /// write that releases them before its commit is not ordered by this: a write to the pairing records that read the
    /// word before it rose commits after it, and the wait of [`Self::move_a_feed_refusal`] is what
    /// orders those. A lift needs no order. Nothing is taken when the word already says what is
    /// asked.
    ///
    /// A raise only tries the policy's lock once it holds the hold: whoever holds the policy's lock
    /// may be waiting for the device directory, which a commit that stands on a registration holds
    /// while it waits for this hold to be let go of, so a raise that waited for the policy's lock
    /// with the hold taken would wait for a cycle. Where the lock is held, the raise lets go of
    /// the hold and the registry's guard, waits for the policy's lock holding neither, and begins
    /// again with the word and the flag asked again. Nothing is changed before every guard is held.
    async fn put_a_feed_refusal(
        &self,
        bit: u8,
        raised: bool,
        flag: fn(&crate::grants::HostPolicy) -> bool,
        set: fn(&mut crate::grants::HostPolicy, bool),
    ) -> bool {
        let stands = |word: u8| word & bit != 0;
        loop {
            if stands(self.feed_refusal.word()) == raised {
                return false;
            }
            let registry = if raised {
                Some(self.registry.lock().await)
            } else {
                None
            };
            // The wait for a commit that stands on a registration is made before the policy's lock
            // is taken, so that what needs the policy does not wait for it.
            let hold = raised.then(|| self.withdraw_hold());
            #[cfg(feature = "testing")]
            self.after_the_hold_of_a_feed_refusal.wait();
            match self.change_a_feed_refusal(raised, flag, set, bit, hold) {
                Some(changed) => {
                    drop(registry);
                    if changed {
                        self.advance_authority_epoch();
                    }
                    return changed;
                }
                None => {
                    drop(registry);
                    // Holding no guard of this raise: whatever holds the policy's lock can go on.
                    drop(
                        self.policy
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    );
                }
            }
        }
    }

    /// The change [`Self::put_a_feed_refusal`] makes under the policy's lock, with the registry's
    /// guard held by its caller and `hold` taken for a raise. A raise takes the policy's lock only
    /// where it is free, and says `None`, having let go of `hold`, where it is not; a lift waits
    /// for the lock, holding nothing. Says whether it changed anything.
    fn change_a_feed_refusal(
        &self,
        raised: bool,
        flag: fn(&crate::grants::HostPolicy) -> bool,
        set: fn(&mut crate::grants::HostPolicy, bool),
        bit: u8,
        hold: Option<super::admission::WithdrawHold<'_>>,
    ) -> Option<bool> {
        let mut policy = if hold.is_some() {
            match self.policy.try_lock() {
                Ok(policy) => policy,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                // The hold is let go of on the way out, before the caller waits for anything.
                Err(std::sync::TryLockError::WouldBlock) => return None,
            }
        } else {
            self.policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if flag(&policy) == raised {
            // Letting go of the hold withdraws the connections that ended while it was held.
            return Some(false);
        }
        let _table = hold.map(|hold| self.withdrawing(hold));
        set(&mut policy, raised);
        if raised {
            self.feed_refusal.raise(bit);
        } else {
            self.feed_refusal.lower(bit);
        }
        Some(true)
    }

    /// Waits until every write to the pairing records that was under way when a refusal rose has
    /// ended: an owner confirmation that was being spent has been committed or refused.
    ///
    /// A spend reads the word inside its transaction, which holds the registry database's write
    /// lock from its first statement, whichever handle on the database it runs through. A write
    /// transaction of this one's own, taken after the word was raised, therefore waits for each
    /// spend that read the word before it was raised, and each spend that begins after reads it
    /// raised: when this returns, no confirmation can be spent under the standing the refusal took
    /// away. The time a spend holds the lock is a few milliseconds, and this asks again for as long
    /// as a write holds it, each ask waiting as long as the database's busy timeout; it ends at
    /// the lock and nowhere else, since a failure to take the lock says nothing of a write on
    /// another handle. The refusal is in force while this waits, and so is the wait of whatever
    /// called it: the carrier makes no request meanwhile, and `kr doctor` and the log say that
    /// the wait goes on, and why ([`Self::stuck_drain`]). Each ask is made on a connection of its
    /// own, so no other user of the daemon's handle on the pairing records waits for it.
    ///
    /// The only caller is the carrier's one pass at a time, so two waits do not overlap. The
    /// removal of the host does not wait, whether the carrier raises it or a start restores it.
    pub(crate) async fn wait_for_the_confirmations_being_spent(&self) {
        let path = self.paths.registry_database();
        let ask: Arc<LockAsk> = Arc::new(move || {
            LockProbe::open(&path).and_then(|mut probe| probe.write_lock_is_free())
        });
        #[cfg(test)]
        let ask = self
            .lock_ask
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or(ask);
        self.wait_for_the_registry_to_take_a_write(ask).await;
    }

    /// The wait of [`Self::wait_for_the_confirmations_being_spent`], over `ask`, which opens a
    /// connection of its own to the registry and asks it whether a write is under way. Each ask runs
    /// on a thread that may block, and is made again at once for as long as a write holds the lock.
    async fn wait_for_the_registry_to_take_a_write(&self, ask: Arc<LockAsk>) {
        loop {
            let ask = Arc::clone(&ask);
            let mut ask = tokio::task::spawn_blocking(move || ask());
            // An ask still going after the busy timeout has not been answered by the database, and
            // the wait is said to be stuck all the same. The ask is not given up: the lock is what
            // ends the wait.
            let answered = match tokio::time::timeout(DRAIN_ASK_DUE, &mut ask).await {
                Ok(answered) => answered,
                Err(_) => {
                    self.note_a_stuck_drain(DrainWhy::Unanswered, None);
                    ask.await
                }
            };
            let (why, detail) = match answered {
                Ok(Ok(true)) => break,
                Ok(Ok(false)) => (DrainWhy::Held, None),
                Ok(Err(unwritable)) => (DrainWhy::Failed(unwritable.kind), Some(unwritable.detail)),
                Err(error) => (
                    DrainWhy::Failed("the task that asks for it could not run"),
                    Some(error.to_string()),
                ),
            };
            self.note_a_stuck_drain(why, detail.as_deref());
            if detail.is_some() {
                tokio::time::sleep(DRAIN_RETRY_PAUSE).await;
            }
        }
        *self.feed_drain() = None;
    }

    /// Notes that the wait for the pairing records' write lock has not taken it, and says so in
    /// the log the first time and each time the reason changes.
    fn note_a_stuck_drain(&self, why: DrainWhy, detail: Option<&str>) {
        let now = self.wall_now_ms();
        let said = {
            let mut stuck = self.feed_drain();
            let before = *stuck;
            *stuck = Some(StuckDrain::found(before, why, now));
            before.is_none_or(|before| before.why != why)
        };
        if said {
            let because = detail.unwrap_or(match why {
                DrainWhy::Unanswered => {
                    "the ask for the database's write lock has not been answered in time"
                }
                _ => {
                    "a write to the pairing records has held the database's write lock longer \
                     than its busy timeout"
                }
            });
            eprintln!(
                "kr-controller: a refusal on remote grants waits for the registry to take a write \
                 and the wait goes on until it does: {because}"
            );
        }
    }

    /// The wait for the pairing records' write lock that has not ended, when one has gone on past
    /// the database's busy timeout, for `kr doctor` to say.
    pub(crate) fn stuck_drain(&self) -> Option<StuckDrain> {
        *self.feed_drain()
    }

    fn feed_drain(&self) -> std::sync::MutexGuard<'_, Option<StuckDrain>> {
        self.feed_drain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The word that says which refusals the authority feed puts on remote grants now, which the
    /// pairing records read where an owner confirmation is spent.
    pub(crate) const fn remote_refusal(&self) -> &Arc<crate::grants::RemoteRefusal> {
        &self.feed_refusal
    }

    /// The refusal the authority feed puts on every remote grant now, if one stands.
    ///
    /// Work a remote connection had admitted before the refusal rose asks this where it commits:
    /// the refusal takes a remote device's standing away whole, so what was admitted under the
    /// standing it had does not complete under the one it has. The owner at this machine is never
    /// refused, as the policy keeps it.
    ///
    /// The removal of the feed is a refusal of one kind of grant: it stands for an organisation's
    /// grant, and for a personal one while personal grants rest on the feed, and `grant` says which
    /// this is. No grant is no removal.
    pub(crate) fn feed_refusal(
        &self,
        grant: Option<&kr_protocol::grant::Grant>,
    ) -> Option<crate::grants::Refusal> {
        self.feed_refusal.standing_of(grant)
    }

    /// The refusal the authority feed puts on `connection` now, when it came through the network
    /// and one stands. The owner at this machine, a connection that is no longer registered and
    /// one registered under no grant are not refused by it.
    pub(crate) fn feed_refusal_on(
        &self,
        connection: ConnectionId,
    ) -> Option<crate::grants::Refusal> {
        self.feed_refusal_of(self.admitted_read().get(&connection))
    }

    /// Refuses with the feed's refusal for `standing` when one stands, for a remote path that
    /// commits after a wait of its own and asks nothing of the registration.
    ///
    /// The standing is what the work took with it when it started, so the answer does not depend
    /// on the connection that asked for the work still being registered: a close or a forwarded
    /// mutation runs on a task of its own, and a connection that ends while it waits for the
    /// worker's link or its write half leaves the refusal in force for it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::ControllerError::PermissionDenied`] with the refusal's words.
    pub(crate) fn refuse_while_the_feed_refuses(&self, standing: &FeedStanding) -> Result<()> {
        match self.feed_refusal_for(standing) {
            Some(refusal) => Err(crate::error::ControllerError::PermissionDenied {
                detail: refusal.detail(),
            }),
            None => Ok(()),
        }
    }

    /// Raises the refusal a withdrawal this host cannot verify puts on remote grants, as a scan of
    /// the feed does, for a suite that checks what a request admitted before it comes to.
    #[cfg(any(test, feature = "testing"))]
    pub async fn raise_the_unverified_withdrawal_refusal(&self) {
        let _ = self
            .note_unverified_withdrawal(&Unverified::default())
            .await;
    }

    /// Raises the registry to the revision the feed holds, in one barrier, and then lets the host
    /// decide again: it has applied what the feed shows completed and numbers what it issues next
    /// above everything it has issued.
    ///
    /// # Errors
    ///
    /// Returns the barrier's error. The refusal stands then, and the next pass finds the registry
    /// still behind and does this again.
    pub(crate) async fn authority_feed_caught_up(&self, feed_revision: u64) -> Result<()> {
        // What was carried out again can have changed the policy this host holds, and the record
        // names it. A record that cannot be written stops the catch-up, which the next pass repeats.
        self.keep_the_record_of_the_policy_held().await?;
        self.catch_up_with_the_feed(AuthorityRevision::new(feed_revision))
            .await?;
        self.move_a_feed_refusal(
            RemoteRefusal::BEHIND_ITS_FEED,
            false,
            crate::grants::HostPolicy::behind_its_feed,
            crate::grants::HostPolicy::set_behind_its_feed,
        )
        .await;
        Ok(())
    }

    /// Records that the feed at `origin` answered that this host was removed from it: refuses the
    /// grants that rest on the feed at once, writes the removal down, and tells the owner.
    ///
    /// # Errors
    ///
    /// Returns an error when the removal could not be written. The grants are refused whatever
    /// happens, and the caller asks again, so the removal reaches the registry when it can take
    /// it. A notice the attention store cannot take is given again, apart from the carrier. An
    /// attention store that cannot be read does not keep the removal from being written: the
    /// notice is numbered without the store's cursor, and the next start numbers it again if the
    /// cursor stands above it.
    pub(crate) async fn authority_feed_removed(&self, origin: &str) -> Result<()> {
        let now = self.wall_now_ms();
        self.refuse_the_grants_that_rest_on_the_feed().await;
        // A feed that was removed shows nothing to compare, so it cannot keep a withdrawal
        // unverified, unless a key the withdrawal takes the right from may still have removed it:
        // the removal says nothing then of an owner having acted, and a removed feed is read no
        // more, so the refusal stands until the host starts again.
        if !self.a_withheld_key_may_still_remove_the_feed() {
            let _ = self.settle_unverified_withdrawals(None).await;
        }
        {
            let mut feed = self.authority_feed();
            feed.removed_from(origin, now);
            if let Err(error) = self.keep_feed(&mut feed) {
                eprintln!(
                    "kr-controller: could not write the authority feed's record down: {error}"
                );
            }
        }
        let grants = self.sharing.grants();
        let held = grants.stored_feed_removal()?;
        if held
            .as_ref()
            .is_none_or(|held| held.origin.0.as_deref() != Some(origin))
        {
            // The removal is the one durable record that a restart finds, so it is written whether
            // or not the attention store can be read.
            let notice = match self.next_feed_notice(held.as_ref()).await {
                Ok(notice) => notice,
                Err(error) => {
                    eprintln!("kr-controller: {error}");
                    held.as_ref().map_or(1, |held| held.notice + 1)
                }
            };
            grants.store_feed_removal(&StoredRemoval {
                origin: Nullable::some(origin.to_owned()),
                at_ms: TimestampMs::new(now),
                notice,
            })?;
        }
        self.feed_notice_wake.notify_one();
        if let Err(error) = self.tell_the_owner_of_the_feed().await {
            eprintln!("kr-controller: {error}");
        }
        Ok(())
    }

    /// The number of the newest notice about the feed that the attention store has taken.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read. A notice is not numbered above the cursor
    /// without it: a number at or below the cursor is a notice the store drops.
    async fn feed_notice_cursor(&self) -> Result<u64> {
        #[cfg(feature = "testing")]
        if self
            .notice_cursor_unreadable
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(crate::error::ControllerError::Storage {
                operation: "read the notices the attention store has taken",
                detail: "the attention store could not be read".to_owned(),
            });
        }
        let attention = Arc::clone(self.attention());
        match tokio::task::spawn_blocking(move || attention.authority_cursor()).await {
            Ok(Ok(taken)) => Ok(taken),
            Ok(Err(refusal)) => Err(crate::error::ControllerError::Storage {
                operation: "read the notices the attention store has taken",
                detail: refusal.message,
            }),
            Err(error) => Err(crate::error::ControllerError::Storage {
                operation: "read the notices the attention store has taken",
                detail: error.to_string(),
            }),
        }
    }

    /// Makes the attention store's cursor unreadable to the numbering of feed notices, as a store
    /// another owner took or a lock that panicked would. For a suite that checks a removal is
    /// written down all the same.
    #[cfg(feature = "testing")]
    pub fn make_the_notice_cursor_unreadable(&self, unreadable: bool) {
        self.notice_cursor_unreadable
            .store(unreadable, std::sync::atomic::Ordering::SeqCst);
    }

    /// The number of the next notice about the feed: above the one this host last recorded and
    /// above every one the attention store has taken, so a registry that lost its row cannot
    /// number a notice behind the store's cursor. A start numbers again a notice that was numbered
    /// without the cursor and stands below it.
    async fn next_feed_notice(&self, held: Option<&StoredRemoval>) -> Result<u64> {
        let taken = self.feed_notice_cursor().await?;
        Ok(held.map_or(0, |held| held.notice).max(taken) + 1)
    }

    /// Puts the authority feed's removal right at start: kept for the origin that answered it,
    /// forgotten for any other, with the item that told the owner ended with it. `declared` is what
    /// this host's configuration document selects, whether or not the route lets the host serve
    /// it: a refused platform setting is no choice of another feed, so it costs no removal. And
    /// `unusable` is whether the document could not be used: a document that cannot be read is no
    /// choice of another feed either, so the removal and what it refuses stand until a start reads
    /// one that selects another feed or none.
    ///
    /// Returns whether the feed this host reads removed it.
    pub(crate) async fn authority_feed_at_start(
        &self,
        declared: &crate::config::declared::Declared,
        unusable: bool,
    ) -> Result<bool> {
        let selected = declared.authority.origin();
        let grants = self.sharing.grants();
        let Some(mut held) = grants.stored_feed_removal()? else {
            return Ok(false);
        };
        // A row behind the store's cursor means the registry was put back to an earlier copy than
        // the store: it is numbered again above the cursor, so that the notice it holds is given.
        let taken = self.feed_notice_cursor().await?;
        if taken > held.notice {
            held = StoredRemoval {
                notice: taken + 1,
                ..held
            };
            grants.store_feed_removal(&held)?;
        }
        let mut removed = false;
        match held.origin.0.as_deref() {
            Some(origin) if unusable || selected == Some(origin) => {
                self.authority_feed()
                    .restore_removal(origin, held.at_ms.get());
                self.refuse_the_grants_that_rest_on_the_feed_at_start()
                    .await;
                removed = true;
            }
            // The owner pointed the host at another feed, or at none: the removal is no removal
            // from that one, and the notice that ends the owner's item is recorded.
            Some(_) => grants.store_feed_removal(&StoredRemoval {
                origin: Nullable::null(),
                at_ms: TimestampMs::new(self.wall_now_ms()),
                notice: self.next_feed_notice(Some(&held)).await?,
            })?,
            None => {}
        }
        // A notice the attention store cannot take is not a reason to stop the start: it is given
        // again by the task that sees to the notices.
        if let Err(error) = self.tell_the_owner_of_the_feed().await {
            eprintln!("kr-controller: {error}");
        }
        Ok(removed)
    }

    /// Gives the attention store the newest notice about the authority feed, unless the store has
    /// taken it already. Whether it has is the store's own cursor, so a store that was reset or put
    /// back to an earlier copy is given the notice again, and a notice already taken is a no-op.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read or the attention store cannot take the
    /// notice. The next call tries again.
    pub(crate) async fn tell_the_owner_of_the_feed(&self) -> Result<()> {
        let Some(held) = self.sharing.grants().stored_feed_removal()? else {
            return Ok(());
        };
        let kind = if held.origin.0.is_some() {
            kr_attention::EventKind::AuthorityFeedRemoved
        } else {
            kr_attention::EventKind::AuthorityFeedLeft
        };
        let event = kr_attention::SourceEvent::new(
            kr_attention::EventCursor::new(
                kr_protocol::attention::AttentionSource::Authority,
                held.notice,
            ),
            held.at_ms,
            kind,
        );
        let attention = Arc::clone(self.attention());
        let notice = held.notice;
        let given = tokio::task::spawn_blocking(move || -> crate::attention::Answer<()> {
            if attention.authority_cursor()? >= notice {
                return Ok(());
            }
            attention.observe(&[event])
        })
        .await;
        match given {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(crate::error::ControllerError::Storage {
                operation: "tell the owner of the authority feed",
                detail: format!("the attention store could not take the notice: {error}"),
            }),
            Err(error) => Err(crate::error::ControllerError::Storage {
                operation: "tell the owner of the authority feed",
                detail: format!("the task that gives the notice did not finish: {error}"),
            }),
        }
    }

    /// Starts the task that sees to the notices about the authority feed, which runs for as long
    /// as the daemon does whether or not it reads a feed: it gives the newest notice, and gives it
    /// again after a wait for as long as the attention store refuses it. It holds the daemon
    /// weakly, and ends with it.
    pub(crate) fn start_feed_notices(self: &Arc<Self>, timer: Arc<dyn crate::quiet::Timer>) {
        let daemon = Arc::downgrade(self);
        let wake = Arc::clone(&self.feed_notice_wake);
        let task = tokio::spawn(async move {
            let mut backoff = kr_transport::reconnect::Backoff::default();
            loop {
                // Interest is registered before the notice is read, so one recorded in between
                // wakes the wait.
                let woken = wake.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                let Some(controller) = daemon.upgrade() else {
                    return;
                };
                let result = controller.tell_the_owner_of_the_feed().await;
                controller
                    .feed_notice_attempts
                    .send_modify(|attempts| *attempts += 1);
                drop(controller);
                match result {
                    Ok(()) => {
                        backoff = kr_transport::reconnect::Backoff::default();
                        woken.await;
                    }
                    Err(error) => {
                        eprintln!("kr-controller: {error}");
                        tokio::select! {
                            () = &mut woken => {}
                            () = timer.sleep(backoff.next_delay()) => {}
                        }
                    }
                }
            }
        });
        // The task ends with the daemon that holds it, wherever it is waiting.
        let _ = self.feed_notice_task.set(EndsWithTheDaemon(task));
    }

    /// How many times the task that sees to the notices has tried to give one. For a suite that
    /// waits for the next try.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn feed_notice_attempts(&self) -> tokio::sync::watch::Receiver<u64> {
        self.feed_notice_attempts.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::{MANAGEMENT_PROBE, Unverified};
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::{AuthorityDecision, RequiredAuthority, RightCondition};
    use kr_protocol::method::MethodVersion;
    use kr_protocol::pairing::KeyPurpose;
    use kr_protocol::rights::ActionRight;

    /// The decision that stands for a paired device's right to manage the host is the right and
    /// nothing else: if the method it is asked for stops being listed at the paired-device door,
    /// or starts to require another right or a condition, the feed would turn every owner away or
    /// ask more of one than managing the host. The decision reads only whether the method is
    /// reachable from the door and which rights it requires; a change that makes it read more of
    /// the method's entry needs this test to say so.
    #[test]
    fn the_method_that_stands_for_managing_the_host_requires_that_right_alone_at_the_paired_door() {
        let AuthorityDecision::Listed(entry) = kr_protocol::method::decide(
            MANAGEMENT_PROBE.as_str(),
            MethodVersion::V1,
            ActorIngress::PairedDevice,
        ) else {
            panic!(
                "{} is not listed at the paired-device door",
                MANAGEMENT_PROBE.as_str()
            );
        };
        let required: Vec<_> = entry
            .required_rights
            .iter()
            .map(|required| (required.authority, required.when))
            .collect();
        assert_eq!(
            required,
            vec![(
                RequiredAuthority::Right {
                    right: ActionRight::HostManage
                },
                RightCondition::Always
            )]
        );
    }
    /// KR-REQ-24.15: a feed removes the host by a key, so a device that holds a key a withdrawal this
    /// host cannot verify names a holder of is named to the feed no more than the named device is,
    /// and another owner's key still is. The control: before the withdrawal is found, both keys are
    /// named.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_that_a_named_device_holds_is_not_named_to_the_feed() {
        use kr_crypto::keys::AuthorisationKeyPair;

        use crate::service::a_transfer_left_unanswered::daemon;
        use crate::service::a_voice_grant_on_the_floor::paired_signing_as;

        let (_temp, controller) = daemon().await;
        let shared = AuthorisationKeyPair::generate().expect("a key");
        let other = AuthorisationKeyPair::generate().expect("a key");
        let named = paired_signing_as(
            &controller,
            1,
            *shared.public(),
            &[ActionRight::HostManage],
            None,
        );
        let _sharing = paired_signing_as(
            &controller,
            2,
            *shared.public(),
            &[ActionRight::HostManage],
            None,
        );
        let _owner = paired_signing_as(
            &controller,
            3,
            *other.public(),
            &[ActionRight::HostManage],
            None,
        );
        let key_of = |pair: &AuthorisationKeyPair| {
            kr_crypto::keys::key_id(KeyPurpose::Authorisation, pair.public().as_bytes())
        };

        let (before, _) = controller.owner_key_ids().expect("the directory reads");
        assert!(
            before.contains(&key_of(&shared)) && before.contains(&key_of(&other)),
            "the control: both keys are named"
        );

        let found = Unverified {
            devices: [(named.device_id, 1)].into_iter().collect(),
            ..Unverified::default()
        };
        controller
            .note_unverified_withdrawal(&found)
            .await
            .expect("the directory reads");
        let (after, _) = controller.owner_key_ids().expect("the directory reads");
        assert_eq!(
            after,
            vec![key_of(&other)],
            "the key the named device holds is no longer named, whoever else holds it"
        );

        controller
            .settle_unverified_withdrawals(None)
            .await
            .expect("the directory reads");
        let (lifted, _) = controller.owner_key_ids().expect("the directory reads");
        assert!(
            lifted.contains(&key_of(&shared)),
            "named again once the refusal is lifted"
        );
    }

    /// Hides the device directory from the daemon, as a registry that cannot be read would, or
    /// shows it again.
    fn the_directory_is_unreadable(temp: &kr_ipc::testing::TempHost, unreadable: bool) {
        let (from, to) = if unreadable {
            ("network_devices", "network_devices_hidden")
        } else {
            ("network_devices_hidden", "network_devices")
        };
        let registry = rusqlite::Connection::open(temp.environment().registry_database())
            .expect("the registry opens");
        registry
            .busy_timeout(std::time::Duration::from_secs(10))
            .expect("a busy timeout");
        registry
            .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .expect("the table is renamed");
    }

    /// A device that holds host management, which a withdrawal can name, and the identifier of the
    /// key it holds.
    fn a_named_device(
        controller: &crate::service::Controller,
    ) -> (Unverified, kr_protocol::scalars::KeyId) {
        use kr_crypto::keys::AuthorisationKeyPair;

        use crate::service::a_voice_grant_on_the_floor::paired_signing_as;

        let key = AuthorisationKeyPair::generate().expect("a key");
        let device = paired_signing_as(
            controller,
            1,
            *key.public(),
            &[ActionRight::HostManage],
            None,
        );
        (
            Unverified {
                devices: [(device.device_id, 1)].into_iter().collect(),
                ..Unverified::default()
            },
            kr_crypto::keys::key_id(KeyPurpose::Authorisation, key.public().as_bytes()),
        )
    }

    /// KR-REQ-24.15: a withdrawal found while the device directory cannot be read raises the refusal
    /// all the same, and owes the keys of the devices it names: a feed that is removed meanwhile
    /// may have been removed by one of them, so the keys that could not be read are not taken for
    /// none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_withdrawal_found_while_the_directory_cannot_be_read_owes_the_keys_it_names() {
        use crate::service::a_transfer_left_unanswered::daemon;

        let (temp, controller) = daemon().await;
        let (found, key) = a_named_device(&controller);

        the_directory_is_unreadable(&temp, true);
        controller
            .note_unverified_withdrawal(&found)
            .await
            .expect_err("the directory cannot be read");
        assert!(
            controller.policy().withdrawal_unverified(),
            "the refusal is raised all the same"
        );
        assert!(
            controller.a_withheld_key_may_still_remove_the_feed(),
            "and the keys of the devices the withdrawal names are owed"
        );

        the_directory_is_unreadable(&temp, false);
        controller
            .settle_unverified_withdrawals(Some(&found))
            .await
            .expect("the directory reads");
        assert_eq!(controller.withheld_key_ids(), vec![key]);
        controller.feed_lists_no_withheld_key();
        assert!(
            !controller.a_withheld_key_may_still_remove_the_feed(),
            "the control: a scan that reads the keys, with none of them listed, owes nothing"
        );
    }

    /// KR-REQ-24.15: a scan that cannot read the device directory keeps the keys it knew and owes
    /// the ones it could not read, and the next scan that reads them owes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scan_that_cannot_read_the_keys_keeps_the_ones_it_knew_and_owes_the_rest() {
        use crate::service::a_transfer_left_unanswered::daemon;

        let (temp, controller) = daemon().await;
        let (found, key) = a_named_device(&controller);
        controller
            .note_unverified_withdrawal(&found)
            .await
            .expect("the directory reads");
        controller.feed_lists_no_withheld_key();
        assert!(
            !controller.a_withheld_key_may_still_remove_the_feed(),
            "the control: the feed lists no key a named device holds"
        );

        the_directory_is_unreadable(&temp, true);
        controller
            .settle_unverified_withdrawals(Some(&found))
            .await
            .expect_err("the directory cannot be read");
        assert!(
            controller.policy().withdrawal_unverified(),
            "the refusal follows what was found"
        );
        assert_eq!(
            controller.withheld_key_ids(),
            vec![key],
            "the keys it knew are kept"
        );
        assert!(
            controller.a_withheld_key_may_still_remove_the_feed(),
            "and the ones it could not read are owed"
        );

        the_directory_is_unreadable(&temp, false);
        controller
            .settle_unverified_withdrawals(Some(&found))
            .await
            .expect("the directory reads");
        assert!(
            !controller.a_withheld_key_may_still_remove_the_feed(),
            "a scan that reads the keys owes nothing"
        );
    }

    /// KR-REQ-24.15: the feed's removal of this host ends the refusal of a withdrawal the host
    /// cannot verify only when no key the withdrawal takes the right from may still have removed
    /// it. Here the keys could not be read, so the refusal stands; the control reads them, finds
    /// the feed lists none, and the removal ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_keeps_the_refusal_while_a_key_the_withdrawal_names_may_have_removed_the_feed()
     {
        use crate::service::a_transfer_left_unanswered::daemon;

        let (temp, controller) = daemon().await;
        let (found, _) = a_named_device(&controller);
        the_directory_is_unreadable(&temp, true);
        controller
            .note_unverified_withdrawal(&found)
            .await
            .expect_err("the directory cannot be read");
        the_directory_is_unreadable(&temp, false);

        controller
            .authority_feed_removed("https://feed.example")
            .await
            .expect("the removal is written down");
        assert!(
            controller.policy().withdrawal_unverified(),
            "a key the withdrawal names may have removed the feed, so the refusal stands"
        );

        controller
            .settle_unverified_withdrawals(Some(&found))
            .await
            .expect("the directory reads");
        controller.feed_lists_no_withheld_key();
        controller
            .authority_feed_removed("https://feed.example")
            .await
            .expect("the removal is written down");
        assert!(
            !controller.policy().withdrawal_unverified(),
            "the control: with every key off the feed's list, the removal ends the refusal"
        );
    }

    /// A refusal on every remote grant that rises as a scan raises it, with the wait that follows
    /// its rise made over `ask`, as the cases below arrange. Returns the task that is in the rise,
    /// once the refusal stands.
    async fn waiting(
        controller: &std::sync::Arc<super::Controller>,
        ask: std::sync::Arc<super::LockAsk>,
    ) -> tokio::task::JoinHandle<()> {
        use super::RemoteRefusal;

        *controller
            .lock_ask
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ask);
        let rise = tokio::spawn({
            let controller = std::sync::Arc::clone(controller);
            async move {
                controller
                    .move_a_feed_refusal(
                        RemoteRefusal::WITHDRAWAL_UNVERIFIED,
                        true,
                        crate::grants::HostPolicy::withdrawal_unverified,
                        crate::grants::HostPolicy::set_withdrawal_unverified,
                    )
                    .await;
            }
        });
        while controller.remote_refusal().standing().is_none() && !rise.is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(
            controller.remote_refusal().standing().is_some(),
            "the refusal rose"
        );
        rise
    }

    /// A write to the pairing records, held open on a handle beside the daemon's until the case lets
    /// it go.
    fn a_write_held_open(
        temp: &kr_ipc::testing::TempHost,
        controller: &std::sync::Arc<super::Controller>,
    ) -> (
        std::sync::mpsc::Sender<()>,
        std::thread::JoinHandle<crate::error::Result<()>>,
    ) {
        use crate::service::net::devices::DeviceDirectory;

        let beside = DeviceDirectory::open_beside(
            temp.environment().registry_database(),
            controller.devices(),
        )
        .expect("a second handle on the registry");
        let (inside, under_way) = std::sync::mpsc::channel::<()>();
        let (go, held_open) = std::sync::mpsc::channel::<()>();
        let write = std::thread::spawn(move || {
            beside.transaction(|_| {
                inside.send(()).expect("the case waits for the write");
                held_open.recv().expect("the case lets the write go on");
                Ok(())
            })
        });
        under_way.recv().expect("the write is under way");
        (go, write)
    }

    /// Waits until the wait of a raise has said it goes on, or it has returned. The bound only
    /// keeps a case that went wrong from hanging.
    async fn until_the_wait_says_it_goes_on(
        controller: &std::sync::Arc<super::Controller>,
        waiting: &tokio::task::JoinHandle<()>,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            while controller.stuck_drain().is_none() && !waiting.is_finished() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the wait says that it goes on");
    }

    /// KR-REQ-24.15: a refusal that rises returns only when every write to the pairing records
    /// that was under way has ended. An owner confirmation reads the refusal inside its write, so
    /// one that read it before it rose has been committed by the time the rise returns, and one
    /// that begins after reads it raised: no confirmation is spent under a standing that a raise
    /// that has returned took away. The write is held open here on a handle beside the daemon's, as
    /// the network's rows are, and the wait's connection gives up on the lock at once whenever it
    /// is asked, as it does when the database's busy timeout has run out: the wait has asked more
    /// times than any bound on its asks would allow, and has not returned, and it returns once the
    /// write has ended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusal_that_rises_waits_for_a_write_to_the_pairing_records_that_is_under_way() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::{DrainWhy, LockProbe, StuckDrain};
        use crate::service::a_transfer_left_unanswered::daemon;

        /// How many times the wait's connection has been told the database is busy.
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        fn busy(_: i32) -> bool {
            BUSY.fetch_add(1, Ordering::SeqCst);
            false
        }
        /// More asks than a bound of a dozen would allow.
        const MANY_ASKS: usize = 30;

        let (temp, controller) = daemon().await;
        let (go, write) = a_write_held_open(&temp, &controller);
        let path = temp.environment().registry_database();
        let waiting = waiting(
            &controller,
            std::sync::Arc::new(move || {
                let mut probe = LockProbe::open(&path)?;
                probe
                    .connection()
                    .busy_handler(Some(busy))
                    .expect("the wait's connection gives up on a held lock at once");
                probe.write_lock_is_free()
            }),
        )
        .await;
        assert!(
            controller.remote_refusal().standing().is_some(),
            "the refusal stands"
        );
        while BUSY.load(Ordering::SeqCst) < MANY_ASKS && !waiting.is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(
            !waiting.is_finished(),
            "the rise has not returned while a write is under way, however many times it asked"
        );
        assert!(
            matches!(
                controller.stuck_drain(),
                Some(StuckDrain {
                    why: DrainWhy::Held,
                    ..
                })
            ),
            "and it says that a write holds the lock"
        );

        go.send(()).expect("the write goes on");
        write
            .join()
            .expect("the write ends")
            .expect("the write commits");
        waiting
            .await
            .expect("the rise returns once the write has ended");
        assert!(
            controller.stuck_drain().is_none(),
            "a wait that has ended is no longer said to go on"
        );
    }

    /// KR-REQ-24.15: a refusal that rises waits for an ask the database does not answer as it waits
    /// for a write, and says that the wait goes on once an ask has gone past the database's busy
    /// timeout without an answer, without saying that a write holds the lock. The ask is parked
    /// here, in the busy handler of the connection it is made on, while a write holds the lock. The
    /// wait ends when the write does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wait_held_up_by_a_user_of_the_pairing_records_handle_is_said_to_go_on() {
        use super::{DrainWhy, LockProbe, StuckDrain};
        use crate::service::a_transfer_left_unanswered::daemon;

        /// What parks the first ask: it takes the receiver and waits for the case to let it go.
        static PARK: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
            std::sync::Mutex::new(None);
        fn parked(_: i32) -> bool {
            let parking = PARK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(parking) = parking {
                let _ = parking.recv();
            }
            false
        }

        let (temp, controller) = daemon().await;
        let (go, write) = a_write_held_open(&temp, &controller);
        let (let_go, parking) = std::sync::mpsc::channel::<()>();
        *PARK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parking);
        let path = temp.environment().registry_database();
        let waiting = waiting(
            &controller,
            std::sync::Arc::new(move || {
                let mut probe = LockProbe::open(&path)?;
                probe
                    .connection()
                    .busy_handler(Some(parked))
                    .expect("the first ask is parked");
                probe.write_lock_is_free()
            }),
        )
        .await;
        until_the_wait_says_it_goes_on(&controller, &waiting).await;
        assert!(
            !waiting.is_finished(),
            "the rise has not returned while the ask is not answered"
        );
        assert!(
            matches!(
                controller.stuck_drain(),
                Some(StuckDrain {
                    why: DrainWhy::Unanswered,
                    ..
                })
            ),
            "and it says that the wait goes on, and that the ask is not answered"
        );

        let_go.send(()).expect("the ask is let go");
        go.send(()).expect("the write goes on");
        write
            .join()
            .expect("the write ends")
            .expect("the write commits");
        waiting.await.expect("the rise returns once the write ends");
        assert!(controller.stuck_drain().is_none());
    }

    /// KR-REQ-24.15: a refusal that rises waits when the registry cannot take a write for a reason
    /// other than another write, asks again after a pause, and says that the wait goes on and why.
    /// A transaction left open on the wait's own connection is such a failure: the connection cannot
    /// begin another. The wait ends when the transaction does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wait_for_a_registry_that_cannot_take_a_write_asks_again_and_says_why() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use super::{DrainWhy, LockProbe, StuckDrain};
        use crate::service::a_transfer_left_unanswered::daemon;

        /// Whether the ask leaves a transaction open on its connection.
        static LEFT_OPEN: AtomicBool = AtomicBool::new(true);

        let (temp, controller) = daemon().await;
        let path = temp.environment().registry_database();
        let waiting = waiting(
            &controller,
            std::sync::Arc::new(move || {
                let mut probe = LockProbe::open(&path)?;
                if LEFT_OPEN.load(Ordering::SeqCst) {
                    probe
                        .connection()
                        .execute_batch("BEGIN")
                        .expect("a transaction is left open");
                }
                probe.write_lock_is_free()
            }),
        )
        .await;
        until_the_wait_says_it_goes_on(&controller, &waiting).await;
        assert!(
            !waiting.is_finished(),
            "the rise has not returned while the registry cannot take a write"
        );
        assert!(
            matches!(
                controller.stuck_drain(),
                Some(StuckDrain {
                    why: DrainWhy::Failed(_),
                    ..
                })
            ),
            "and it says that the registry could not take the write"
        );

        LEFT_OPEN.store(false, Ordering::SeqCst);
        waiting
            .await
            .expect("the rise returns once the registry takes a write");
        assert!(controller.stuck_drain().is_none());
    }

    /// KR-REQ-24.15: the wait of a refusal that rises asks on a connection of its own, and does not
    /// share the daemon's handle on the pairing records with the users of that handle. A user holds
    /// the handle here for as long as the case lets it, and no write is under way: the wait ends,
    /// where a wait that asked through the handle would wait for the user, and so would every other
    /// user of the handle wait for the wait while a write holds the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wait_for_the_registry_is_not_held_up_by_a_user_of_the_daemons_handle() {
        use crate::service::a_transfer_left_unanswered::daemon;

        let (_temp, controller) = daemon().await;
        let devices = std::sync::Arc::clone(controller.devices());
        let (inside, holding) = tokio::sync::oneshot::channel();
        let (go, held_open) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            devices.with(|_| {
                inside.send(()).expect("the case waits for the handle");
                held_open.recv().expect("the case lets the handle go");
                Ok(())
            })
        });
        holding.await.expect("the handle is held");

        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            controller.wait_for_the_confirmations_being_spent(),
        )
        .await
        .expect("the wait ends while a user holds the daemon's handle");
        assert!(controller.stuck_drain().is_none());

        go.send(()).expect("the handle goes");
        holder
            .join()
            .expect("the holder ends")
            .expect("the handle is let go");
    }

    /// KR-REQ-24.15: a wait keeps the time of its first failed attempt, and a reason that replaces
    /// another has a time of its own, so that what `kr doctor` says of how long the reason that
    /// stands now has stood is not the age of the wait.
    #[test]
    fn a_reason_that_replaces_another_has_its_own_time() {
        use super::{DrainWhy, StuckDrain};

        let held = StuckDrain::found(None, DrainWhy::Held, 1_000);
        assert_eq!((held.since_ms, held.why_since_ms), (1_000, 1_000));
        let still_held = StuckDrain::found(Some(held), DrainWhy::Held, 9_000);
        assert_eq!(
            (still_held.since_ms, still_held.why_since_ms),
            (1_000, 1_000),
            "the same reason keeps its time"
        );
        let failed = StuckDrain::found(
            Some(still_held),
            DrainWhy::Failed("the disk is full"),
            600_000,
        );
        assert_eq!(
            (failed.since_ms, failed.why_since_ms),
            (1_000, 600_000),
            "the wait keeps its first time, and the new reason has its own"
        );
    }

    /// KR-REQ-24.15: the feed's removal of this host rises at once while a write to the pairing
    /// records is held. The carrier raises it and ends the links it reaches without the wait that
    /// the two refusals on every remote grant make, and a registry that cannot take a write does
    /// not keep the grants that rest on the feed from being refused. Another handle holds a write
    /// here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_removal_of_the_host_rises_at_once_while_a_write_to_the_pairing_records_is_held() {
        use crate::service::a_transfer_left_unanswered::daemon;
        use crate::service::net::devices::DeviceDirectory;

        let (temp, controller) = daemon().await;
        let beside = DeviceDirectory::open_beside(
            temp.environment().registry_database(),
            controller.devices(),
        )
        .expect("a second handle on the registry");
        let (inside, under_way) = tokio::sync::oneshot::channel();
        let (go, held_open) = std::sync::mpsc::channel::<()>();
        let write = std::thread::spawn(move || {
            beside.transaction(|_| {
                inside.send(()).expect("the case waits for the write");
                held_open.recv().expect("the case lets the write go on");
                Ok(())
            })
        });
        under_way.await.expect("the write is under way");

        let refusing = tokio::spawn({
            let controller = std::sync::Arc::clone(&controller);
            async move { controller.refuse_the_grants_that_rest_on_the_feed().await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            while !refusing.is_finished() && controller.stuck_drain().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the removal rises or the wait says it goes on");
        assert!(
            controller.stuck_drain().is_none(),
            "the removal made no wait for the registry"
        );
        refusing.await.expect("the removal has risen");
        assert!(
            controller.policy().feed_removed(),
            "and the grants that rest on the feed are refused"
        );

        go.send(()).expect("the write goes on");
        write
            .join()
            .expect("the write ends")
            .expect("the write commits");
    }

    /// KR-REQ-24.15: a start that restores the feed's removal waits for nothing. No endpoint is
    /// bound yet, so no confirmation can be under way, and a registry that cannot take a write
    /// does not keep the start from finishing: the grants that rest on the feed are refused at
    /// once and the wait for writes is not made. Another handle holds a write here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_that_restores_the_removal_does_not_wait_for_a_write_to_the_pairing_records() {
        use kr_protocol::scalars::{Nullable, TimestampMs};

        use super::StoredRemoval;
        use crate::service::a_transfer_left_unanswered::daemon;
        use crate::service::net::devices::DeviceDirectory;

        let (temp, controller) = daemon().await;
        controller
            .sharing()
            .grants()
            .store_feed_removal(&StoredRemoval {
                origin: Nullable::some("https://feed.example".to_owned()),
                at_ms: TimestampMs::new(1),
                notice: 1,
            })
            .expect("a removal is stored");
        let beside = DeviceDirectory::open_beside(
            temp.environment().registry_database(),
            controller.devices(),
        )
        .expect("a second handle on the registry");
        let (inside, under_way) = tokio::sync::oneshot::channel();
        let (go, held_open) = std::sync::mpsc::channel::<()>();
        let write = std::thread::spawn(move || {
            beside.transaction(|_| {
                inside.send(()).expect("the case waits for the write");
                held_open.recv().expect("the case lets the write go on");
                Ok(())
            })
        });
        under_way.await.expect("the write is under way");

        let starting = tokio::spawn({
            let controller = std::sync::Arc::clone(&controller);
            async move {
                let declared = crate::config::declared::Declared {
                    authority: kr_protocol::hostinfo::configuration::AuthoritySelection {
                        origin: Some("https://feed.example".to_owned()).into(),
                    },
                    ..crate::config::declared::Declared::default()
                };
                controller.authority_feed_at_start(&declared, false).await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            while !starting.is_finished() && controller.stuck_drain().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the start ends or the wait says it goes on");
        assert!(
            controller.stuck_drain().is_none(),
            "the start made no wait for the registry"
        );
        assert!(
            starting
                .await
                .expect("the start ends")
                .expect("the start reads"),
            "the start restored the removal"
        );
        assert!(
            controller.policy().feed_removed(),
            "and the grants that rest on the feed are refused"
        );

        go.send(()).expect("the write goes on");
        write
            .join()
            .expect("the write ends")
            .expect("the write commits");
    }
}
