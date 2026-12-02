//! Where the host keeps its grants, and how revoking one revokes its descendants.
//!
//! The durable shape is one row per grant: the grant itself as canonical bytes, its parent, the
//! session it shares, when it was issued and, once it is revoked, when and because of which
//! ancestor. The parent column is what makes section 10's cascade a property of the store rather
//! than a loop somebody has to remember to write: "Each grant names its parent; revoking a parent
//! revokes descendants."
//!
//! Everything that reads and then writes does both inside one immediate transaction, under the
//! store's own lock. One daemon owns an environment, but a daemon runs many tasks: without the
//! transaction a child grant could be written between a revocation reading its subtree and
//! updating it, and escape the cascade entirely. The lock alone is not enough either, because a
//! crash part way through the update loop would leave a subtree half revoked.
//!
//! Two things the cascade has to get right, and both are tested:
//!
//! * **It reaches the whole subtree, not the children.** A grant delegated from a delegation is
//!   still a descendant.
//! * **It terminates.** A row whose parent is itself, or a pair that name each other, cannot be
//!   written through [`GrantDirectory::issue`] because a parent must already exist and a grant's
//!   identity is new. The walk still carries a visited set, because a store is a file and a file
//!   can be edited by something that is not this code, and an authority store that could be made
//!   to spin by a hand-written row would be a way to stop revocations working.
//!
//! The directory opens the daemon's own registry database, the way the device directory does, so
//! a grant and the device that holds it are in one file and one backup.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};

use kr_protocol::error::{CodeReading, ErrorCode};
use kr_protocol::grant::{Grant, GrantExpiry};
use kr_protocol::ids::InvitationId;
use kr_protocol::ids::{ActionId, ActorId, DeviceId, GrantId, SessionId};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs};
use kr_protocol::sharing::{
    GrantRedeemResult, GrantState, GrantSummary, InvitationPreview, InvitationState,
};

use crate::sharing::invitation::{InvitationRecord, state_of};

use super::durable::{StoredFeed, StoredPolicy};
use super::policy::{Bound, UtcFloor};
use crate::service::net::lifetimes::Anchored;

use crate::error::{ControllerError, DamageClass, Result};

/// The columns every select of a grant reads, first and in this order, from the table aliased `g`.
macro_rules! grant_columns {
    () => {
        "g.grant, g.session_id, g.issued_at_ms, g.revoked_at_ms, g.revoked_by_parent, \
         g.activated_at_ms, g.grant_id, g.recipient_device_id AS g_recipient, \
         g.parent_grant_id AS g_parent"
    };
}

/// One grant as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRecord {
    /// The grant itself.
    pub grant: Grant,
    /// The session it shares, when it shares one.
    pub session_id: Option<SessionId>,
    /// When it was issued, in UTC milliseconds.
    pub issued_at_ms: u64,
    /// When its invitation was redeemed, when it has been.
    ///
    /// A grant with no activation is a **proposal**: it is written down, its issuer's authority has
    /// been checked against it, and it authorises nothing until the device it names redeems the
    /// invitation that carries it. Section 25's "invitations are single-use" is that redemption, and
    /// a grant that was live before anybody redeemed it would make the word meaningless.
    pub activated_at_ms: Option<u64>,
    /// When it was revoked, when it has been.
    pub revoked_at_ms: Option<u64>,
    /// The ancestor whose revocation revoked it, when it was revoked as a descendant.
    pub revoked_by_parent: Option<GrantId>,
}

impl GrantRecord {
    /// Returns true when this grant's invitation has been redeemed.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.activated_at_ms.is_some()
    }

    /// Where this grant stands, given whether it has run out.
    ///
    /// Whether it has run out is not this record's to say: it is decided on both of the grant's
    /// deadlines and the end on record ([`GrantDirectory::lapsed`]), and the caller passes the
    /// answer in.
    ///
    /// A proposal nobody has redeemed reads as `Pending`: it is not active, and calling it expired
    /// or revoked would be saying something untrue about why it authorises nothing.
    #[must_use]
    pub const fn state(&self, expired: bool) -> GrantState {
        if self.revoked_at_ms.is_some() {
            GrantState::Revoked
        } else if expired {
            // Expiry comes before pending. A proposal whose deadline has passed is finished, and
            // reporting it as still waiting for somebody would be an invitation list that never
            // shrinks.
            GrantState::Expired
        } else if self.is_active() {
            GrantState::Active
        } else {
            GrantState::Pending
        }
    }

    /// The wire summary of this record, standing as `state` says ([`Self::state`]).
    #[must_use]
    pub fn summary(&self, state: GrantState) -> GrantSummary {
        GrantSummary {
            grant: self.grant.clone(),
            state,
            revoked_at_ms: Nullable(self.revoked_at_ms.map(TimestampMs::new)),
            revoked_by_parent: Nullable(self.revoked_by_parent),
            // The grant's own end. The host lowers it to the end of the recipient's pairing where
            // it lists, because the pairing is in the device directory and not here.
            ends_at_ms: Nullable(match self.grant.expiry {
                GrantExpiry::At { expires_at_ms } => Some(expires_at_ms),
                GrantExpiry::Never => None,
            }),
        }
    }
}

/// One open invitation as the store holds it for the device it names: the invitation's identity
/// and issue time, and the grant that redeeming it activates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferRecord {
    /// The invitation.
    pub invitation_id: InvitationId,
    /// When it was issued, in UTC milliseconds.
    pub issued_at_ms: u64,
    /// The grant it carries.
    pub grant: GrantRecord,
}

/// What a claim on one action found.
///
/// The attempt that writes an action's claim is the one attempt that may ever perform it. Section
/// 9 never dispatches an identifier again because its receipt is incomplete, so no later attempt
/// takes a claim over, however old it is: an attempt that is still running is not known to have
/// stopped, and one that did stop may already have reached its effect.
#[derive(Debug)]
pub enum ActionClaim {
    /// This attempt wrote the claim, and holds it for as long as `hold` lives.
    Claimed {
        /// This attempt's hold, which the result is recorded under.
        hold: ClaimHold,
    },
    /// Another attempt wrote it first, and this is what the store holds about the action.
    Recorded(ActionRecord),
}

/// What this host holds about one action whose claim an attempt wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionRecord {
    /// The attempt that claimed it is still running in this daemon, or ended with its store
    /// unable to say whether it wrote what it was claimed for ([`ClaimHold::doubt`]).
    ///
    /// A second request under the identifier is told so rather than performing the action again:
    /// two `grant.revoke` calls that both ran would advance the revision twice and fence the host
    /// twice for one withdrawal, and two voice starts would be two metered calls.
    InFlight,
    /// The action happened, and this is what it produced.
    Answered {
        /// The encoded result.
        result: Vec<u8>,
        /// What the entries of a revocation's result read, kept with it in one write, when the
        /// action kept that. Nothing for any other action, and for a revocation whose result was
        /// kept without it.
        reads: Option<Vec<u8>>,
    },
    /// The action was refused, and this is the refusal it was given.
    Refused {
        /// The refusal's code.
        code: ErrorCode,
        /// What the refusal said.
        detail: String,
    },
    /// The attempt that claimed it ended without recording what it did: this daemon stopped, or
    /// the attempt's task ended, in between.
    ///
    /// It is never performed again. What it did is whatever this host's own records prove, and
    /// otherwise not known.
    Unfinished,
}

/// One claim's key: the actor, and the action as its sixteen bytes.
type ClaimKey = (String, [u8; 16]);

/// What a running `grant.create` shares, and with whom: the subject two shares of one actor have in
/// common when a later one would repeat an earlier one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareSubject {
    /// The session the share is of.
    pub session_id: SessionId,
    /// The device the share is to.
    pub recipient_device_id: DeviceId,
}

/// What this daemon knows of one running attempt.
#[derive(Debug, Default)]
struct LiveClaim {
    /// What the attempt shares, when it is a `grant.create`: a fresh share of the same subject by
    /// the same actor is refused while this entry stands.
    subject: Option<ShareSubject>,
    /// Whether the attempt ended without it being known whether its share was written, so that the
    /// entry stands until this process ends ([`ClaimHold::doubt`]).
    doubtful: bool,
}

/// The claims whose attempts are running in this daemon, and those that ended doubtful.
///
/// In memory, because it describes this process: a claim written by a daemon that has since
/// stopped belongs to an attempt that stopped with it.
#[derive(Debug, Default)]
struct LiveClaims(std::sync::Mutex<BTreeMap<ClaimKey, LiveClaim>>);

impl LiveClaims {
    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<ClaimKey, LiveClaim>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// An attempt's hold on the claim it wrote, for as long as the attempt runs.
///
/// The hold is what tells a retry that the attempt is still running rather than ended, and it is
/// released when it is dropped, however the attempt ends: it returned, it failed, its task was
/// dropped part way through, or it panicked. The one exception is a hold marked by
/// [`Self::doubt`], which stands until this daemon stops. Its result is recorded under it, so only
/// the attempt that claimed an action records what the action did. Record before dropping it: a
/// retry that finds neither a hold nor a result reads the action as unfinished.
#[derive(Debug)]
#[must_use = "a claim is released when its hold is dropped, unless it was doubted"]
pub struct ClaimHold {
    live: Arc<LiveClaims>,
    key: ClaimKey,
    /// What the entries of the result this attempt is making read, to be kept with the result in
    /// the one write that keeps it. Filled once.
    reads: std::sync::OnceLock<Vec<u8>>,
}

impl ClaimHold {
    /// Sets what the entries of the result read, to be kept with it. Only the first is kept, and
    /// the answer is whether this was it.
    pub(crate) fn keep_reads(&self, record: Vec<u8>) -> bool {
        self.reads.set(record).is_ok()
    }

    /// Keeps this attempt's entry for as long as this daemon runs, however the attempt ends.
    ///
    /// For an attempt that ended after it may have written what it was claimed for, and whose
    /// store could not give a complete record of it: a share whose transaction failed after it
    /// began, or whose result could not be kept. Such an attempt is not known to have ended
    /// without its effect, so it is still read as running, and the subject it holds stays held,
    /// until a restart reads the store as it stands.
    pub fn doubt(&self) {
        if let Some(entry) = self.live.held().get_mut(&self.key) {
            entry.doubtful = true;
        }
    }
}

impl Drop for ClaimHold {
    fn drop(&mut self) {
        let mut live = self.live.held();
        if live.get(&self.key).is_some_and(|entry| entry.doubtful) {
            return;
        }
        live.remove(&self.key);
    }
}

/// How many grants one delegation tree may hold that are not revoked or are revoked with their
/// fence still owed, proposals included.
///
/// A revocation reaches at most one tree, and what it reaches is told to each worker by name in
/// one notice, which holds at most this many names ([`kr_protocol::worker::MAX_REVISION_REACH_NAMES`],
/// the most one list of a control frame carries). So a tree that cannot grow past it is a tree
/// whose revocation is always told exactly, to the grant, and one device's revocation of its own
/// subtree can never need the fence of the whole host. A grant that would be the next one is
/// refused when it is created and again when it is redeemed.
pub const MAX_GRANTS_PER_TREE: usize = kr_protocol::worker::MAX_REVISION_REACH_NAMES;

/// The event kept when exclusive management is turned off: how the owner confirmed it and the
/// organisations the host was enrolled in, written with the policy that turned it off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExclusiveEnding {
    /// How the owner's confirmation reached this host.
    pub channel: kr_protocol::pairing::ConfirmationChannel,
    /// The organisations the host was enrolled in.
    pub organisation_ids: kr_protocol::scalars::CanonicalSet<kr_protocol::ids::OrganisationId>,
}

/// Whether the stored policy of this host says that it is exclusively organisation-managed, read
/// through `connection`: a caller inside a transaction on this file reads the flag from the
/// snapshot it writes under, with no lock of the policy taken. A host with no stored policy is not.
///
/// # Errors
///
/// Returns a storage error when the row cannot be read or does not decode.
pub fn the_host_is_exclusive(connection: &Connection) -> Result<bool> {
    let held: Option<Vec<u8>> = connection
        .query_row(
            "SELECT value FROM host_authority WHERE key = 'policy'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(ControllerError::registry)?;
    let Some(bytes) = held else {
        return Ok(false);
    };
    let policy: StoredPolicy = kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    Ok(policy.exclusively_managed)
}

/// Whether a paired device in this file can confirm for an exclusively organisation-managed host
/// that no lease serves: one whose grant carries host management, never expires, requires no
/// organisation and reaches this host's environment.
///
/// The grant is the one a request is decided on, narrowed by the rights `ceiling` this host's
/// configuration names, so a device whose host management the configuration removed is not one that
/// can recover the host, here or at the door.
///
/// The rows are read through `connection`, so a caller inside a transaction on this file reads the
/// devices from the snapshot it writes under.
///
/// # Errors
///
/// Returns a storage error when the rows cannot be read.
pub fn an_owner_device_can_recover(
    connection: &Connection,
    environment_id: kr_protocol::ids::EnvironmentId,
    ceiling: Option<&kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>>,
) -> Result<bool> {
    let mut statement = connection
        .prepare(
            "SELECT grant FROM network_devices
              WHERE revoked_at_ms IS NULL AND expired_at_ms IS NULL",
        )
        .map_err(ControllerError::registry)?;
    let grants = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(ControllerError::registry)?;
    Ok(grants.iter().any(|stored| {
        kr_cbor::from_canonical_slice::<Grant>(stored, &kr_cbor::Limits::DEFAULT).is_ok_and(
            |grant| {
                can_recover(
                    &ceiling.map_or_else(
                        || grant.clone(),
                        |ceiling| crate::config::ceilings::narrowed_by(&grant, ceiling),
                    ),
                    environment_id,
                )
            },
        )
    }))
}

/// Whether `grant`, as a decision sees it, is one an exclusively organisation-managed host can be
/// recovered with when no lease serves: the host's own management, with no end, answering to no
/// organisation, reaching this environment.
///
/// A decision sees the grant narrowed by the rights ceiling in force, which a caller outside a
/// decision applies first ([`crate::config::ceilings::narrowed_by`]).
#[must_use]
pub fn can_recover(grant: &Grant, environment_id: kr_protocol::ids::EnvironmentId) -> bool {
    grant.permits(kr_protocol::rights::ActionRight::HostManage)
        && grant.expiry == GrantExpiry::Never
        && !grant.organisation.is_present()
        && grant.environment_selector.admits(environment_id)
}

/// The closes and prompts forwarded under voice grants that can still run at a worker.
#[derive(Debug, Default)]
struct HeldForwards {
    next: u64,
    held: BTreeMap<u64, GrantId>,
}

/// One close or prompt forwarded to a worker under a voice grant
/// ([`GrantDirectory::hold_forward`]), held for as long as it can still start at that worker.
///
/// While one is held, withdrawing the voice grant it was forwarded under owes a fence, because
/// the worker may not yet have refused it. It lets go when the worker has accepted the forward.
/// After any other end, a worker's refusal included, no worker is known not to be able to take it
/// up, so it is held until the deadline it was forwarded with has passed.
#[derive(Debug)]
#[must_use = "a forward is held until this is dropped"]
pub struct ForwardHold {
    forwards: Arc<std::sync::Mutex<HeldForwards>>,
    id: u64,
}

impl Drop for ForwardHold {
    fn drop(&mut self) {
        self.forwards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .remove(&self.id);
    }
}

/// What one revocation did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRevocation {
    /// The grant that was named.
    pub grant_id: GrantId,
    /// Every grant this revocation revoked: the named one and its descendants, in order.
    pub revoked: Vec<GrantId>,
    /// Every grant of the subtree that can still hold input at a worker: the live ones, expired or
    /// not, and one that was revoked at a moment a fence debt on disk was recorded at.
    ///
    /// A grant a concurrent revocation withdrew just before this one read the subtree is not in
    /// [`Self::revoked`], and its own change may not have reached its barrier yet, so a fence that
    /// named only what this call revoked would leave it out; its debt, written in the transaction
    /// that revoked it, is on disk until that barrier completes, which is what keeps it in here.
    /// One revoked whose fence is done is not. A grant that has run out stays in: the worker takes
    /// its lease at its own deadline on its own clock, and this host's clock is not the judge of
    /// whether that has passed. A proposal nobody redeemed has no holder and is not in here. A
    /// voice grant holds no input and is never in here, so a debt written only for a voice grant
    /// whose close or prompt can still run (see [`Self::debt`]) has nothing in this list.
    pub reached: Vec<GrantId>,
    /// The grants of [`Self::reached`] that carry `terminal.input` or `terminal.geometry`: the only
    /// ones an input lease or the size of a session can be held under, so the only ones a worker
    /// has to be told.
    pub reached_holding_leases: BTreeSet<GrantId>,
    /// The devices that held what this call revoked, which is what a revocation has to fence.
    pub devices: BTreeSet<DeviceId>,
    /// The sessions those grants covered, which is what a revocation has to close subscriptions
    /// for. Empty when a revoked grant covered every session.
    pub sessions: BTreeSet<SessionId>,
    /// True when one of the revoked grants covered every session, so the fence is not narrowed by
    /// the session list.
    pub covers_every_session: bool,
    /// The debt this revocation wrote in the transaction that revoked, when it withdrew live
    /// authority a worker can hold work under (every grant but a voice grant, and a voice grant
    /// while a close or prompt forwarded under it can still run at a worker), or when it found a
    /// voice grant an earlier change had withdrawn with such a forward still on its way: one row
    /// for the whole change, retired only by a barrier that follows it.
    pub debt: Option<DebtId>,
    /// True when a row that cannot be read and names no grant was marked revoked, so the fence has
    /// no names to give and reaches every connection.
    pub reaches_every_connection: bool,
    /// How many rows that cannot be read this call marked revoked.
    pub marked: u32,
    /// How many readable grants that trace to no root this call revoked.
    pub withdrawn_unplaced: u32,
}

impl GrantRevocation {
    /// A revocation that withdrew nothing, for `grant_id`.
    #[must_use]
    pub fn empty(grant_id: GrantId) -> Self {
        Self {
            grant_id,
            revoked: Vec::new(),
            reached: Vec::new(),
            reached_holding_leases: BTreeSet::new(),
            devices: BTreeSet::new(),
            sessions: BTreeSet::new(),
            covers_every_session: false,
            debt: None,
            reaches_every_connection: false,
            marked: 0,
            withdrawn_unplaced: 0,
        }
    }
}

/// The identity of one restrictive change's fence debt.
///
/// Drawn fresh for every change, so no two changes share a row and nothing can absorb one debt
/// into another: a debt is retired only by a barrier whose revision advanced after its own
/// restriction took effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DebtId(kr_protocol::scalars::Uuid);

impl DebtId {
    /// A fresh identity.
    #[must_use]
    pub fn fresh() -> Self {
        Self(kr_ipc::new_uuid())
    }

    /// The identity's bytes, as the row keys it.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }
}

impl core::fmt::Display for DebtId {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, formatter)
    }
}

/// The host's grants.
#[derive(Debug)]
pub struct GrantDirectory {
    connection: std::sync::Mutex<Connection>,
    /// The action claims whose attempts are running in this daemon.
    live: Arc<LiveClaims>,
    /// The closes and prompts forwarded to a worker under a voice grant that can still run there
    /// ([`Self::hold_forward`]).
    forwards: Arc<std::sync::Mutex<HeldForwards>>,
    /// This host's clocks and every grant's anchor, once the daemon has bound them
    /// ([`Self::bind_host_clock`]).
    host_clock: std::sync::OnceLock<HostClock>,
    /// Where the policy this host last wrote is kept beside the registry
    /// ([`super::mirror`]), when the directory is a file's.
    mirror: Option<std::path::PathBuf>,
    /// The highest sequence the mirror holds, and the lock its writes are made under, so the two
    /// of them that race leave the newer one.
    mirrored: std::sync::Mutex<u64>,
    /// Whether the last write of the copy failed, so that a lasting failure is reported once and
    /// not at every write.
    mirror_failing: std::sync::atomic::AtomicBool,
    /// Whether [`Self::stored_policy`] found the mirror there and could not read it, so that a
    /// registry put back to an earlier state was not noticed. A start reads it.
    mirror_unreadable: std::sync::atomic::AtomicBool,
    /// Where this host's own tests stop a delegation, a redemption or a transfer once it has
    /// anchored its grant and before it takes the store's transaction. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    before_effect: crate::attention::Pause,
    /// Where this host's own tests stop a close or a prompt on its way to being held
    /// ([`Self::hold_forward`]), before it takes the store's lock. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    before_a_forward_is_held: crate::attention::Pause,
}

/// This host's clocks as the daemon binds them to the store ([`GrantDirectory::bind_host_clock`]).
#[derive(Clone, Debug)]
pub struct HostClock {
    /// The clock floor every decision on this host stands on.
    pub floor: Arc<UtcFloor>,
    /// The daemon's wall clock.
    pub wall: crate::service::WallClock,
    /// Every grant's anchor in this boot, on the daemon's continuous clock.
    pub lifetimes: Arc<crate::service::net::lifetimes::GrantLifetimes>,
}

impl GrantDirectory {
    /// Opens the directory in the daemon's registry database, creating its table.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be opened or migrated.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let connection = kr_flush::release::open_connection(path.as_ref(), None)
            .map_err(|error| ControllerError::registry(kr_flush::release::describe(&error)))?;
        let mut directory = Self::prepare(connection)?;
        directory.mirror = Some(super::mirror::file_beside(path.as_ref()));
        Ok(directory)
    }

    /// Opens an in-memory directory, which is what a test uses.
    ///
    /// # Errors
    ///
    /// Returns an error when the table cannot be created.
    #[cfg(any(test, feature = "testing"))]
    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory().map_err(ControllerError::registry)?)
    }

    fn prepare(connection: Connection) -> Result<Self> {
        // The durability the rest of the daemon's state uses. A grant a crash lost would be a
        // device that cannot connect and no record of why; a revocation a crash lost would be
        // worse.
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(ControllerError::registry)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(ControllerError::registry)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(ControllerError::registry)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS grants (
                     grant_id          BLOB PRIMARY KEY NOT NULL,
                     parent_grant_id   BLOB,
                     recipient_device_id BLOB NOT NULL,
                     session_id        BLOB,
                     grant             BLOB NOT NULL,
                     issued_at_ms      INTEGER NOT NULL,
                     activated_at_ms   INTEGER,
                     revoked_at_ms     INTEGER,
                     revoked_by_parent BLOB,
                     expired_at_ms     INTEGER
                 );
                 CREATE INDEX IF NOT EXISTS grants_by_parent ON grants (parent_grant_id);
                 CREATE INDEX IF NOT EXISTS grants_by_device ON grants (recipient_device_id);
                 CREATE TABLE IF NOT EXISTS authority_receipts (
                     actor_id       TEXT NOT NULL,
                     action_id      BLOB NOT NULL,
                     payload_digest BLOB NOT NULL,
                     claimed_at_ms  INTEGER NOT NULL,
                     result         BLOB,
                     recorded_at_ms INTEGER,
                     refusal_code   TEXT,
                     refusal_detail TEXT,
                     withdrawn      BLOB,
                     reads          BLOB,
                     PRIMARY KEY (actor_id, action_id)
                 );
                 CREATE TABLE IF NOT EXISTS voice_delegations (
                     device_id     BLOB NOT NULL,
                     delegation_id TEXT NOT NULL,
                     action_id     BLOB NOT NULL,
                     spent_at_ms   INTEGER NOT NULL,
                     PRIMARY KEY (device_id, delegation_id)
                 );
                 CREATE TABLE IF NOT EXISTS host_authority (
                     key   TEXT PRIMARY KEY NOT NULL,
                     value BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS session_invitations (
                     invitation_id       BLOB PRIMARY KEY NOT NULL,
                     issuer_device_id    BLOB NOT NULL,
                     grant_id            BLOB NOT NULL,
                     recipient_device_id BLOB NOT NULL,
                     preview             BLOB NOT NULL,
                     state               TEXT NOT NULL,
                     redeemed_by         BLOB,
                     issued_at_ms        INTEGER NOT NULL,
                     expires_at_ms       INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS fence_debt (
                     debt_id        BLOB PRIMARY KEY NOT NULL,
                     covers         TEXT NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS grant_deadlines (
                     grant_id         BLOB PRIMARY KEY NOT NULL,
                     boot_value       BLOB NOT NULL,
                     deadline_boot_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS organisation_events (
                     sequence        INTEGER PRIMARY KEY NOT NULL,
                     organisation_id BLOB NOT NULL,
                     device_id       BLOB NOT NULL,
                     account_id      TEXT NOT NULL,
                     device_key      BLOB NOT NULL,
                     lease_digest    BLOB NOT NULL,
                     bound_at_ms     INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS exclusive_management_events (
                     sequence         INTEGER PRIMARY KEY AUTOINCREMENT,
                     at_ms            INTEGER NOT NULL,
                     channel          BLOB NOT NULL,
                     organisation_ids BLOB NOT NULL
                 );",
            )
            .map_err(ControllerError::registry)?;
        // The boots record and the start points are the registry's tables too. A grant is given
        // its start point in the transaction that writes it, so this store makes them as the
        // registry does.
        connection
            .execute_batch(crate::boots::BOOTS_SCHEMA)
            .map_err(ControllerError::registry)?;
        migrate_receipts(&connection)?;
        migrate_revocation_answers(&connection)?;
        migrate_delegation_answers(&connection)?;
        migrate_voice_barrier_answers(&connection)?;
        migrate_grants(&connection)?;
        migrate_policy(&connection)?;
        migrate_fence_debt(&connection)?;
        Ok(Self {
            connection: std::sync::Mutex::new(connection),
            live: Arc::new(LiveClaims::default()),
            forwards: Arc::new(std::sync::Mutex::new(HeldForwards::default())),
            host_clock: std::sync::OnceLock::new(),
            mirror: None,
            mirrored: std::sync::Mutex::new(0),
            mirror_failing: std::sync::atomic::AtomicBool::new(false),
            mirror_unreadable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            before_effect: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            before_a_forward_is_held: crate::attention::Pause::default(),
        })
    }

    /// Whether `expiry` has passed, for a caller that read the clock at `admitted_ms`, or the
    /// refusal when that cannot be answered now.
    ///
    /// Decided the way an effect in this store decides it ([`Self::bind_host_clock`]): at the later
    /// of the caller's reading and this host's clock now, under its floor, once the daemon has
    /// bound it. A lapse the floor on disk does not cover yet, and any bound that can pass while
    /// the floor is owed its record, is refused as unrecorded rather than answered.
    ///
    /// # Errors
    ///
    /// Returns a `STORAGE_UNAVAILABLE` refusal when the bound cannot be answered now.
    pub fn bound_passed(&self, expiry: GrantExpiry, admitted_ms: u64) -> Result<bool> {
        let bound = self.bound_at_effect(expiry, admitted_ms);
        if bound.answerable() {
            Ok(bound.passed)
        } else {
            Err(self.unanswerable(&bound))
        }
    }

    /// The refusal of an effect whose time bound `bound` could not be answered.
    ///
    /// A lapse the floor on disk does not cover yet is owed its record from here, so the daemon
    /// writes the floor it stood on before its next decision, and an effect asked for again once
    /// that record is down is refused as expired.
    fn unanswerable(&self, bound: &Bound) -> ControllerError {
        if bound.unproven {
            return crate::grants::continuity_lost();
        }
        if let Some(clock) = self.host_clock.get()
            && !bound.recorded
        {
            clock.floor.owe(bound.at_ms);
        }
        unrecorded()
    }

    /// Whether the floor on disk is at or after `expiry`, so that a grant that expires then has
    /// ended: the floor only rises, and a reading at or after an expiry proves it passed, whatever
    /// this boot's clock continuity or anchors say. A grant that never expires is not covered, and
    /// before the daemon binds its clocks there is no floor of this store's own.
    #[must_use]
    pub fn floor_on_disk_covers(&self, expiry: GrantExpiry) -> bool {
        let GrantExpiry::At { expires_at_ms } = expiry else {
            return false;
        };
        self.host_clock
            .get()
            .is_some_and(|clock| clock.floor.written() >= expires_at_ms.get())
    }

    /// Whether a stored grant has lapsed for an effect its caller decided at `admitted_ms`, on
    /// both of its deadlines, for a check made before the effect's own transaction.
    ///
    /// # Errors
    ///
    /// Returns `CLOCK_UNTRUSTED` when an expiring grant has no anchor in this boot and the clock
    /// cannot give it one, and a `STORAGE_UNAVAILABLE` refusal when its UTC bound cannot be answered
    /// now ([`Self::bound_passed`]).
    pub fn lapsed(&self, record: &GrantRecord, admitted_ms: u64) -> Result<bool> {
        let anchored = self.anchor_before_effect(record)?;
        let ran_out = std::cell::Cell::new(None);
        let lapsed = self.passed_at_effect(
            record.grant.grant_id,
            record.grant.expiry,
            admitted_ms,
            anchored,
            &ran_out,
        );
        self.settle_tombstones();
        // A lapse is an answer, so an end found on the continuous clock waits for its record as a
        // refusal does.
        if matches!(lapsed, Ok(true)) && self.tombstone_owed(ran_out.get()) {
            return Err(unrecorded());
        }
        lapsed
    }

    /// A stored grant's anchor in this boot, taken before an effect's transaction, because taking
    /// it can write to this store ([`GrantLifetimes::stored`]).
    ///
    /// `None` until the daemon binds its clocks: a store read by a test or a tool decides a bound
    /// in UTC alone, at its caller's reading.
    ///
    /// # Errors
    ///
    /// Returns `CLOCK_UNTRUSTED` when an expiring grant has no anchor in this boot and the clock
    /// cannot give it one: nothing proves such a grant in force, so the effect does not happen.
    ///
    /// [`GrantLifetimes::stored`]: crate::service::net::lifetimes::GrantLifetimes::stored
    fn anchor_before_effect(&self, record: &GrantRecord) -> Result<Option<Anchored>> {
        self.host_clock
            .get()
            .map(|clock| clock.lifetimes.stored(self, record))
            .transpose()
    }

    /// The anchor of the grant `record` delegates from, taken before the delegation's transaction.
    ///
    /// A parent this host does not hold when the delegation begins is refused here, whatever is
    /// written meanwhile: the transaction decides only a parent this read anchored.
    fn parent_anchor_before_effect(&self, record: &GrantRecord) -> Result<Option<Anchored>> {
        let Some(parent_grant_id) = record.grant.parent_grant_id.as_ref().copied() else {
            return Ok(None);
        };
        let parent =
            self.record(parent_grant_id)?
                .ok_or_else(|| ControllerError::PermissionDenied {
                    detail: "this grant names a parent this host does not hold".to_owned(),
                })?;
        self.anchor_before_effect(&parent)
    }

    /// Whether a stored grant's bound has passed at the effect, on both of its deadlines: its
    /// anchor on the continuous clock, taken before the transaction, against that clock now, and
    /// its expiry in UTC under the floor ([`Self::bound_passed`]).
    ///
    /// An end found on the continuous clock is owed the grant's tombstone, which is written once
    /// the transaction is over ([`Self::settle_tombstones`]).
    fn passed_at_effect(
        &self,
        grant_id: GrantId,
        expiry: GrantExpiry,
        admitted_ms: u64,
        anchored: Option<Anchored>,
        ran_out: &std::cell::Cell<Option<GrantId>>,
    ) -> Result<bool> {
        if self.lapsed_on_the_continuous_clock(grant_id, anchored) {
            ran_out.set(Some(grant_id));
            return Ok(true);
        }
        self.bound_passed(expiry, admitted_ms)
    }

    /// Whether a grant anchored as `anchored` has run out on the continuous clock now, owing its
    /// tombstone when it has.
    fn lapsed_on_the_continuous_clock(
        &self,
        grant_id: GrantId,
        anchored: Option<Anchored>,
    ) -> bool {
        let (Some(anchored), Some(clock)) = (anchored, self.host_clock.get()) else {
            return false;
        };
        if anchored.holds_at(clock.lifetimes.continuous_now()) {
            return false;
        }
        clock.lifetimes.owe_stored_expiry(grant_id);
        true
    }

    /// Writes down the tombstones an effect found owed, once its transaction is over and the
    /// store's connection is free.
    fn settle_tombstones(&self) {
        if let Some(clock) = self.host_clock.get() {
            clock.lifetimes.settle_stored(self);
        }
    }

    /// Whether the tombstone of the grant an effect found run out on the continuous clock is still
    /// owed to this store.
    fn tombstone_owed(&self, ran_out: Option<GrantId>) -> bool {
        ran_out
            .zip(self.host_clock.get())
            .is_some_and(|(grant_id, clock)| clock.lifetimes.stored_expiry_owed(grant_id))
    }

    /// Settles the tombstones an effect owes once its transaction is over, and answers a refusal
    /// that a grant's end on the continuous clock decided only once that end is on disk.
    ///
    /// Until then the refusal is `STORAGE_UNAVAILABLE`: a daemon started in a new boot, where this
    /// boot's anchor means nothing, could find the grant in force by UTC and decide the other way.
    fn after_effect<T>(&self, outcome: Result<T>, ran_out: Option<GrantId>) -> Result<T> {
        self.settle_tombstones();
        if outcome.is_err() && self.tombstone_owed(ran_out) {
            return Err(unrecorded());
        }
        outcome
    }

    /// Arms the pause a delegation, a redemption, a transfer, a change of the policy for an
    /// action or a presented membership lease stops at once it has done what it does before it
    /// takes the store's transaction.
    /// Returns the end that says the effect has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_effect(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_effect.arm()
    }

    /// Arms the pause a close or a prompt stops at when it is about to be held
    /// ([`Self::hold_forward`]), before it takes the store's lock. Returns the end that says it has
    /// arrived, and the end that lets it go. The pause fires once, and it blocks the thread it
    /// arrived on.
    #[cfg(feature = "testing")]
    pub fn pause_before_a_forward_is_held(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_a_forward_is_held.arm()
    }

    /// Binds this host's clocks and every grant's anchor, so a grant's time bound is decided at
    /// the moment of the effect that depends on it, on both of its deadlines.
    ///
    /// Until then a bound is decided in UTC at the reading its caller took, which is what a caller
    /// that keeps its own time wants: a test, or a tool reading a copy of the store. The daemon
    /// binds its clocks as it starts. From then on a delegation, a redemption and a transfer take
    /// the stored grant's anchor in this boot before their transaction, and inside it test the
    /// anchor against the continuous clock and the grant's expiry against the wall clock under the
    /// floor: a grant that runs out while the effect waits for the store's lock is found run out
    /// there, on either clock, and nothing that can expire is decided while the floor is owed its
    /// record ([`UtcFloor::bound`]). A second binding is ignored.
    pub fn bind_host_clock(&self, clock: HostClock) {
        let _ = self.host_clock.set(clock);
    }

    /// What `expiry` comes to at the effect, for a caller that decided it at `admitted_ms`.
    ///
    /// The later of the caller's reading and this host's clock now, under its floor, once the
    /// daemon has bound it; the caller's reading alone until then.
    fn bound_at_effect(&self, expiry: GrantExpiry, admitted_ms: u64) -> Bound {
        match self.host_clock.get() {
            Some(clock) => clock
                .floor
                .bound(expiry, admitted_ms.max(clock.wall.now_ms())),
            None => Bound {
                at_ms: admitted_ms,
                passed: !expiry.is_valid_at(admitted_ms),
                recorded: true,
                owed: false,
                unproven: false,
            },
        }
    }

    /// Makes every write wait up to `bound` for another writer to let the store go, in place of
    /// the five seconds it waits otherwise, for this host's own tests that hold the store for
    /// longer than a write would wait.
    #[cfg(test)]
    pub(crate) fn wait_for_storage_up_to(&self, bound: std::time::Duration) -> Result<()> {
        self.with(|connection| connection.busy_timeout(bound))
    }

    fn with<T>(&self, body: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        body(&connection).map_err(ControllerError::registry)
    }

    /// Runs one read-then-write sequence as a single immediate transaction.
    ///
    /// `Immediate` rather than the default deferred begin, so the write lock is taken before the
    /// first read rather than when the first write happens: a deferred transaction that read a
    /// subtree and then failed to upgrade would have to be retried, and retrying an authority
    /// change is exactly where a caller stops paying attention.
    ///
    /// The transaction rolls back when it is dropped, which covers the three ways a closure can
    /// end without committing: it returned an error, the commit itself failed, or it panicked.
    /// A connection left inside a transaction would hold this database's writer lock, and the
    /// registry and the device directory write to the same file.
    fn in_transaction<T>(&self, body: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transaction = rusqlite::Transaction::new_unchecked(
            &connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(ControllerError::registry)?;
        let value = body(&transaction)?;
        transaction.commit().map_err(ControllerError::registry)?;
        Ok(value)
    }

    /// Records a reading of the host's order counter in the row of the boot `boot` names, in a
    /// transaction of this store, as the host does while it runs: the highest reading kept for a
    /// boot is the one a later boot, or a restored copy, is compared with.
    ///
    /// Nothing else is written, and no start point is taken. The spoil's line is written to the log
    /// after the transaction has committed, when this call stored a spoil.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the write fails; nothing is recorded
    /// then, and the caller tries again at its next turn.
    pub fn observe_boot(&self, boot: &crate::boots::BootClock) -> Result<crate::boots::Observed> {
        let observed = self.in_transaction(|transaction| {
            crate::boots::Boots::observe(transaction, boot.clock(), boot.epoch())
        })?;
        observed.report();
        Ok(observed)
    }

    /// Gives this daemon's start to every grant that has no start point, and to every grant whose
    /// point is in a boot the host can no longer tell from another.
    ///
    /// `settled_ms` is the host's settled reading of UTC, taken **before** this call and outside
    /// any transaction: it takes the policy lock and may write through this store, and a
    /// transaction of this store cannot take either again. The counter is read here, after the
    /// write lock.
    ///
    /// One transaction does everything, in this order: it records a reading of the order counter
    /// for the boot; when the boot is one the host can no longer tell apart it stops there, and the
    /// spoil is all that is written; otherwise it deletes the points whose boot is spoiled, which is
    /// the one case where a grant's first point does not stand, and gives each active grant and
    /// each device that is not revoked, and has no point, the reading, with the wall moment
    /// `max(settled_ms, the grant's own bound)`: the grant began before this call, whatever the
    /// clock reads, and a bound later than the clock would otherwise be later than its own start.
    /// The bound is the one the grant's readers decide from: a grant with no history cursor reaches
    /// from the moment its invitation was redeemed, and a device's from the moment its pairing was
    /// committed. A revoked grant gets no point.
    ///
    /// `reached` is the set of sessions whose workers the host holds at this moment, taken by the
    /// caller before the transaction. A grant that names sessions is given a point only when every
    /// one of them is in it ([`points_for`]); it stays active and is withheld until a later start
    /// finds its worker.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when a statement fails; the transaction
    /// rolls back, no point is written or deleted, and the grants that had none have none still.
    pub fn start_points_at_start(
        &self,
        boot: &crate::boots::BootClock,
        settled_ms: u64,
        reached: &BTreeSet<SessionId>,
    ) -> Result<crate::boots::Observed> {
        let observed = self.in_transaction(|connection| {
            let (observed, point) =
                crate::attention::order::StartPoint::read(settled_ms, connection, boot)?;
            let Some(point) = point else {
                return Ok(observed);
            };
            connection
                .execute(
                    "DELETE FROM grant_starts
                      WHERE boot_epoch IN (SELECT boot_epoch FROM boots WHERE spoiled = 1)",
                    [],
                )
                .map_err(ControllerError::registry)?;
            let held: BTreeSet<Vec<u8>> = {
                let mut statement = connection
                    .prepare("SELECT grant_id FROM grant_starts")
                    .map_err(ControllerError::registry)?;
                statement
                    .query_map([], |row| row.get::<_, Vec<u8>>(0))
                    .map_err(ControllerError::registry)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(ControllerError::registry)?
            };
            // Each grant without a point, with the bound its readers decide from: a share's
            // reader already gives a grant with no history cursor the moment it was redeemed.
            let mut without: Vec<(Vec<u8>, u64)> = Vec::new();
            for record in scan_all(connection)?.readable {
                let key = record.grant.grant_id.get().as_bytes().to_vec();
                if record.is_active()
                    && record.revoked_at_ms.is_none()
                    && !held.contains(&key)
                    && points_for(&record.grant, reached)
                {
                    let bound = record
                        .grant
                        .history
                        .lower_bound_ms
                        .0
                        .map_or(0, TimestampMs::get);
                    without.push((key, bound));
                }
            }
            let has_devices: bool = connection
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master
                                     WHERE type = 'table' AND name = 'network_devices')",
                    [],
                    |row| row.get(0),
                )
                .map_err(ControllerError::registry)?;
            if has_devices {
                let mut statement = connection
                    .prepare(
                        "SELECT grant_id, grant, paired_at_ms FROM network_devices
                          WHERE revoked_at_ms IS NULL",
                    )
                    .map_err(ControllerError::registry)?;
                let devices: Vec<(Vec<u8>, Vec<u8>, i64)> = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .map_err(ControllerError::registry)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(ControllerError::registry)?;
                for (key, encoded, paired_at_ms) in devices {
                    if held.contains(&key) || without.iter().any(|(held, _)| *held == key) {
                        continue;
                    }
                    // A device row whose grant this build cannot read is left without a point.
                    if let Ok(grant) =
                        kr_cbor::from_canonical_slice::<Grant>(&encoded, &kr_cbor::Limits::DEFAULT)
                        && points_for(&grant, reached)
                    {
                        // The device's readers give a grant with no history cursor the moment
                        // the pairing was committed, so the point's moment is not below it.
                        let paired_at_ms = u64::try_from(paired_at_ms).unwrap_or_default();
                        let bound = grant
                            .history
                            .from_start(paired_at_ms)
                            .lower_bound_ms
                            .0
                            .map_or(0, TimestampMs::get);
                        without.push((key, bound));
                    }
                }
            }
            for (key, bound) in without {
                crate::attention::order::StartPoint {
                    wall_ms: settled_ms.max(bound),
                    ..point
                }
                .write(connection, &key)?;
            }
            Ok(observed)
        })?;
        observed.report();
        Ok(observed)
    }

    /// Writes a grant.
    ///
    /// A grant that names a parent is checked against that parent here, not only where it was
    /// composed: the parent has to exist, has to be live, and the child has to narrow it. Section
    /// 10 allows delegation to narrow and never to extend, and section 19 says delegation cannot
    /// grant rights the delegating actor lacks. Both are the same check, and this is where it is
    /// unavoidable.
    ///
    /// `still_admitted` is as [`Self::revoke`]: run inside the transaction, once this call holds the
    /// store's lock and has checked the parent, immediately before the grant is written. A caller
    /// with nothing to re-check passes `|| Ok(())`.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the identity is already in use,
    /// [`ControllerError::PermissionDenied`] when the parent is missing, revoked, expired, or is
    /// not narrowed by the child, and whatever `still_admitted` refuses with.
    pub fn issue(
        &self,
        record: &GrantRecord,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(&record.grant)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let parent_anchor = self.parent_anchor_before_effect(record)?;
        let ran_out = std::cell::Cell::new(None);
        // The parent check and the write are one transaction. Checking first and writing after
        // would prove the parent stood before the write rather than at it, and a revocation that
        // landed in between would leave a live child of a revoked parent. The caller's admission
        // is asked in the same place, for the same reason: the wait for the store's lock and the
        // parent read can each outlast it.
        let issued = self.in_transaction(|connection| {
            check_parent(connection, record, |parent, expiry, at| {
                self.passed_at_effect(parent, expiry, at, parent_anchor, &ran_out)
            })?;
            still_admitted()?;
            write_grant(connection, record, &encoded)
        });
        self.after_effect(issued, ran_out.get())
    }

    /// Writes a grant in place of the one it replaces, withdrawing that one and everything
    /// delegated from it, in one transaction.
    ///
    /// The replaced grant's subtree is read, `still_admitted` asked, the subtree withdrawn and the
    /// new grant written, all under one hold of the store. A write of the new grant that fails
    /// takes the withdrawal back with it, so nothing is left where the person had a grant and now
    /// has none, and a call running under the grant it replaced is not left running under a grant
    /// that is gone.
    ///
    /// What the withdrawal found it must fence is returned with it, and the debt it wrote is the
    /// caller's to publish once the transaction has committed ([`GrantRevocation::debt`]).
    ///
    /// # Errors
    ///
    /// As [`Self::issue`] and [`Self::revoke`], and nothing is changed when any of them is
    /// returned.
    pub fn replace(
        &self,
        replaced: Option<GrantId>,
        now_ms: u64,
        record: &GrantRecord,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<Option<GrantRevocation>> {
        let encoded = kr_cbor::to_canonical_vec(&record.grant)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let parent_anchor = self.parent_anchor_before_effect(record)?;
        let ran_out = std::cell::Cell::new(None);
        let replaced_in_one = self.in_transaction(|connection| {
            // Read first, then asked, then written, as a revocation is: the check is the last
            // thing before the first write.
            let subtree = replaced
                .map(|grant_id| Self::subtree_to_revoke(connection, grant_id))
                .transpose()?;
            check_parent(connection, record, |parent, expiry, at| {
                self.passed_at_effect(parent, expiry, at, parent_anchor, &ran_out)
            })?;
            still_admitted()?;
            let now_ms = next_moment(connection, now_ms)?;
            let revocation = match (replaced, subtree) {
                (Some(grant_id), Some(subtree)) => Some(Self::revoke_subtree(
                    connection,
                    grant_id,
                    &subtree,
                    now_ms,
                    &mut None,
                    &format!("the replacement of grant {grant_id}"),
                    &self.held_forwards(),
                )?),
                _ => None,
            };
            write_grant(connection, record, &encoded)?;
            Ok(revocation)
        });
        self.after_effect(replaced_in_one, ran_out.get())
    }

    /// Returns one grant's record, revoked or not.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    pub fn record(&self, grant_id: GrantId) -> Result<Option<GrantRecord>> {
        let key = grant_id.get().as_bytes().to_vec();
        let row: Option<Row> = self.with(|connection| {
            connection
                .query_row(
                    concat!(
                        "SELECT ",
                        grant_columns!(),
                        " FROM grants g WHERE grant_id = ?1"
                    ),
                    params![key],
                    |row| Ok(read_row(row)),
                )
                .optional()
        })?;
        row.transpose()
    }

    /// Every grants row, each read and judged once, for the host's doctor.
    ///
    /// # Errors
    ///
    /// Returns an error when the table cannot be read.
    pub(crate) fn scan(&self) -> Result<Scan> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scan_all(&connection)
    }

    /// Returns every grant, in identity order.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn records(&self) -> Result<Vec<GrantRecord>> {
        let rows: Vec<Row> = self.with(|connection| {
            let mut statement = connection.prepare(concat!(
                "SELECT ",
                grant_columns!(),
                " FROM grants g ORDER BY grant_id"
            ))?;
            let rows = statement
                .query_map([], |row| Ok(read_row(row)))?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            Ok(rows)
        })?;
        rows.into_iter().collect()
    }

    /// Returns every grant one device holds.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn records_for_device(&self, device_id: DeviceId) -> Result<Vec<GrantRecord>> {
        let key = device_id.get().as_bytes().to_vec();
        let rows: Vec<Row> = self.with(|connection| {
            let mut statement = connection.prepare(concat!(
                "SELECT ",
                grant_columns!(),
                " FROM grants g WHERE recipient_device_id = ?1 ORDER BY grant_id"
            ))?;
            let rows = statement
                .query_map(params![key], |row| Ok(read_row(row)))?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            Ok(rows)
        })?;
        rows.into_iter().collect()
    }

    /// Returns the open invitations that name `device_id`, with the grants they carry, in key
    /// order after `after`, at most `limit` of them.
    ///
    /// The key is the invitation's issue time and then its identity, and the database does both the
    /// ordering and the comparison, so identifiers have one order. The query reads the columns an
    /// offer needs and never the preview, which holds the text its issuer was shown. A grant
    /// already revoked is not an offer; whether one has run out is for the caller to decide on the
    /// host's clocks ([`Self::lapsed`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn offers_after(
        &self,
        device_id: DeviceId,
        after: Option<(u64, InvitationId)>,
        limit: usize,
    ) -> Result<Vec<OfferRecord>> {
        let device = device_id.get().as_bytes().to_vec();
        let (after_ms, after_id) = after.map_or((-1_i64, vec![0_u8; 16]), |(issued, id)| {
            (
                i64::try_from(issued).unwrap_or(i64::MAX),
                id.get().as_bytes().to_vec(),
            )
        });
        let rows: Vec<(Row, Option<Vec<u8>>, i64)> = self.with(|connection| {
            let mut statement = connection.prepare(concat!(
                "SELECT ",
                grant_columns!(),
                ", i.invitation_id AS i_invitation_id, i.issued_at_ms AS i_issued_at_ms
                 FROM session_invitations i JOIN grants g ON g.grant_id = i.grant_id
                 WHERE i.recipient_device_id = ?1 AND i.state = 'open'
                   AND g.revoked_at_ms IS NULL AND g.activated_at_ms IS NULL
                   AND (i.issued_at_ms > ?2 OR (i.issued_at_ms = ?2 AND i.invitation_id > ?3))
                 ORDER BY i.issued_at_ms, i.invitation_id
                 LIMIT ?4"
            ))?;
            let rows = statement
                .query_map(
                    params![
                        device,
                        after_ms,
                        after_id,
                        i64::try_from(limit).unwrap_or(i64::MAX)
                    ],
                    |row| {
                        Ok((
                            read_row(row),
                            row.get("i_invitation_id")?,
                            row.get("i_issued_at_ms")?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        rows.into_iter()
            .map(|(grant, invitation, issued)| {
                Ok(OfferRecord {
                    invitation_id: invitation
                        .as_deref()
                        .and_then(uuid_of)
                        .map(InvitationId::new)
                        .ok_or_else(|| {
                            ControllerError::InvalidArgument(
                                "an invitation row names no readable identity".to_owned(),
                            )
                        })?,
                    issued_at_ms: u64::try_from(issued).unwrap_or_default(),
                    grant: grant?,
                })
            })
            .collect()
    }

    /// Returns the active, unrevoked grants over a session that `device_id` holds, in key order
    /// after `after`, at most `limit` of them.
    ///
    /// The key is the grant's issue time and then its identity, ordered and compared by the
    /// database. Every row the database returns is returned, a voice grant (one that carries
    /// `voice.use`, which the voice coordinator selects for itself) included: leaving a row out
    /// after the limit was applied would make a page that is full look like the last one, so
    /// the caller leaves such a grant out as it reads on. Whether a grant has run out is for the
    /// caller to decide on the host's clocks ([`Self::lapsed`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn shares_after(
        &self,
        device_id: DeviceId,
        after: Option<(u64, GrantId)>,
        limit: usize,
    ) -> Result<Vec<GrantRecord>> {
        let device = device_id.get().as_bytes().to_vec();
        let (after_ms, after_id) = after.map_or((-1_i64, vec![0_u8; 16]), |(issued, id)| {
            (
                i64::try_from(issued).unwrap_or(i64::MAX),
                id.get().as_bytes().to_vec(),
            )
        });
        let rows: Vec<Row> = self.with(|connection| {
            let mut statement = connection.prepare(concat!(
                "SELECT ",
                grant_columns!(),
                " FROM grants g
                 WHERE recipient_device_id = ?1 AND session_id IS NOT NULL
                   AND activated_at_ms IS NOT NULL AND revoked_at_ms IS NULL
                   AND (issued_at_ms > ?2 OR (issued_at_ms = ?2 AND grant_id > ?3))
                 ORDER BY issued_at_ms, grant_id
                 LIMIT ?4"
            ))?;
            let rows = statement
                .query_map(
                    params![
                        device,
                        after_ms,
                        after_id,
                        i64::try_from(limit).unwrap_or(i64::MAX)
                    ],
                    |row| Ok(read_row(row)),
                )?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            Ok(rows)
        })?;
        rows.into_iter().collect()
    }

    /// Revokes a grant and every grant delegated from it, however deep.
    ///
    /// Idempotent: a grant already revoked keeps the moment and the ancestor it was first revoked
    /// under, so a repeated revocation cannot rewrite the record of the first one. A descendant
    /// that was already revoked on its own is left as it was, for the same reason.
    ///
    /// This takes the named subtree and nothing else ([`Scope::Subtree`]): what a paired device's
    /// revocation and a voice stop may take. [`Self::revoke_claimed`] takes the scope.
    ///
    /// `still_admitted` is run inside the transaction, once this call holds the store's lock and
    /// once it has read what it is about to withdraw, immediately before the first write. A
    /// request is admitted with a deadline, and the wait for that lock and the read that follows
    /// it can both outlast it, so a check made before either says only what was true before them.
    /// A caller with nothing to re-check passes `|| Ok(())`.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read or written, when `still_admitted` refuses,
    /// when the named grant is a row that cannot be read and the scope is [`Scope::Subtree`], and
    /// [`ControllerError::InvalidArgument`] when this host holds no such grant.
    pub fn revoke(
        &self,
        grant_id: GrantId,
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<GrantRevocation> {
        self.revoke_claimed(grant_id, Scope::Subtree, now_ms, still_admitted, None)
    }

    /// Revokes a grant and every grant delegated from it, as [`Self::revoke`] does, for the action
    /// `claim` holds when an action performs the revocation.
    ///
    /// What it withdrew is written beside the action's claim in the transaction that withdraws it,
    /// so the claim of an action whose answer was never recorded still says exactly what that
    /// action withdrew, and whether it withdrew anything at all ([`Self::recorded_withdrawal`]).
    ///
    /// # Errors
    ///
    /// As [`Self::revoke`], and a storage error when the claim cannot take the record.
    pub fn revoke_claimed(
        &self,
        grant_id: GrantId,
        scope: Scope,
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
        claim: Option<&ClaimHold>,
    ) -> Result<GrantRevocation> {
        // The rows are read and updated inside one transaction. A child written between the read
        // and the update would otherwise escape the cascade entirely, and a crash part way through
        // the loop would leave a subtree half revoked.
        self.in_transaction(|connection| {
            let revocation = self.withdraw(
                connection,
                Roots::Grant(grant_id),
                scope,
                now_ms,
                still_admitted,
                &format!("the revocation of grant {grant_id}"),
            )?;
            if let Some(hold) = claim {
                record_withdrawal(connection, hold, &revocation.revoked)?;
            }
            Ok(revocation)
        })
    }

    /// Revokes every grant one device holds, and their descendants, with what an owner's
    /// revocation also takes ([`Scope::Host`]): every live grant that traces to no root, and every
    /// row that cannot be read, marked revoked.
    ///
    /// One transaction for the whole set, for the same reason one revocation is: a grant issued to
    /// that device between two of these would survive its own device's revocation.
    ///
    /// `still_admitted` is as [`Self::revoke`]: run inside the transaction, after every row this
    /// would withdraw has been read and before the first of them is withdrawn. `claim` is as
    /// [`Self::revoke_claimed`]: the claim of the action performing this, which is written what it
    /// withdrew, an empty list included, in the same transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read or written, when `still_admitted` refuses, or
    /// when the claim cannot take the record.
    pub fn revoke_device(
        &self,
        device_id: DeviceId,
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
        claim: Option<&ClaimHold>,
    ) -> Result<GrantRevocation> {
        self.in_transaction(|connection| {
            let mut revocation = self.withdraw(
                connection,
                Roots::Device(device_id),
                Scope::Host,
                now_ms,
                still_admitted,
                &format!("the revocation of device {device_id}'s grants"),
            )?;
            revocation.devices.insert(device_id);
            if let Some(hold) = claim {
                record_withdrawal(connection, hold, &revocation.revoked)?;
            }
            Ok(revocation)
        })
    }

    /// Withdraws what `roots` name, inside the caller's transaction: reads every row once, decides
    /// what to take ([`plan_withdrawal`]), checks `still_admitted` after the last read and before
    /// the first write, and writes. One debt row for the whole change, however many parts it has.
    fn withdraw(
        &self,
        connection: &Connection,
        roots: Roots,
        scope: Scope,
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
        covers: &str,
    ) -> Result<GrantRevocation> {
        let scan = scan_all(connection)?;
        let plan = plan_withdrawal(&scan, roots, scope)?;
        still_admitted()?;
        let now_ms = next_moment(connection, now_ms)?;
        Self::write_withdrawal(
            connection,
            &scan,
            &plan,
            roots,
            Disposal::Mark,
            now_ms,
            &self.held_forwards(),
            covers,
        )
    }

    /// The write half of a withdrawal, for a plan read in the caller's transaction: each subtree
    /// revoked, each row that cannot be read disposed of as `disposal` says, and one debt for the
    /// whole change. `now_ms` is [`next_moment`]'s, and `held` the forwards outstanding at a worker.
    ///
    /// # Errors
    ///
    /// Returns an error when a row cannot be written.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_withdrawal(
        connection: &Connection,
        scan: &Scan,
        plan: &Plan,
        roots: Roots,
        disposal: Disposal,
        now_ms: u64,
        held: &BTreeSet<GrantId>,
        covers: &str,
    ) -> Result<GrantRevocation> {
        let moment = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let mut debt = None;
        // The grant a revocation is reported under: the one named, or the first a device holds.
        let named = match roots {
            Roots::Grant(grant_id) => grant_id,
            Roots::Device(device_id) => scan
                .readable
                .iter()
                .filter(|record| record.grant.recipient_device_id == device_id)
                .map(|record| record.grant.grant_id)
                .min()
                .unwrap_or_else(|| GrantId::new(kr_protocol::scalars::Uuid::NIL)),
            Roots::None => GrantId::new(kr_protocol::scalars::Uuid::NIL),
        };
        let mut merged = GrantRevocation::empty(named);
        for subtree in &plan.subtrees {
            let one = Self::revoke_subtree(
                connection,
                subtree.under,
                &subtree.rows,
                now_ms,
                &mut debt,
                covers,
                held,
            )?;
            if subtree.unplaced {
                merged.withdrawn_unplaced = merged
                    .withdrawn_unplaced
                    .saturating_add(u32::try_from(one.revoked.len()).unwrap_or(u32::MAX));
            }
            merged.revoked.extend(one.revoked);
            merged.reached.extend(one.reached);
            merged
                .reached_holding_leases
                .extend(one.reached_holding_leases);
            merged.devices.extend(one.devices);
            merged.sessions.extend(one.sessions);
            merged.covers_every_session |= one.covers_every_session;
        }
        // A row that cannot be read confers no authority on any path, so it is marked revoked, in
        // its own right: nobody can say which parent it hangs below. The release before this one
        // reads some of these rows as live grants, and a mark that only restricts keeps them from
        // being live there. A valid mark is left as it was; a mark that is not an integer, which
        // that release cannot read either, is replaced by one.
        let readable: BTreeSet<GrantId> = scan
            .readable
            .iter()
            .map(|record| record.grant.grant_id)
            .collect();
        let mut named_by_damage = false;
        for row in &plan.damaged {
            if disposal == Disposal::Mark && row.damage.marked {
                continue;
            }
            // Its offers are cancelled first, while the row still names them: a removed row is
            // gone from the key the cancellation reads. The identifier the record names stands
            // for the row only when no readable row holds it: a damaged alias beside a readable
            // grant must not withdraw that grant's offer.
            let alias_free = row
                .damage
                .decoded
                .map(|decoded| decoded.id)
                .filter(|id| !readable.contains(id));
            let changed = match disposal {
                Disposal::Mark => connection
                    .execute(
                        "UPDATE grants SET revoked_at_ms = ?1, revoked_by_parent = NULL
                          WHERE rowid = ?2
                            AND (revoked_at_ms IS NULL OR typeof(revoked_at_ms) <> 'integer')",
                        params![moment, row.rowid],
                    )
                    .map_err(ControllerError::registry)?,
                Disposal::Remove => 1,
            };
            if changed == 0 {
                continue;
            }
            connection
                .execute(
                    "UPDATE session_invitations SET state = 'cancelled'
                      WHERE state = 'open'
                        AND (grant_id = (SELECT grant_id FROM grants WHERE rowid = ?1)
                             OR grant_id = ?2)",
                    params![row.rowid, alias_free.map(|id| id.get().as_bytes().to_vec())],
                )
                .map_err(ControllerError::registry)?;
            if disposal == Disposal::Remove {
                connection
                    .execute("DELETE FROM grants WHERE rowid = ?1", params![row.rowid])
                    .map_err(ControllerError::registry)?;
            }
            merged.marked = merged.marked.saturating_add(1);
            let names: Vec<GrantId> = row.damage.key.into_iter().chain(alias_free).collect();
            if names.is_empty() {
                merged.reaches_every_connection = true;
            }
            for name in names {
                // A row that cannot be read cannot show which rights it held.
                merged.reached.push(name);
                merged.reached_holding_leases.insert(name);
                named_by_damage = true;
            }
        }
        // A repair owes one fence whenever it removes or withdraws a row, even a proposal or a voice
        // grant that the ordinary withdrawal's rules owe nothing for.
        if debt.is_none()
            && (named_by_damage
                || merged.reaches_every_connection
                || (disposal == Disposal::Remove && !merged.revoked.is_empty()))
        {
            debt = Some(owe_within(connection, covers, now_ms)?);
        }
        merged.debt = debt;
        Ok(merged)
    }

    /// The sessions an invitation is waiting over at `now_ms`: one nobody has redeemed or
    /// withdrawn, whose end has not come, and whose grant authorises nothing yet.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn sessions_with_waiting_invitations(&self, now_ms: u64) -> Result<BTreeSet<SessionId>> {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let sessions: Vec<Vec<u8>> = self.with(|connection| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT g.session_id
                 FROM session_invitations i JOIN grants g ON g.grant_id = i.grant_id
                 WHERE i.state = 'open' AND i.expires_at_ms > ?1 AND g.session_id IS NOT NULL
                   AND g.revoked_at_ms IS NULL AND g.activated_at_ms IS NULL",
            )?;
            let sessions = statement
                .query_map(params![now], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(sessions)
        })?;
        Ok(sessions
            .iter()
            .filter_map(|bytes| uuid_of(bytes))
            .map(SessionId::new)
            .collect())
    }

    /// The grants of the invitations waiting over one of `sessions` at `now_ms`: invitations nobody
    /// has redeemed or withdrawn, whose end has not come, over grants that authorise nothing yet.
    ///
    /// Whether a grant is still in force on both clocks is for the caller to decide
    /// ([`GrantLifetimes::stored_standing`]).
    ///
    /// [`GrantLifetimes::stored_standing`]: crate::service::net::lifetimes::GrantLifetimes::stored_standing
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn waiting_invitations(
        &self,
        sessions: &BTreeSet<SessionId>,
        now_ms: u64,
    ) -> Result<Vec<GrantRecord>> {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        self.in_transaction(|connection| {
            let mut waiting = Vec::new();
            for session_id in sessions {
                let mut statement = connection
                    .prepare(
                        "SELECT g.grant_id
                         FROM session_invitations i JOIN grants g ON g.grant_id = i.grant_id
                         WHERE i.state = 'open' AND i.expires_at_ms > ?2 AND g.session_id = ?1
                           AND g.revoked_at_ms IS NULL AND g.activated_at_ms IS NULL",
                    )
                    .map_err(ControllerError::registry)?;
                let found = statement
                    .query_map(
                        params![session_id.get().as_bytes().as_slice(), now],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .map_err(ControllerError::registry)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(ControllerError::registry)?;
                for grant_id in found
                    .iter()
                    .filter_map(|bytes| uuid_of(bytes))
                    .map(GrantId::new)
                {
                    waiting.extend(read_one(connection, grant_id)?);
                }
            }
            Ok(waiting)
        })
    }

    /// Withdraws the waiting grants `grants` name, as their issuer would withdraw them: each grant
    /// is revoked and its invitation says it was withdrawn. Returns the grants it withdrew.
    ///
    /// A grant that was redeemed, revoked or found to have run out since it was read is left as it
    /// is, and so is one whose invitation is no longer open or whose end has come on the wall
    /// clock, decided now and under the host's floor and not at the reading the caller took, and
    /// one this host no longer holds. A grant whose end a request found on the continuous clock
    /// and has not written down yet (the request writes it once its own transaction is over) is
    /// left too, and so is one whose wall-clock bound cannot be decided while the floor is owed
    /// its record: a request that found the end and answered that it had ended is not made to have
    /// been withdrawn.
    ///
    /// Nothing of a grant that is not yet in force was ever in force, so there is nothing to fence
    /// and no revision to advance, and no grant is delegated from one that is not yet in force, so
    /// the grant is the whole of what is withdrawn and nothing else in the store is read. One
    /// transaction for the whole set, and idempotent.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read or written.
    pub fn withdraw_waiting_grants(&self, grants: &[GrantId], now_ms: u64) -> Result<Vec<GrantId>> {
        self.in_transaction(|connection| {
            // The wall clock is read now, under the host's floor, as every effect of this store
            // reads it: a grant that ran out since the caller read the time, and was reported
            // run out by a request, has ended whether or not anything wrote that down.
            let now_ms = self.bound_at_effect(GrantExpiry::Never, now_ms).at_ms;
            let moment = next_moment(connection, now_ms)?;
            let held = self.held_forwards();
            let mut debt = None;
            let mut withdrawn = Vec::new();
            for grant_id in grants {
                let Some(record) = read_one(connection, *grant_id)? else {
                    continue;
                };
                let bound = self.bound_at_effect(record.grant.expiry, now_ms);
                if record.is_active()
                    || record.revoked_at_ms.is_some()
                    || bound.passed
                    || !bound.answerable()
                    || self.tombstone_owed(Some(*grant_id))
                    || !Self::waits_still(connection, *grant_id, bound.at_ms)?
                {
                    continue;
                }
                let one = Self::revoke_subtree(
                    connection,
                    *grant_id,
                    &[record],
                    moment,
                    &mut debt,
                    "the withdrawal of the invitations over a closed session",
                    &held,
                )?;
                withdrawn.extend(one.revoked);
            }
            Ok(withdrawn)
        })
    }

    /// Whether the invitation of `grant_id` is still waiting inside the caller's transaction: still
    /// open, not ended on the wall clock, and its grant not recorded as run out.
    fn waits_still(connection: &Connection, grant_id: GrantId, now_ms: u64) -> Result<bool> {
        connection
            .query_row(
                "SELECT COUNT(*)
                 FROM session_invitations i JOIN grants g ON g.grant_id = i.grant_id
                 WHERE g.grant_id = ?1 AND i.state = 'open' AND i.expires_at_ms > ?2
                   AND g.expired_at_ms IS NULL",
                params![
                    grant_id.get().as_bytes().as_slice(),
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                ],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(ControllerError::registry)
    }

    /// One revocation, inside a transaction the caller is already holding.
    ///
    /// [`GrantRevocation::revoked`] names only what **this** call revoked. A repeat finds the
    /// subtree already revoked and names nothing, which is what lets a caller tell a revocation
    /// that did something from one that found the work done: advancing the authority revision for
    /// a repeat would make a retry look like a new withdrawal of authority. The one repeat that
    /// owes a fence is a call's voice grant found withdrawn with a forward still held under it: the
    /// earlier change's revision may not be in force yet, so the repeat advances one of its own.
    /// `held` is the voice grants with a forward outstanding, read while the caller holds the
    /// store's lock ([`Self::held_forwards`]).
    fn revoke_within(
        connection: &Connection,
        grant_id: GrantId,
        now_ms: u64,
        covers: &str,
        held: &BTreeSet<GrantId>,
    ) -> Result<GrantRevocation> {
        let subtree = Self::subtree_to_revoke(connection, grant_id)?;
        let now_ms = next_moment(connection, now_ms)?;
        Self::revoke_subtree(
            connection, grant_id, &subtree, now_ms, &mut None, covers, held,
        )
    }

    /// The grants one revocation would withdraw: the named one and everything below it.
    ///
    /// Separate from the writing half so a caller can do its reading first and check, immediately
    /// before the first write, whatever it has to be sure of at that moment.
    fn subtree_to_revoke(connection: &Connection, grant_id: GrantId) -> Result<Vec<GrantRecord>> {
        let subtree = subtree_within(connection, grant_id)?;
        if subtree.is_empty() {
            return Err(ControllerError::InvalidArgument(
                "this host holds no such grant".to_owned(),
            ));
        }
        Ok(subtree)
    }

    /// Withdraws one subtree of a [`Plan`], inside the caller's transaction.
    ///
    /// The first live grant it withdraws that owes a fence, or the first voice grant it finds
    /// already withdrawn with a forward held under it, writes the change's one debt row into `debt`,
    /// which names what the change was (`covers`); a later subtree of the same change finds it
    /// written and writes nothing more. `held` is the voice grants with a forward outstanding, read
    /// while the caller holds the store's lock ([`Self::held_forwards`]).
    fn revoke_subtree(
        connection: &Connection,
        grant_id: GrantId,
        subtree: &[GrantRecord],
        now_ms: u64,
        debt: &mut Option<DebtId>,
        covers: &str,
        held: &BTreeSet<GrantId>,
    ) -> Result<GrantRevocation> {
        let mut revoked = Vec::new();
        let mut reached = Vec::new();
        let mut reached_holding_leases = BTreeSet::new();
        let mut devices = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        let mut covers_every_session = false;
        let owed = moments_a_fence_is_owed(connection)?;
        let moment = i64::try_from(now_ms).unwrap_or(i64::MAX);
        for record in subtree {
            if record.is_active()
                && owes_a_fence(&record.grant)
                && record
                    .revoked_at_ms
                    .is_none_or(|revoked| owed.contains(&revoked))
            {
                reached.push(record.grant.grant_id);
                if record
                    .grant
                    .permits(kr_protocol::rights::ActionRight::TerminalInput)
                    || record
                        .grant
                        .permits(kr_protocol::rights::ActionRight::TerminalGeometry)
                {
                    reached_holding_leases.insert(record.grant.grant_id);
                }
            }
            let is_the_named_one = record.grant.grant_id == grant_id;
            let changed = connection
                .execute(
                    "UPDATE grants
                        SET revoked_at_ms = ?2,
                            revoked_by_parent = CASE WHEN ?3 THEN NULL ELSE ?4 END
                      WHERE grant_id = ?1 AND revoked_at_ms IS NULL",
                    params![
                        record.grant.grant_id.get().as_bytes().as_slice(),
                        moment,
                        is_the_named_one,
                        grant_id.get().as_bytes().as_slice(),
                    ],
                )
                .map_err(ControllerError::registry)?;
            if changed == 0 {
                // Already revoked, on its own or under an earlier ancestor. Its first revocation's
                // moment and ancestor stand, and this call did not withdraw anything. A forward
                // still on its way under it can reach a worker that has not yet refused it, and
                // the earlier change's fence is that change's to raise and may not be in force:
                // the revision it advances to may be advanced after this call reads the grant.
                // So this change owes a fence of its own for that forward, which advances the
                // revision after this read and reports where the workers stand.
                if held.contains(&record.grant.grant_id) && debt.is_none() {
                    *debt = Some(owe_within(connection, covers, now_ms)?);
                }
                continue;
            }
            // An invitation still waiting for this grant is withdrawn with it, so the invitation
            // says what became of it and a late redemption is told the same.
            connection
                .execute(
                    "UPDATE session_invitations SET state = 'cancelled'
                      WHERE grant_id = ?1 AND state = 'open'",
                    params![record.grant.grant_id.get().as_bytes().as_slice()],
                )
                .map_err(ControllerError::registry)?;
            devices.insert(record.grant.recipient_device_id);
            match &record.grant.session_selector {
                kr_protocol::grant::SessionSelector::Any => covers_every_session = true,
                kr_protocol::grant::SessionSelector::These { session_ids } => {
                    sessions.extend(session_ids.iter().copied());
                }
                kr_protocol::grant::SessionSelector::None => {}
            }
            if let Some(session_id) = record.session_id {
                sessions.insert(session_id);
            }
            // Debt only for authority that was live, and one row for the change, written in the
            // transaction that is its restriction. Withdrawing a proposal nobody redeemed takes
            // nothing away from anybody, so there is nothing to fence, and recording it would make
            // an ordinary cancellation fence the host later. Nor does a voice grant's withdrawal,
            // unless a close or prompt forwarded under it can still run at a worker.
            let owes = owes_a_fence(&record.grant) || held.contains(&record.grant.grant_id);
            if record.is_active() && debt.is_none() && owes {
                *debt = Some(owe_within(connection, covers, now_ms)?);
            }
            revoked.push(record.grant.grant_id);
        }
        Ok(GrantRevocation {
            revoked,
            reached,
            reached_holding_leases,
            devices,
            sessions,
            covers_every_session,
            debt: *debt,
            ..GrantRevocation::empty(grant_id)
        })
    }

    /// The voice grants a close or prompt is outstanding under, read in a transaction: the caller
    /// holds the store's lock, which [`Self::hold_forward`] takes to enter, so a forward is either
    /// in this set or reads its grant after the transaction that revoked it.
    fn held_forwards(&self) -> BTreeSet<GrantId> {
        self.forwards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .values()
            .copied()
            .collect()
    }

    /// How many forwards are held against a voice grant now.
    #[cfg(test)]
    pub(crate) fn forwards_held(&self) -> usize {
        self.forwards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .len()
    }

    /// Records that a close or prompt is being forwarded to a worker under the voice grant
    /// `grant_id`, and holds it until the returned hold is dropped.
    ///
    /// The store's lock is taken to enter and let go as soon as the entry is in. A revocation reads
    /// the entries inside the transaction that holds that lock, so a revocation is wholly before
    /// this entry or wholly after it: before, and the forward's next read of the grant finds it
    /// gone and forwards nothing; after, and the revocation sees the forward and owes the fence that
    /// makes the worker refuse it.
    pub fn hold_forward(&self, grant_id: GrantId) -> ForwardHold {
        #[cfg(feature = "testing")]
        self.before_a_forward_is_held.wait();
        let _store = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut forwards = self
            .forwards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        forwards.next += 1;
        let id = forwards.next;
        forwards.held.insert(id, grant_id);
        ForwardHold {
            forwards: Arc::clone(&self.forwards),
            id,
        }
    }

    /// Writes a proposal and the invitation that carries it, in one transaction.
    ///
    /// One commit, because an invitation and the grant it carries are one thing. Two commits would
    /// leave either a grant nobody previewed or an invitation nobody can redeem, and neither is a
    /// state this host should be able to reach.
    ///
    /// The grant is written **unactivated**: it authorises nothing until [`Self::redeem`] runs.
    ///
    /// `still_admitted` is as [`Self::revoke`]: run inside the transaction, after the parent is
    /// checked and before the grant and its invitation are written.
    ///
    /// `span_ms` is how far back, in milliseconds of the host's order counter, the issuer asked the
    /// share's start point to reach; `None` asks for none and stores the host's reading at the
    /// issue. The counter is read once, after every check, and a share that has a span stores that
    /// reading less the span. A share under a parent reaches no further back than the parent is
    /// served, in the parent's own boot: the parent's reading is the floor, and a parent that is
    /// not served the reading of the issue, or has none, or is in another boot, gives no reach.
    ///
    /// # Errors
    ///
    /// As [`Self::issue`], plus [`ControllerError::InvalidArgument`] when the preview promises
    /// historical attachment keys, is not single use, has already expired, or names an identity
    /// already in use.
    #[expect(
        clippy::too_many_arguments,
        reason = "an issue is the grant, the invitation that carries it, who issues it, when, the \
                  boot's counter, the span the issuer chose and the check that runs inside the \
                  one transaction; each decides part of one commit"
    )]
    pub fn issue_shared(
        &self,
        record: &GrantRecord,
        preview: &InvitationPreview,
        issuer_device_id: DeviceId,
        now_ms: u64,
        boot: &crate::boots::BootClock,
        span_ms: Option<u64>,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if preview.historical_attachment_keys {
            return Err(ControllerError::InvalidArgument(
                "a new recipient does not receive historical attachment keys".to_owned(),
            ));
        }
        if !preview.single_use {
            return Err(ControllerError::InvalidArgument(
                "a session invitation is redeemed once".to_owned(),
            ));
        }
        if preview.expires_at_ms.get() <= now_ms {
            return Err(ControllerError::InvalidArgument(
                "a session invitation expires in the future".to_owned(),
            ));
        }
        if record.activated_at_ms.is_some() {
            return Err(ControllerError::InvalidArgument(
                "a grant an invitation carries is not active until that invitation is redeemed"
                    .to_owned(),
            ));
        }
        let encoded_grant = kr_cbor::to_canonical_vec(&record.grant)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let encoded_preview = kr_cbor::to_canonical_vec(preview)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let recipient = record.grant.recipient_device_id;
        let parent_anchor = self.parent_anchor_before_effect(record)?;
        let ran_out = std::cell::Cell::new(None);
        #[cfg(feature = "testing")]
        self.before_effect.wait();
        let issued = self.in_transaction(|connection| {
            let parent = check_parent(connection, record, |parent, expiry, at| {
                self.passed_at_effect(parent, expiry, at, parent_anchor, &ran_out)
            })?;
            still_admitted()?;
            write_grant(connection, record, &encoded_grant)?;
            let written = connection
                .execute(
                    "INSERT OR IGNORE INTO session_invitations (
                         invitation_id, issuer_device_id, grant_id, recipient_device_id, preview,
                         state, redeemed_by, issued_at_ms, expires_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', NULL, ?6, ?7)",
                    params![
                        preview.invitation_id.get().as_bytes().as_slice(),
                        issuer_device_id.get().as_bytes().as_slice(),
                        record.grant.grant_id.get().as_bytes().as_slice(),
                        recipient.get().as_bytes().as_slice(),
                        encoded_preview,
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                        i64::try_from(preview.expires_at_ms.get()).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(ControllerError::registry)?;
            if written == 0 {
                return Err(ControllerError::InvalidArgument(
                    "that invitation identity is already in use".to_owned(),
                ));
            }
            // What the reach reads of the grant this one delegates from comes before the counter,
            // since none of it needs a reading.
            let delegation = match (span_ms, parent) {
                (Some(_), Some(parent)) => Delegation::Under {
                    bound_ms: parent
                        .grant
                        .history
                        .lower_bound_ms
                        .0
                        .map_or(0, TimestampMs::get),
                    point: crate::attention::order::StartPoint::stored(
                        connection,
                        parent.grant.grant_id.get().as_bytes().as_slice(),
                    )?,
                },
                _ => Delegation::Root,
            };
            // Where this grant's access begins: the issue. The one reading of the counter, taken
            // after every check that can refuse, so that what can still fail after it is the write
            // and the commit.
            let (observed, point) =
                crate::attention::order::StartPoint::read(record.issued_at_ms, connection, boot)?;
            if let Some(point) = point {
                let point = match span_ms {
                    Some(span_ms) => match reach_floor(&delegation, &point, observed.state) {
                        Some(floor_ms) => point.lowered(crate::boots::Reach { span_ms, floor_ms }),
                        None => point,
                    },
                    None => point,
                };
                point.write(
                    connection,
                    record.grant.grant_id.get().as_bytes().as_slice(),
                )?;
            }
            Ok(observed)
        });
        self.after_effect(issued, ran_out.get())?.report();
        Ok(())
    }

    /// Returns one invitation's record.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    pub fn invitation(&self, invitation_id: InvitationId) -> Result<Option<InvitationRecord>> {
        let key = invitation_id.get().as_bytes().to_vec();
        let row: Option<Result<InvitationRecord>> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT preview, issuer_device_id, state, redeemed_by, issued_at_ms,
                            grant_id, recipient_device_id, invitation_id
                     FROM session_invitations WHERE invitation_id = ?1",
                    params![key],
                    |row| Ok(read_invitation(row)),
                )
                .optional()
        })?;
        row.transpose()
    }

    /// Redeems an invitation and activates the grant it carries, once, in one transaction.
    ///
    /// The two changes are one commit, so a crash cannot consume an invitation without activating
    /// its grant. The precondition travels in the `WHERE` clauses, so two devices racing the same
    /// invitation produce one activation and one refusal.
    ///
    /// Only the device the invitation names learns anything about it. Every other caller is told
    /// the same thing whether the invitation exists or not, before any state is read, so a refusal
    /// is no way to find out which invitations this host holds.
    ///
    /// `still_admitted` is run inside the transaction, once the invitation has been read and
    /// immediately before the first write, as [`Self::revoke`] runs it. When an action performs
    /// the redemption, `claim` is its hold: the answer is written beside the claim in the same
    /// commit, so a redemption that committed can always be answered to a repeat of its action.
    ///
    /// `reached` is the set of sessions whose workers the host holds, taken by the caller before
    /// the store's lock. A grant that has no point yet is given one only when it names no session
    /// outside that set ([`points_for`]); the grant is active either way.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the invitation is unknown or names
    /// another device, and, for the device it names, when it was withdrawn, has expired, has
    /// already been redeemed, or carries a grant that is revoked or expired.
    #[expect(
        clippy::too_many_arguments,
        reason = "the redemption's clock, boot, reached sessions, check and claim are each one value"
    )]
    pub fn redeem(
        &self,
        invitation_id: InvitationId,
        device_id: DeviceId,
        now_ms: u64,
        boot: &crate::boots::BootClock,
        reached: &BTreeSet<SessionId>,
        still_admitted: impl FnOnce() -> Result<()>,
        claim: Option<&ClaimHold>,
    ) -> Result<Grant> {
        // The anchor of the grant the invitation carries, taken before the transaction, because
        // taking it can write to this store. An invitation this host does not hold, or does not
        // hold for this device, when the redemption begins is refused here, whatever is written
        // meanwhile: the transaction decides only a grant this read anchored.
        let invitation = self
            .invitation(invitation_id)?
            .filter(|invitation| invitation.recipient_device_id == device_id)
            .ok_or_else(not_open_to_this_device)?;
        let carried = self.record(invitation.grant_id)?.ok_or_else(|| {
            ControllerError::InvalidArgument("this host holds no such grant".to_owned())
        })?;
        let grant_anchor = self.anchor_before_effect(&carried);
        let ran_out = std::cell::Cell::new(None);
        // The refusal travels out of the transaction as a *value*, so the transaction commits and
        // the refusal is raised afterwards. An error would roll the transaction back, and one of
        // the things it writes is that the invitation expired: rolling that back would let a
        // later call with an earlier clock reading redeem an invitation this host has already
        // refused as expired.
        #[cfg(feature = "testing")]
        self.before_effect.wait();
        let redeemed = self.in_transaction(|connection| {
            let Some(invitation) = read_invitation_within(connection, invitation_id)? else {
                return Ok(Err(not_open_to_this_device()));
            };
            if invitation.recipient_device_id != device_id {
                return Ok(Err(not_open_to_this_device()));
            }
            // Both deadlines are decided at the moment of the redemption. A lapse found here is
            // written down with the invitation, in this commit, so it needs no clock floor to
            // outlive a restart; anything else that reads the clock waits for the floor's record.
            let invitation_bound = self.bound_at_effect(
                GrantExpiry::At {
                    expires_at_ms: invitation.preview.expires_at_ms,
                },
                now_ms,
            );
            match invitation.state {
                InvitationState::Open if invitation_bound.passed => {
                    settle_invitation(connection, invitation_id, InvitationState::Expired)?;
                    return Ok(Err(refusal("this invitation has expired")));
                }
                InvitationState::Open if invitation_bound.owed => {
                    return Ok(Err(self.unanswerable(&invitation_bound)));
                }
                InvitationState::Open => {}
                InvitationState::Redeemed => {
                    return Ok(Err(refusal("this invitation has already been redeemed")));
                }
                InvitationState::Cancelled => {
                    return Ok(Err(refusal("this invitation was withdrawn")));
                }
                InvitationState::Expired => {
                    return Ok(Err(refusal("this invitation has expired")));
                }
            }
            let record = read_one(connection, invitation.grant_id)?.ok_or_else(|| {
                ControllerError::InvalidArgument("this host holds no such grant".to_owned())
            })?;
            if record.revoked_at_ms.is_some() {
                return Ok(Err(refusal("this invitation was withdrawn")));
            }
            // A grant this host could not anchor in this boot is not in force here: nothing proves
            // it. Its anchor on the continuous clock is read against that clock now, so a grant
            // that ran out while this waited for the store is found run out here, whatever the wall
            // clock says; its end goes on record as the grant's, and the invitation is left as it
            // is.
            let grant_anchor = match grant_anchor {
                Ok(anchored) => anchored,
                Err(error) => return Ok(Err(error)),
            };
            if self.lapsed_on_the_continuous_clock(record.grant.grant_id, grant_anchor) {
                ran_out.set(Some(record.grant.grant_id));
                return Ok(Err(refusal("this invitation has expired")));
            }
            let grant_bound = self.bound_at_effect(record.grant.expiry, now_ms);
            if grant_bound.passed {
                settle_invitation(connection, invitation_id, InvitationState::Expired)?;
                return Ok(Err(refusal("this invitation has expired")));
            }
            if grant_bound.owed {
                return Ok(Err(self.unanswerable(&grant_bound)));
            }
            still_admitted()?;
            // A tree that holds more than it may, which only data from before the limit can, takes
            // no more live grants: this one's proposal is counted in it.
            if live_in_tree(connection, invitation.grant_id)? > MAX_GRANTS_PER_TREE {
                return Ok(Err(tree_is_full()));
            }
            let activated = connection
                .execute(
                    "UPDATE grants SET activated_at_ms = ?2
                      WHERE grant_id = ?1 AND activated_at_ms IS NULL AND revoked_at_ms IS NULL",
                    params![
                        invitation.grant_id.get().as_bytes().as_slice(),
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(ControllerError::registry)?;
            let consumed = connection
                .execute(
                    "UPDATE session_invitations SET state = 'redeemed', redeemed_by = ?2
                      WHERE invitation_id = ?1 AND state = 'open'",
                    params![
                        invitation_id.get().as_bytes().as_slice(),
                        device_id.get().as_bytes().as_slice(),
                    ],
                )
                .map_err(ControllerError::registry)?;
            if activated == 0 || consumed == 0 {
                // One of the two changed and the other did not, which is a state neither of them
                // should be able to reach. An outer error rolls the whole thing back rather than
                // committing half of a redemption.
                return Err(ControllerError::InvalidArgument(
                    "this invitation and the grant it carries disagree about their state"
                        .to_owned(),
                ));
            }
            if let Some(hold) = claim {
                let answer = kr_protocol::envelope::ParamsValue::from_typed(&GrantRedeemResult {
                    invitation_id,
                    grant: record.grant.clone(),
                })
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                record_result(
                    connection,
                    hold,
                    &kr_cbor::encode(answer.as_value()),
                    now_ms,
                )?;
            }
            // Where this grant's access begins, when it has no start already: a grant that was
            // issued under this release has the point of its issue, which stays. The last
            // statement of the transaction.
            let observed = crate::attention::order::StartPoint::take(
                now_ms,
                connection,
                boot,
                record.grant.grant_id.get().as_bytes().as_slice(),
                points_for(&record.grant, reached),
            )?;
            Ok(Ok((record.grant, observed)))
        });
        let (grant, observed) =
            self.after_effect(redeemed.and_then(|redeemed| redeemed), ran_out.get())?;
        observed.report();
        Ok(grant)
    }

    /// Transfers control: issues the replacement authority and revokes the source, in one
    /// transaction.
    ///
    /// One commit, because a transfer that issued without revoking would leave two devices in
    /// control and one that revoked without issuing would leave none. The source is re-read inside
    /// the transaction, so two transfers of the same grant produce one replacement and one
    /// refusal.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the source is not this host's to
    /// transfer at the moment the transaction reads it.
    ///
    /// `reached` is as for [`Self::redeem`]: the replacement is given a start point only when it
    /// names no session outside that set, and the transfer goes through either way.
    ///
    /// The replacement takes the continuous-clock deadline recorded for the source in this boot,
    /// so it never outlasts the grant it replaces however the wall clock has moved. When an action
    /// performs the transfer, `claim` is its hold: what the transfer withdrew is written beside the
    /// claim in the same commit ([`Self::recorded_withdrawal`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "the transfer's clock, boot, reached sessions, check and claim are each one value"
    )]
    pub fn transfer(
        &self,
        source_grant_id: GrantId,
        replacement: &GrantRecord,
        now_ms: u64,
        boot: &crate::boots::BootClock,
        reached: &BTreeSet<SessionId>,
        check: impl FnOnce(&GrantRecord) -> Result<()>,
        claim: Option<&ClaimHold>,
    ) -> Result<GrantRevocation> {
        let encoded = kr_cbor::to_canonical_vec(&replacement.grant)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // A source this host does not hold when the transfer begins is refused here, whatever is
        // written meanwhile: the transaction decides only a grant this read anchored.
        let source =
            self.record(source_grant_id)?
                .ok_or_else(|| ControllerError::PermissionDenied {
                    detail: "this host holds no such grant".to_owned(),
                })?;
        let source_anchor = self.anchor_before_effect(&source)?;
        let ran_out = std::cell::Cell::new(None);
        #[cfg(feature = "testing")]
        self.before_effect.wait();
        let transferred = self.in_transaction(|connection| {
            let source = read_one(connection, source_grant_id)?.ok_or_else(|| {
                ControllerError::PermissionDenied {
                    detail: "this host holds no such grant".to_owned(),
                }
            })?;
            if !source.is_active() {
                return Err(ControllerError::PermissionDenied {
                    detail: "a grant nobody has redeemed carries no control to transfer".to_owned(),
                });
            }
            // Its bound at the moment of the transfer, on both clocks, not at the moment it was
            // asked for.
            if source.revoked_at_ms.is_some()
                || self.passed_at_effect(
                    source_grant_id,
                    source.grant.expiry,
                    now_ms,
                    source_anchor,
                    &ran_out,
                )?
            {
                return Err(ControllerError::PermissionDenied {
                    detail: "that grant is no longer valid, so there is no control to transfer"
                        .to_owned(),
                });
            }
            check(&source)?;
            write_grant(connection, replacement, &encoded)?;
            connection
                .execute(
                    "INSERT OR REPLACE INTO grant_deadlines (grant_id, boot_value, deadline_boot_ms)
                     SELECT ?2, boot_value, deadline_boot_ms FROM grant_deadlines
                      WHERE grant_id = ?1",
                    params![
                        source_grant_id.get().as_bytes().as_slice(),
                        replacement.grant.grant_id.get().as_bytes().as_slice(),
                    ],
                )
                .map_err(ControllerError::registry)?;
            let revocation = Self::revoke_within(
                connection,
                source_grant_id,
                now_ms,
                &format!("the transfer of control away from grant {source_grant_id}"),
                &self.held_forwards(),
            )?;
            if let Some(hold) = claim {
                record_withdrawal(connection, hold, &revocation.revoked)?;
            }
            // Where the replacement's access begins: the transfer. The last statement of the
            // transaction.
            let observed = crate::attention::order::StartPoint::take(
                now_ms,
                connection,
                boot,
                replacement.grant.grant_id.get().as_bytes().as_slice(),
                points_for(&replacement.grant, reached),
            )?;
            Ok((revocation, observed))
        });
        let (revocation, observed) = self.after_effect(transferred, ran_out.get())?;
        observed.report();
        Ok(revocation)
    }

    // --- Fence debt -------------------------------------------------------------------------

    /// Writes one restrictive change's fence debt, under a fresh identity, and returns it.
    ///
    /// A change that narrows authority some copy may still hold writes this before its restriction
    /// takes effect, and only a barrier whose revision advanced after the restriction retires it.
    /// The row names what it covers for the record; it is keyed by nothing the caller chose, so no
    /// two changes can share one and no write can absorb another's. A revocation of stored grants
    /// writes its row inside the transaction that revokes, which is its restriction.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn owe_fence(&self, covers: &str, now_ms: u64) -> Result<DebtId> {
        self.in_transaction(|connection| {
            let moment = next_moment(connection, now_ms)?;
            owe_within(connection, covers, moment)
        })
    }

    /// Returns every fence debt on disk, oldest first.
    ///
    /// A daemon that starts reads these as owed a barrier: whatever restriction each stands for
    /// took effect before the stop or never will, and a barrier that repeats one withdraws and
    /// grants nothing.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn fence_owed(&self) -> Result<Vec<DebtId>> {
        let rows: Vec<Option<Vec<u8>>> = self.with(|connection| {
            let mut statement = connection
                .prepare("SELECT debt_id FROM fence_debt ORDER BY recorded_at_ms, debt_id")?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<Option<Vec<u8>>>>>()?;
            Ok(rows)
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|bytes| bytes.as_deref().and_then(uuid_of).map(DebtId))
            .collect())
    }

    /// Deletes exactly the debts a completed barrier captured.
    ///
    /// Called only once the barrier's revision advanced and its fence was announced, and only for
    /// the rows it captured: a debt published while it ran has had no barrier of its own.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be deleted. They stay on disk then, and the
    /// next start raises one more barrier for them.
    pub fn fence_completed(&self, covered: &[DebtId]) -> Result<()> {
        if covered.is_empty() {
            return Ok(());
        }
        self.in_transaction(|connection| {
            for debt in covered {
                connection
                    .execute(
                        "DELETE FROM fence_debt WHERE debt_id = ?1",
                        params![debt.as_bytes().as_slice()],
                    )
                    .map_err(ControllerError::registry)?;
            }
            Ok(())
        })
    }

    // --- Retained results -------------------------------------------------------------------

    /// Returns what this host holds about one actor's action, if it holds anything.
    ///
    /// A read, with no claim. It answers a retry from what happened rather than performing
    /// anything, which is what lets a retry whose freshness window has gone still be told its
    /// outcome.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::IdConflict`] when the identifier was reused with a different
    /// payload, and a storage error when the row cannot be read.
    pub fn recorded_action(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        payload_digest: &Digest256,
    ) -> Result<Option<ActionRecord>> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Read and asked about under the store's own lock, which the attempt's result is written
        // under too. The attempt records its result before it releases its hold, so a reader that
        // found no result here and then no hold would otherwise read an action that had just been
        // answered as unfinished.
        let key = claim_key(actor_id, action_id);
        read_claim(&connection, &key, payload_digest, &self.live)
    }

    /// Whether the grant store at `path` holds a claim of this actor's action, whatever became of it.
    ///
    /// It is asked through a connection of its own and takes nothing the store holds, so it waits
    /// for no work the store is doing. A store that is not there holds none.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the claim cannot be read.
    pub fn holds_action(
        path: &std::path::Path,
        actor_id: &ActorId,
        action_id: ActionId,
    ) -> Result<bool> {
        let key = claim_key(actor_id, action_id);
        kr_flush::release::holds_a_row(
            path,
            "SELECT 1 FROM authority_receipts WHERE actor_id = ?1 AND action_id = ?2",
            params![key.0, key.1.as_slice()],
        )
        .map_err(ControllerError::registry)
    }

    /// Claims one actor's action before its effect, or reports what this host holds about it.
    ///
    /// Section 9's de-duplication key is the actor and the action together, and the payload digest
    /// decides whether it is the same action or a reused identifier. The claim is written **first**,
    /// in one transaction that reads the key and writes it, because a host that recorded only
    /// afterwards would let two concurrent requests under one identifier both reach their effects
    /// before either noticed the other.
    ///
    /// Only the attempt that writes the claim may perform the action. A later request under the
    /// identifier is answered from the record whatever has happened to the first attempt, and is
    /// never given the claim: see [`ActionClaim`].
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::IdConflict`] when the identifier was reused with a different
    /// payload, [`ControllerError::Uncertain`] when the claim cannot be read or its transaction
    /// cannot be begun, and a storage error when the row cannot be written.
    pub fn claim_action(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        payload_digest: &Digest256,
        now_ms: u64,
    ) -> Result<ActionClaim> {
        self.claim(actor_id, action_id, payload_digest, now_ms, None)
    }

    /// As [`Self::claim_action`], for a `grant.create` of `subject`: a fresh action is refused
    /// while another attempt of the same actor is running for the same subject.
    ///
    /// Two shares of one session to one device by one actor are a repeat unless the second is
    /// asked for after the first is known to have ended, and the second is told so in the same
    /// transaction that reads the claims: the refusal is kept as the fresh action's own answer, so
    /// a repeat of it is answered alike, and nothing is claimed for the attempt, which performs
    /// nothing. A repeat of the running attempt's own action is not a fresh action and is read as
    /// [`ActionRecord::InFlight`], as it always is.
    ///
    /// # Errors
    ///
    /// As [`Self::claim_action`], and [`ControllerError::Refused`] under `DRAFT_CONFLICT` for a
    /// fresh action refused for the subject's sake.
    pub fn claim_share(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        payload_digest: &Digest256,
        now_ms: u64,
        subject: &ShareSubject,
    ) -> Result<ActionClaim> {
        self.claim(actor_id, action_id, payload_digest, now_ms, Some(subject))
    }

    /// Whether the attempt that claimed this action ended without it being known whether it wrote
    /// what it was claimed for, and is still read as running for that reason ([`ClaimHold::doubt`]).
    pub fn doubted(&self, actor_id: &ActorId, action_id: ActionId) -> bool {
        self.live
            .held()
            .get(&claim_key(actor_id, action_id))
            .is_some_and(|entry| entry.doubtful)
    }

    fn claim(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        payload_digest: &Digest256,
        now_ms: u64,
        subject: Option<&ShareSubject>,
    ) -> Result<ActionClaim> {
        /// What the transaction did: wrote a claim for this attempt, found one, or kept a refusal.
        enum Claimed {
            Taken(ActionClaim),
            Refused(ControllerError),
        }
        let key = claim_key(actor_id, action_id);
        let begun = std::cell::Cell::new(false);
        let claimed = self.in_transaction(|connection| {
            begun.set(true);
            // A claim that cannot be read is not one that is absent, and this read cannot tell a
            // first attempt from a repeat that arrived after the caller's own look found nothing:
            // another copy may have claimed since, and carried the action out. So the caller is
            // not told a transient word, which says nothing took effect. The write below is
            // another matter: a claim that cannot be written has performed nothing.
            if let Some(record) = read_claim(connection, &key, payload_digest, &self.live)
                .map_err(|error| error.found_unreadable("action claims"))?
            {
                return Ok(Claimed::Taken(ActionClaim::Recorded(record)));
            }
            // Asked while the connection is held, which is the lock a claim is registered under,
            // so two fresh actions for one subject cannot both find it free.
            let earlier = subject.and_then(|subject| {
                self.live
                    .held()
                    .iter()
                    .find(|(held, entry)| {
                        held.0 == key.0 && entry.subject.as_ref() == Some(subject)
                    })
                    .map(|(held, entry)| (held.1, entry.doubtful))
            });
            if let Some((earlier, doubtful)) = earlier {
                let detail = the_share_that_holds_it(
                    ActionId::new(kr_protocol::scalars::Uuid::from_bytes(earlier)),
                    doubtful,
                );
                connection
                    .execute(
                        "INSERT INTO authority_receipts
                             (actor_id, action_id, payload_digest, claimed_at_ms, result,
                              recorded_at_ms, refusal_code, refusal_detail)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?4, ?5, ?6)",
                        params![
                            key.0,
                            key.1.as_slice(),
                            payload_digest.as_bytes().as_slice(),
                            i64::try_from(now_ms).unwrap_or(i64::MAX),
                            ErrorCode::DraftConflict.as_str(),
                            detail,
                        ],
                    )
                    .map_err(ControllerError::registry)?;
                return Ok(Claimed::Refused(ControllerError::Refused {
                    code: ErrorCode::DraftConflict,
                    detail,
                }));
            }
            connection
                .execute(
                    "INSERT INTO authority_receipts
                         (actor_id, action_id, payload_digest, claimed_at_ms, result,
                          recorded_at_ms, refusal_code, refusal_detail)
                     VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, NULL)",
                    params![
                        key.0,
                        key.1.as_slice(),
                        payload_digest.as_bytes().as_slice(),
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(ControllerError::registry)?;
            // Registered inside the transaction, which holds the store's lock: nothing can read
            // the new row before its hold is there. A commit that then fails drops the hold with
            // the claim it was returned in.
            self.live.held().insert(
                key.clone(),
                LiveClaim {
                    subject: subject.copied(),
                    doubtful: false,
                },
            );
            Ok(Claimed::Taken(ActionClaim::Claimed {
                hold: ClaimHold {
                    live: Arc::clone(&self.live),
                    key: key.clone(),
                    reads: std::sync::OnceLock::new(),
                },
            }))
        });
        // A transaction that could not be begun read nothing either, and is told as the read in it
        // is. One that began and failed to commit has written nothing that stands.
        match claimed {
            Err(error) if !begun.get() => Err(error.found_unreadable("action claims")),
            Err(error) => Err(error),
            Ok(Claimed::Taken(claim)) => Ok(claim),
            Ok(Claimed::Refused(refusal)) => Err(refusal),
        }
    }

    /// Records what the action `hold` claimed produced, once.
    ///
    /// A completed receipt is immutable: the `WHERE` clause writes only into a row that has no
    /// outcome yet, so a second answer to one action cannot replace the first one a caller was
    /// given.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn retain_result(&self, hold: &ClaimHold, result: &[u8], now_ms: u64) -> Result<()> {
        self.with(|connection| {
            connection
                .execute(
                    "UPDATE authority_receipts SET result = ?3, recorded_at_ms = ?4, reads = ?5
                      WHERE actor_id = ?1 AND action_id = ?2
                        AND result IS NULL AND refusal_code IS NULL",
                    params![
                        hold.key.0,
                        hold.key.1.as_slice(),
                        result,
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                        hold.reads.get().map(Vec::as_slice),
                    ],
                )
                .map(|_| ())
        })
    }

    /// Records what an action produced for a claim that no attempt holds any more, once.
    ///
    /// A claim whose attempt ended before it recorded anything is never performed again, and what
    /// the action did is whatever this host's own records prove. When a record the action itself
    /// wrote names it, the daemon calls this before it serves, or before it takes the next action
    /// of the same kind, so that the answer is kept under the claim and does not depend on that
    /// record staying as it is.
    ///
    /// The row takes the result only while it holds no outcome, as [`Self::retain_result`] does,
    /// and only while no attempt in this daemon holds its claim: a live attempt records its own
    /// result under its hold. Returns whether the row took it, which is false for a claim that is
    /// already answered or refused, one that is held, and an action with no claim at all.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn settle_unfinished(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
        result: &[u8],
        now_ms: u64,
    ) -> Result<bool> {
        let key = claim_key(actor_id, action_id);
        self.with(|connection| {
            // Asked while the connection is held, which is the lock a result is recorded under,
            // so an attempt that has just recorded its own result is not settled over.
            if self.live.held().contains_key(&key) {
                return Ok(false);
            }
            connection
                .execute(
                    "UPDATE authority_receipts SET result = ?3, recorded_at_ms = ?4
                      WHERE actor_id = ?1 AND action_id = ?2
                        AND result IS NULL AND refusal_code IS NULL",
                    params![
                        key.0,
                        key.1.as_slice(),
                        result,
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map(|changed| changed == 1)
        })
    }

    /// Records the refusal the action `hold` claimed was given, once.
    ///
    /// Immutable in the same way as a result, and for the same reason.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn retain_refusal(
        &self,
        hold: &ClaimHold,
        code: ErrorCode,
        detail: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.with(|connection| {
            connection
                .execute(
                    "UPDATE authority_receipts
                        SET refusal_code = ?3, refusal_detail = ?4, recorded_at_ms = ?5
                      WHERE actor_id = ?1 AND action_id = ?2
                        AND result IS NULL AND refusal_code IS NULL",
                    params![
                        hold.key.0,
                        hold.key.1.as_slice(),
                        code.as_str(),
                        detail,
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map(|_| ())
        })
    }

    /// Gives back a claim whose attempt answered with nothing it has to keep.
    ///
    /// The action's row goes, so the identifier is as if no attempt had claimed it: a request under
    /// it is a first request again, whatever its payload. That is for an action whose first answer
    /// admits nothing and asks the caller to come back with more, which is a different payload
    /// under the same identifier. A row that holds an outcome, a refusal or a withdrawal is never
    /// given back, because it is what a retry is owed.
    ///
    /// The attempt's hold goes inside the same transaction, under the lock a claim is taken under,
    /// so an attempt that claims the identifier next does not find its own hold removed by this
    /// one's.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be removed, and the claim stays as it was:
    /// unfinished, and never performed again.
    pub fn release_claim(&self, hold: ClaimHold) -> Result<()> {
        self.in_transaction(move |connection| {
            connection
                .execute(
                    "DELETE FROM authority_receipts
                      WHERE actor_id = ?1 AND action_id = ?2
                        AND result IS NULL AND refusal_code IS NULL AND withdrawn IS NULL",
                    params![hold.key.0, hold.key.1.as_slice()],
                )
                .map_err(ControllerError::registry)?;
            drop(hold);
            Ok(())
        })
    }

    /// Spends one delegation identifier for a device, and says whether this call spent it.
    ///
    /// A provider's delegation identifier belongs to one moment of one conversation, so the same
    /// identifier for the same device is the same delegation however many calls it comes through
    /// and whatever has happened to this daemon since. It stays spent for the retention section 9
    /// gives a de-duplication record ([`kr_protocol::limits::DEDUPLICATION_RETENTION`]), and the
    /// caller says when that has run out: `forget_before_ms` is the moment before which a spend is
    /// forgotten, in the transaction that looks, and `None` forgets nothing. Whether a deadline has
    /// passed is a decision about this host's clock, which the caller takes: forgetting a spend is
    /// what would let the same delegation be submitted again, so a host that cannot prove where
    /// its clock stands keeps every spend. `true` is a first spend, made under `action_id`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the store cannot be read or written, and then nothing is
    /// spent.
    pub fn spend_delegation(
        &self,
        device_id: DeviceId,
        delegation_id: &str,
        action_id: ActionId,
        now_ms: u64,
        forget_before_ms: Option<u64>,
    ) -> Result<bool> {
        self.in_transaction(|connection| {
            if let Some(forget_before_ms) = forget_before_ms {
                connection
                    .execute(
                        "DELETE FROM voice_delegations WHERE spent_at_ms < ?1",
                        params![i64::try_from(forget_before_ms).unwrap_or(i64::MAX)],
                    )
                    .map_err(ControllerError::registry)?;
            }
            let spent = connection
                .execute(
                    "INSERT OR IGNORE INTO voice_delegations
                         (device_id, delegation_id, action_id, spent_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        device_id.get().as_bytes().as_slice(),
                        delegation_id,
                        action_id.get().as_bytes().as_slice(),
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(ControllerError::registry)?;
            Ok(spent == 1)
        })
    }

    /// Takes back a spend made under `action_id`, once the answer to it admitted nothing.
    ///
    /// A spend made under another action is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be removed, and the identifier stays spent.
    pub fn release_delegation(
        &self,
        device_id: DeviceId,
        delegation_id: &str,
        action_id: ActionId,
    ) -> Result<()> {
        self.with(|connection| {
            connection
                .execute(
                    "DELETE FROM voice_delegations
                      WHERE device_id = ?1 AND delegation_id = ?2 AND action_id = ?3",
                    params![
                        device_id.get().as_bytes().as_slice(),
                        delegation_id,
                        action_id.get().as_bytes().as_slice(),
                    ],
                )
                .map(|_| ())
        })
    }

    /// What the revocation one actor's claimed action performed withdrew, as its claim records it
    /// ([`Self::revoke_claimed`], [`Self::revoke_device`]).
    ///
    /// The grants in the order they were withdrawn. An empty list is a revocation that withdrew
    /// nothing, and so is a claim with no record of one: every revocation an action performs
    /// writes its record in the transaction that withdraws, so a claim without one saw no
    /// revocation commit under it. `None` is a claim this host cannot say that of: one an earlier
    /// build wrote and left open, which kept no such record, or no claim at all.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read, and an error when the record does not
    /// decode.
    pub fn recorded_withdrawal(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
    ) -> Result<Option<Vec<GrantId>>> {
        let key = claim_key(actor_id, action_id);
        let held: Option<Option<Vec<u8>>> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT withdrawn FROM authority_receipts
                      WHERE actor_id = ?1 AND action_id = ?2",
                    params![key.0, key.1.as_slice()],
                    |row| row.get(0),
                )
                .optional()
        })?;
        match held {
            None => Ok(None),
            Some(None) => Ok(Some(Vec::new())),
            Some(Some(encoded)) if encoded.is_empty() => Ok(None),
            Some(Some(encoded)) => {
                // Written by this host, one entry for every grant the revocation withdrew, so it is
                // bounded by its own length rather than by what one message may carry: a subtree
                // larger than a message's collection bound is still read back whole.
                let limits = kr_cbor::Limits {
                    max_message_len: encoded.len(),
                    max_items: encoded.len(),
                    max_collection_len: encoded.len(),
                    ..kr_cbor::Limits::DEFAULT
                };
                kr_cbor::from_canonical_slice(&encoded, &limits)
                    .map(Some)
                    .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
            }
        }
    }

    // --- Durable authority state ------------------------------------------------------------

    /// Reads this host's stored policy, if it has one.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read or does not decode.
    pub fn stored_policy(&self) -> Result<Option<StoredPolicy>> {
        let row: Option<StoredPolicy> = self.stored("policy")?;
        let Some(file) = &self.mirror else {
            return Ok(row);
        };
        let sequence = self.with(policy_sequence)?;
        match super::mirror::read(file) {
            // The registry was put back to a state this host had written past: the last policy it
            // wrote is the policy, and the older row revives nothing.
            Ok(Some((mirrored, policy))) if mirrored > sequence => {
                eprintln!(
                    "kr-controller: the policy in the registry is older than the last one this \
                     host wrote, so the host restores the last one it wrote"
                );
                let mut kept = self
                    .mirrored
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *kept = (*kept).max(mirrored);
                Ok(Some(policy))
            }
            Ok(_) => Ok(row),
            // A copy that cannot be read protects nothing until the next write replaces it, and
            // stops nothing: the registry's own row is the policy.
            Err(error) => {
                eprintln!("kr-controller: could not read the copy of this host's policy: {error}");
                self.mirror_unreadable
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(row)
            }
        }
    }

    /// Whether a read of this host's policy in this run found the copy of it there and could not
    /// read it. A registry put back to an earlier state is not noticed then, and the host answers
    /// by waiting for the person at this machine ([`super::restored`]). Nothing clears it.
    #[must_use]
    pub fn mirror_unreadable(&self) -> bool {
        self.mirror_unreadable
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Writes this host's policy.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn store_policy(&self, policy: &StoredPolicy) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(policy)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let sequence = self.in_transaction(|connection| self.put_policy(connection, &encoded))?;
        self.keep_a_copy(sequence, policy);
        Ok(())
    }

    /// Writes the policy row and raises the sequence beside it, in the transaction `connection`
    /// is in, and returns the sequence the row now carries.
    ///
    /// The sequence is the highest of the registry's own and the mirror's, plus one, so it rises
    /// past a mirror whose row was put back.
    fn put_policy(&self, connection: &Connection, encoded: &[u8]) -> Result<u64> {
        let held = policy_sequence(connection).map_err(ControllerError::registry)?;
        let mirrored = *self
            .mirrored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = held.max(mirrored).saturating_add(1);
        connection
            .execute(
                "INSERT OR REPLACE INTO host_authority (key, value) VALUES ('policy', ?1)",
                params![encoded],
            )
            .map_err(ControllerError::registry)?;
        connection
            .execute(
                "INSERT OR REPLACE INTO host_authority (key, value)
                 VALUES ('policy_sequence', ?1)",
                params![next.to_be_bytes().as_slice()],
            )
            .map_err(ControllerError::registry)?;
        Ok(next)
    }

    /// Keeps the policy a write has just committed in the mirror ([`super::mirror`]).
    ///
    /// After the commit, so a mirror is never ahead of the row it copies; a write that fails is
    /// reported, and the host goes on with the mirror one write behind.
    fn keep_a_copy(&self, sequence: u64, policy: &StoredPolicy) {
        let Some(file) = &self.mirror else {
            return;
        };
        let mut kept = self
            .mirrored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sequence <= *kept {
            return;
        }
        match super::mirror::write(file, sequence, policy) {
            Ok(()) => {
                *kept = sequence;
                self.mirror_failing
                    .store(false, std::sync::atomic::Ordering::Relaxed);
            }
            Err(error) => {
                if !self
                    .mirror_failing
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    eprintln!(
                        "kr-controller: could not copy this host's policy, so a registry put \
                         back to an earlier state would not be noticed until a write of the \
                         copy lands: {error}"
                    );
                }
            }
        }
    }

    /// Writes down the clock floor a decision was taken on, the floor of `policy`, and owes it its
    /// record when the write fails.
    ///
    /// The guard is the policy's own, so the write happens while the lock is held, like every
    /// other write of the policy: two callers cannot reach the store out of order and leave the
    /// older floor on disk. The write comes before the debt, so a floor that lands is never seen
    /// as owed: a store effect deciding a time bound on another thread meanwhile would otherwise
    /// refuse for a record that was a moment from landing. A floor already on disk with nothing
    /// owed costs no write.
    pub fn record_floor(&self, policy: &std::sync::MutexGuard<'_, super::HostPolicy>) {
        let floor = policy.utc_floor();
        if floor.get() <= floor.written() && !floor.is_owed() {
            return;
        }
        let snapshot = policy.snapshot();
        match self.store_policy(&snapshot) {
            Ok(()) => floor.wrote(snapshot.utc_floor_ms.get()),
            Err(error) => {
                floor.owe(snapshot.utc_floor_ms.get());
                eprintln!(
                    "kr-controller: could not record the clock floor this host decided from: \
                     {error}"
                );
            }
        }
    }

    /// Writes this host's policy together with the result of the action `hold` claimed, in one
    /// transaction, so neither is on disk without the other.
    ///
    /// `still_admitted` is run inside the transaction, once this call holds the store's lock and
    /// before the first write. The wait for that lock can outlast an admission's deadline and an
    /// owner confirmation's, so a check made before it says only what was true before the wait.
    /// The result takes only while the claim holds no outcome, as [`Self::retain_result`] writes
    /// it, and a claim that holds one already is a refusal here: the policy it would have written
    /// is not.
    ///
    /// # Errors
    ///
    /// Returns an error when `still_admitted` refuses, when the claim has an outcome already, and
    /// a storage error when either row cannot be written; then neither is.
    pub fn store_policy_claimed(
        &self,
        policy: &StoredPolicy,
        hold: &ClaimHold,
        result: &[u8],
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.store_policy_checked(policy, hold, result, now_ms, None, |_| still_admitted())
    }

    /// Writes this host's policy together with the result of the action `hold` claimed, as
    /// [`Self::store_policy_claimed`] does, and with the event of exclusive management having
    /// ended when `ending` names one, in one transaction.
    ///
    /// `still_admitted` is given the transaction's own connection, so a precondition that depends
    /// on rows in this file, such as the devices that can recover the host, is read from the same
    /// snapshot the policy is written under and not from another connection that may be waiting
    /// for this one.
    ///
    /// # Errors
    ///
    /// As [`Self::store_policy_claimed`]; the event is not written then either.
    pub fn store_policy_checked(
        &self,
        policy: &StoredPolicy,
        hold: &ClaimHold,
        result: &[u8],
        now_ms: u64,
        ending: Option<&ExclusiveEnding>,
        still_admitted: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(policy)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // The pause is before the store's locks, so a test moves a clock or a confirmation's
        // deadline while the change waits. It does not show where in the transaction
        // `still_admitted` runs: that it runs after the locks and before the first write is this
        // function's own order, and the store test of a refused callback shows nothing is written.
        #[cfg(feature = "testing")]
        self.before_effect.wait();
        let event = ending
            .map(|ending| {
                Ok::<_, ControllerError>((
                    kr_cbor::to_canonical_vec(&ending.channel)
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?,
                    kr_cbor::to_canonical_vec(&ending.organisation_ids)
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?,
                ))
            })
            .transpose()?;
        let sequence = self.in_transaction(|connection| {
            still_admitted(connection)?;
            let sequence = self.put_policy(connection, &encoded)?;
            if let Some((channel, organisation_ids)) = &event {
                connection
                    .execute(
                        "INSERT INTO exclusive_management_events (at_ms, channel, organisation_ids)
                         VALUES (?1, ?2, ?3)",
                        params![
                            i64::try_from(now_ms).unwrap_or(i64::MAX),
                            channel,
                            organisation_ids
                        ],
                    )
                    .map_err(ControllerError::registry)?;
            }
            let kept = connection
                .execute(
                    "UPDATE authority_receipts SET result = ?3, recorded_at_ms = ?4
                      WHERE actor_id = ?1 AND action_id = ?2
                        AND result IS NULL AND refusal_code IS NULL",
                    params![
                        hold.key.0,
                        hold.key.1.as_slice(),
                        result,
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(ControllerError::registry)?;
            if kept == 0 {
                return Err(ControllerError::Uncertain {
                    detail: "this action already holds an outcome, so its change was not made"
                        .to_owned(),
                });
            }
            Ok(sequence)
        })?;
        self.keep_a_copy(sequence, policy);
        Ok(())
    }

    /// Every time exclusive management was turned off, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or one does not decode.
    pub fn exclusive_management_events(
        &self,
    ) -> Result<Vec<kr_protocol::organisation::ExclusiveManagementEvent>> {
        type Columns = (i64, i64, Vec<u8>, Vec<u8>);
        let rows: Vec<Columns> = self.with(|connection| {
            let mut statement = connection.prepare(
                "SELECT sequence, at_ms, channel, organisation_ids
                 FROM exclusive_management_events ORDER BY sequence",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<Columns>>>()?;
            Ok(rows)
        })?;
        let malformed = |what: &str| {
            ControllerError::InvalidArgument(format!(
                "an exclusive management event's {what} does not decode"
            ))
        };
        let limits = kr_cbor::Limits::DEFAULT;
        rows.into_iter()
            .map(|(sequence, at_ms, channel, organisation_ids)| {
                Ok(kr_protocol::organisation::ExclusiveManagementEvent {
                    sequence: kr_protocol::scalars::U64::new(
                        u64::try_from(sequence).map_err(|_| malformed("sequence"))?,
                    ),
                    at_ms: TimestampMs::new(u64::try_from(at_ms).map_err(|_| malformed("time"))?),
                    channel: kr_cbor::from_canonical_slice(&channel, &limits)
                        .map_err(|_| malformed("channel"))?,
                    organisation_ids: kr_cbor::from_canonical_slice(&organisation_ids, &limits)
                        .map_err(|_| malformed("organisations"))?,
                })
            })
            .collect()
    }

    /// Writes this host's policy for a presented membership lease, with the retained event of the
    /// binding the presentation made when it made one, in one transaction, so neither is on disk
    /// without the other.
    ///
    /// `still_admitted` runs inside the transaction, once this call holds the store's lock and
    /// before the first write. The wait for that lock can outlast the admission the presentation
    /// carries, so a check made before it says only what was true before the wait.
    ///
    /// # Errors
    ///
    /// Returns what `still_admitted` refuses with, and a storage error when either row cannot be
    /// written; then neither is.
    pub fn store_presentation(
        &self,
        policy: &StoredPolicy,
        event: Option<&BindingEvent>,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(policy)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // As the policy change for an action: the pause is before the store's locks.
        #[cfg(feature = "testing")]
        self.before_effect.wait();
        let sequence = self.in_transaction(|connection| {
            still_admitted()?;
            let sequence = self.put_policy(connection, &encoded)?;
            if let Some(event) = event {
                connection
                    .execute(
                        "INSERT INTO organisation_events
                             (organisation_id, device_id, account_id, device_key, lease_digest,
                              bound_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            event.organisation_id.get().as_bytes().as_slice(),
                            event.device_id.get().as_bytes().as_slice(),
                            event.account_id.as_str(),
                            event.device_key.as_bytes().as_slice(),
                            event.lease_digest.as_bytes().as_slice(),
                            i64::try_from(event.bound_at_ms).unwrap_or(i64::MAX),
                        ],
                    )
                    .map_err(ControllerError::registry)?;
            }
            Ok(sequence)
        })?;
        self.keep_a_copy(sequence, policy);
        Ok(())
    }

    /// Every retained organisation event, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or one does not decode.
    #[cfg(any(test, feature = "testing"))]
    pub fn organisation_events(&self) -> Result<Vec<BindingEvent>> {
        type Columns = (Vec<u8>, Vec<u8>, String, Vec<u8>, Vec<u8>, i64);
        let rows: Vec<Columns> = self.with(|connection| {
            let mut statement = connection.prepare(
                "SELECT organisation_id, device_id, account_id, device_key, lease_digest,
                        bound_at_ms
                 FROM organisation_events ORDER BY sequence",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<Columns>>>()?;
            Ok(rows)
        })?;
        let malformed =
            || ControllerError::InvalidArgument("an organisation event does not decode".to_owned());
        rows.into_iter()
            .map(
                |(
                    organisation_id,
                    device_id,
                    account_id,
                    device_key,
                    lease_digest,
                    bound_at_ms,
                )| {
                    Ok(BindingEvent {
                        organisation_id: kr_protocol::ids::OrganisationId::new(
                            kr_protocol::scalars::Uuid::from_bytes(
                                organisation_id.try_into().map_err(|_| malformed())?,
                            ),
                        ),
                        device_id: DeviceId::new(kr_protocol::scalars::Uuid::from_bytes(
                            device_id.try_into().map_err(|_| malformed())?,
                        )),
                        account_id: kr_protocol::ids::AccountId::new(&account_id)
                            .map_err(|_| malformed())?,
                        device_key: kr_protocol::scalars::AuthorisationKey::from_bytes(
                            device_key.try_into().map_err(|_| malformed())?,
                        ),
                        lease_digest: Digest256::from_bytes(
                            lease_digest.try_into().map_err(|_| malformed())?,
                        ),
                        bound_at_ms: u64::try_from(bound_at_ms).map_err(|_| malformed())?,
                    })
                },
            )
            .collect()
    }

    /// Records the deadline this host derived for one stored grant in the boot it is running in,
    /// on the machine's boot-scoped clock, as a paired device's is recorded
    /// ([`crate::service::net::devices::DeviceDirectory::record_grant_deadline`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be written.
    pub fn record_grant_deadline(
        &self,
        grant_id: GrantId,
        boot: &kr_protocol::identity::BootIdentity,
        deadline_boot_ms: u64,
    ) -> Result<()> {
        self.with(|connection| {
            connection.execute(
                "INSERT INTO grant_deadlines (grant_id, boot_value, deadline_boot_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (grant_id) DO UPDATE
                     SET boot_value = ?2, deadline_boot_ms = ?3",
                params![
                    grant_id.get().as_bytes().as_slice(),
                    boot.value.as_slice(),
                    i64::try_from(deadline_boot_ms).unwrap_or(i64::MAX),
                ],
            )
        })?;
        Ok(())
    }

    /// Returns the deadline this host derived for one stored grant in the boot it is running in.
    ///
    /// A deadline from an earlier boot is not returned: the clock it was measured on has gone with
    /// that boot.
    ///
    /// # Errors
    ///
    /// Returns an error when the table cannot be read.
    pub fn grant_deadline_in(
        &self,
        grant_id: GrantId,
        boot: &kr_protocol::identity::BootIdentity,
    ) -> Result<Option<u64>> {
        let row: Option<(Vec<u8>, i64)> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT boot_value, deadline_boot_ms FROM grant_deadlines WHERE grant_id = ?1",
                    params![grant_id.get().as_bytes().as_slice()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
        })?;
        Ok(row
            .filter(|(recorded, _)| recorded.as_slice() == boot.value.as_slice())
            .map(|(_, deadline)| u64::try_from(deadline).unwrap_or_default()))
    }

    /// Records that a stored grant was found to have run out, at `at_ms`.
    ///
    /// The first record stays, and a grant with one is never in force again in any boot, whatever
    /// the wall clock says ([`crate::service::net::lifetimes::GrantLifetimes::stored`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be written.
    pub fn record_grant_expiry(&self, grant_id: GrantId, at_ms: u64) -> Result<()> {
        self.with(|connection| {
            connection.execute(
                "UPDATE grants SET expired_at_ms = ?2
                  WHERE grant_id = ?1 AND expired_at_ms IS NULL",
                params![
                    grant_id.get().as_bytes().as_slice(),
                    i64::try_from(at_ms).unwrap_or(i64::MAX),
                ],
            )
        })?;
        Ok(())
    }

    /// When a stored grant was found to have run out, when it has been.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    pub fn grant_expired_at(&self, grant_id: GrantId) -> Result<Option<u64>> {
        let at: Option<Option<i64>> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT expired_at_ms FROM grants WHERE grant_id = ?1",
                    params![grant_id.get().as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .optional()
        })?;
        Ok(at.flatten().map(|at| u64::try_from(at).unwrap_or_default()))
    }

    /// Reads this host's stored authority-feed state, if it has one.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read or does not decode.
    pub fn stored_feed(&self) -> Result<Option<StoredFeed>> {
        self.stored("feed")
    }

    /// Writes this host's authority-feed state.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn store_feed(&self, feed: &StoredFeed) -> Result<()> {
        self.store("feed", feed)
    }

    /// Reads the feed's answer that this host was removed from it, when it gave one.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn stored_feed_removal(&self) -> Result<Option<crate::grants::durable::StoredRemoval>> {
        self.stored("feed_removal")
    }

    /// Writes down what this host holds about the feed that removed it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn store_feed_removal(
        &self,
        removal: &crate::grants::durable::StoredRemoval,
    ) -> Result<()> {
        self.store("feed_removal", removal)
    }

    fn stored<T: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        key: &str,
    ) -> Result<Option<T>> {
        let held: Option<Vec<u8>> = self.with(|connection| {
            connection
                .query_row(
                    "SELECT value FROM host_authority WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()
        })?;
        held.map(|bytes| {
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
        })
        .transpose()
    }

    fn store<T: serde::Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let encoded = kr_cbor::to_canonical_vec(value)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        self.with(|connection| {
            connection
                .execute(
                    "INSERT OR REPLACE INTO host_authority (key, value) VALUES (?1, ?2)",
                    params![key, encoded],
                )
                .map(|_| ())
        })
    }
}

type Row = Result<GrantRecord>;

/// The retained record that a device was bound to a member account in an organisation, by the
/// first verified lease it presented there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingEvent {
    /// The organisation.
    pub organisation_id: kr_protocol::ids::OrganisationId,
    /// The device that presented the lease.
    pub device_id: DeviceId,
    /// The member account it is bound to.
    pub account_id: kr_protocol::ids::AccountId,
    /// The authorisation key the lease named and the device proved.
    pub device_key: kr_protocol::scalars::AuthorisationKey,
    /// The SHA-256 digest of the lease that bound it.
    pub lease_digest: Digest256,
    /// When this host bound it, in UTC milliseconds.
    pub bound_at_ms: u64,
}

/// Checks a grant's parent inside a transaction the caller is already holding.
///
/// The parent has to exist, be **active**, be live, and be narrowed by the child. Active matters:
/// a proposal nobody has redeemed authorises nothing, so delegating from one would turn authority
/// that does not exist yet into authority that does. Live is decided at the effect
/// (`bound_at_effect`), not only at the moment the child was proposed: a parent that expired while
/// the delegation waited for this transaction delegates nothing.
///
/// Returns the parent's record, as it was read, or `None` for a grant with no parent.
fn check_parent(
    connection: &Connection,
    record: &GrantRecord,
    bound_passed: impl FnOnce(GrantId, GrantExpiry, u64) -> Result<bool>,
) -> Result<Option<GrantRecord>> {
    let Some(parent_grant_id) = record.grant.parent_grant_id.as_ref().copied() else {
        return Ok(None);
    };
    let parent = read_one(connection, parent_grant_id)?.ok_or_else(|| {
        ControllerError::PermissionDenied {
            detail: "this grant names a parent this host does not hold".to_owned(),
        }
    })?;
    if !parent.is_active() {
        return Err(ControllerError::PermissionDenied {
            detail: "the grant this one delegates from has not been redeemed, so it carries \
                     nothing to delegate"
                .to_owned(),
        });
    }
    if parent.revoked_at_ms.is_some() {
        return Err(ControllerError::PermissionDenied {
            detail: "the grant this one delegates from has been revoked".to_owned(),
        });
    }
    if bound_passed(parent_grant_id, parent.grant.expiry, record.issued_at_ms)? {
        return Err(ControllerError::PermissionDenied {
            detail: "the grant this one delegates from has expired".to_owned(),
        });
    }
    if !record.grant.narrows(&parent.grant) {
        return Err(ControllerError::PermissionDenied {
            detail: "a delegated grant narrows its parent; it never extends one".to_owned(),
        });
    }
    Ok(Some(parent))
}

/// What a share's issue read of the grant it delegates from, before it read the counter.
enum Delegation {
    /// The share stands under no grant. A share that asked for no reach is not read against one.
    Root,
    /// The share stands under a grant with this bound and this stored point.
    Under {
        bound_ms: u64,
        point: Option<crate::attention::order::StartPoint>,
    },
}

/// The record of the one boot a reach is decided in: what the issue's own reading found of it.
struct OneBoot {
    epoch: kr_protocol::ids::BootEpoch,
    state: crate::attention::order::BootState,
}

impl crate::attention::order::BootOrder for OneBoot {
    fn state(&self, epoch: kr_protocol::ids::BootEpoch) -> crate::attention::order::BootState {
        if epoch == self.epoch {
            self.state
        } else {
            crate::attention::order::BootState::Unknown
        }
    }
}

/// The reading a reach may not go below, or `None` when the share gets no reach.
///
/// `point` is the share's own point, taken at the issue, and `state` what the issue's reading found
/// of its boot. A share under no grant has no floor. A share under a grant reaches back no further
/// than that grant is served, and only in the grant's own boot: the grant's reading is the floor
/// when the grant's own rule serves the reading of the issue, and there is no reach when the grant
/// has no point, is in another boot (which the issue's reading says nothing about), or is not
/// served that reading, which is the case of a tie, of a bound later than the grant's point, and of
/// a boot the host cannot place.
fn reach_floor(
    delegation: &Delegation,
    point: &crate::attention::order::StartPoint,
    state: crate::attention::order::BootState,
) -> Option<u64> {
    let (bound_ms, parent) = match delegation {
        Delegation::Root => return Some(0),
        Delegation::Under { point: None, .. } => return None,
        Delegation::Under {
            bound_ms,
            point: Some(parent),
        } => (*bound_ms, parent),
    };
    if parent.boot_epoch != point.boot_epoch {
        return None;
    }
    let boots = OneBoot {
        epoch: point.boot_epoch,
        state,
    };
    parent
        .serves(bound_ms, point.boot_epoch, point.boot_ms, &boots)
        .then_some(parent.boot_ms)
}

/// Whether a writer other than the issue may give `grant` a start point now.
///
/// A grant that names sessions is pointed only when the host holds the worker of every one of them
/// (`reached`), since only a worker the host has reached since it started is known to have begun
/// in this boot; a grant that names every session or none is not held back. The caller takes the
/// set before it waits for any lock, and the store never asks for it.
fn points_for(grant: &Grant, reached: &BTreeSet<SessionId>) -> bool {
    match &grant.session_selector {
        kr_protocol::grant::SessionSelector::These { session_ids } => session_ids
            .into_iter()
            .all(|session_id| reached.contains(session_id)),
        kr_protocol::grant::SessionSelector::Any | kr_protocol::grant::SessionSelector::None => {
            true
        }
    }
}

/// How many grants of the delegation tree `member` belongs to are not revoked, or are revoked with
/// their fence still owed, proposals included: the grants a revocation of the tree can reach.
///
/// The tree is everything below the grant that has no parent in this store, found from `member` up
/// and counted from there down. Every row the walk touches, up or down, counted or not, is judged
/// like any other read of a grant: a tree that holds a row this build cannot read is refused with
/// that row's refusal, so a limit decision never rests on a copy column that disagrees with its
/// record. The walk follows the parent column, so a damaged parent column can hide the rows below
/// it from the count; those rows are not placed in any tree, and every owner's revocation
/// withdraws them.
fn live_in_tree(connection: &Connection, member: GrantId) -> Result<usize> {
    let mut statement = connection
        .prepare(concat!(
            "WITH RECURSIVE up(id, parent) AS (
                 SELECT grant_id, parent_grant_id FROM grants WHERE grant_id = ?1
                 UNION
                 SELECT g.grant_id, g.parent_grant_id FROM grants g JOIN up ON g.grant_id = up.parent
             ),
             down(id) AS (
                 SELECT id FROM up
                  WHERE parent IS NULL OR parent NOT IN (SELECT grant_id FROM grants)
                 UNION
                 SELECT g.grant_id FROM grants g JOIN down ON g.parent_grant_id = down.id
             )
             SELECT ",
            grant_columns!(),
            ", (g.grant_id IN (SELECT id FROM down)) AS in_the_tree,
                (g.revoked_at_ms IS NULL
                 OR g.revoked_at_ms IN (SELECT recorded_at_ms FROM fence_debt)) AS reachable
             FROM grants g
             WHERE g.grant_id IN (SELECT id FROM up) OR g.grant_id IN (SELECT id FROM down)"
        ))
        .map_err(ControllerError::registry)?;
    let rows: Vec<(Result<Judged>, bool, bool)> = statement
        .query_map(params![member.get().as_bytes().as_slice()], |row| {
            Ok((judge_row(row), row.get(9)?, row.get(10)?))
        })
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(ControllerError::registry)?;
    let mut counted = 0_usize;
    for (judged, in_the_tree, reachable) in rows {
        if let Judged::Damaged(damage) = judged? {
            return Err(damage.refusal());
        }
        counted = counted.saturating_add(usize::from(in_the_tree && reachable));
    }
    Ok(counted)
}

/// The refusal of a grant a full delegation tree cannot take.
fn tree_is_full() -> ControllerError {
    ControllerError::Refused {
        code: kr_protocol::error::ErrorCode::QuotaExceeded,
        detail: format!(
            "a share holds at most {MAX_GRANTS_PER_TREE} grants, counting itself and everything \
             delegated from it; withdraw some of them first"
        ),
    }
}

/// Writes one grant row inside a transaction the caller is already holding.
///
/// A grant delegated from another is refused when its tree already holds [`MAX_GRANTS_PER_TREE`]
/// that are not revoked or are revoked with their fence still owed. Every grant row is written
/// here: a delegation, a transfer's replacement and a voice grant are refused into a full tree
/// as a delegation is.
fn write_grant(connection: &Connection, record: &GrantRecord, encoded: &[u8]) -> Result<()> {
    if let Some(parent) = record.grant.parent_grant_id.as_ref()
        && live_in_tree(connection, *parent)? >= MAX_GRANTS_PER_TREE
    {
        return Err(tree_is_full());
    }
    let written = connection
        .execute(
            "INSERT OR IGNORE INTO grants (
                 grant_id, parent_grant_id, recipient_device_id, session_id, grant,
                 issued_at_ms, activated_at_ms, revoked_at_ms, revoked_by_parent
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL)",
            params![
                record.grant.grant_id.get().as_bytes().as_slice(),
                record
                    .grant
                    .parent_grant_id
                    .as_ref()
                    .map(|parent| parent.get().as_bytes().to_vec()),
                record.grant.recipient_device_id.get().as_bytes().as_slice(),
                record
                    .session_id
                    .map(|session| session.get().as_bytes().to_vec()),
                encoded,
                i64::try_from(record.issued_at_ms).unwrap_or(i64::MAX),
                record
                    .activated_at_ms
                    .map(|at| i64::try_from(at).unwrap_or(i64::MAX)),
            ],
        )
        .map_err(ControllerError::registry)?;
    if written == 0 {
        return Err(ControllerError::InvalidArgument(
            "that grant identity is already in use".to_owned(),
        ));
    }
    Ok(())
}

/// One invitation's record, on a connection the caller is already holding.
fn read_invitation_within(
    connection: &Connection,
    invitation_id: InvitationId,
) -> Result<Option<InvitationRecord>> {
    let row: Option<Result<InvitationRecord>> = connection
        .query_row(
            "SELECT preview, issuer_device_id, state, redeemed_by, issued_at_ms,
                    grant_id, recipient_device_id, invitation_id
             FROM session_invitations WHERE invitation_id = ?1",
            params![invitation_id.get().as_bytes().as_slice()],
            |row| Ok(read_invitation(row)),
        )
        .optional()
        .map_err(ControllerError::registry)?;
    row.transpose()
}

/// Settles an invitation's state inside a transaction the caller is already holding.
fn settle_invitation(
    connection: &Connection,
    invitation_id: InvitationId,
    state: InvitationState,
) -> Result<()> {
    connection
        .execute(
            "UPDATE session_invitations SET state = ?2 WHERE invitation_id = ?1 AND state = 'open'",
            params![invitation_id.get().as_bytes().as_slice(), state.as_str()],
        )
        .map(|_| ())
        .map_err(ControllerError::registry)
}

/// The key one actor's action is claimed under.
fn claim_key(actor_id: &ActorId, action_id: ActionId) -> ClaimKey {
    (actor_id.as_str().to_owned(), *action_id.get().as_bytes())
}

/// Writes what one action's revocation withdrew beside its claim, inside the transaction that
/// withdrew it.
///
/// Once: the row takes it only while it holds no outcome and no withdrawal. A claim with no row to
/// take it refuses, and the withdrawal with it, because a withdrawal the claim does not record
/// would read later as one that never happened.
fn record_withdrawal(
    connection: &Connection,
    hold: &ClaimHold,
    withdrawn: &[GrantId],
) -> Result<()> {
    let encoded = kr_cbor::to_canonical_vec(&withdrawn)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    let written = connection
        .execute(
            "UPDATE authority_receipts SET withdrawn = ?3
              WHERE actor_id = ?1 AND action_id = ?2
                AND result IS NULL AND refusal_code IS NULL AND withdrawn IS NULL",
            params![hold.key.0, hold.key.1.as_slice(), encoded],
        )
        .map_err(ControllerError::registry)?;
    if written == 1 {
        Ok(())
    } else {
        Err(ControllerError::Storage {
            operation: "record a revocation beside its action's claim",
            detail: "the action's claim holds no row that can take it".to_owned(),
        })
    }
}

/// Writes what one action produced beside its claim, inside the transaction that produced it.
///
/// Once: the row takes it only while it holds no outcome. A claim with no row to take it refuses,
/// and the effect with it, because an effect whose answer the claim does not record would read
/// later as one nobody can answer.
fn record_result(
    connection: &Connection,
    hold: &ClaimHold,
    result: &[u8],
    now_ms: u64,
) -> Result<()> {
    let written = connection
        .execute(
            "UPDATE authority_receipts SET result = ?3, recorded_at_ms = ?4
              WHERE actor_id = ?1 AND action_id = ?2
                AND result IS NULL AND refusal_code IS NULL",
            params![
                hold.key.0,
                hold.key.1.as_slice(),
                result,
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )
        .map_err(ControllerError::registry)?;
    if written == 1 {
        Ok(())
    } else {
        Err(ControllerError::Storage {
            operation: "record an answer beside its action's claim",
            detail: "the action's claim holds no row that can take it".to_owned(),
        })
    }
}

/// What a fresh share is told when an earlier share of the same session to the same device, by
/// the same actor, holds its subject: still running, or ended without its store saying whether it
/// wrote anything.
fn the_share_that_holds_it(earlier: ActionId, doubtful: bool) -> String {
    if doubtful {
        format!(
            "an earlier share of this session to this device, action {earlier}, ended after its \
             store failed, so this host may not hold a complete record of it; ask again under \
             that action for what it wrote, and a new share of this session to this device waits \
             until the host restarts"
        )
    } else {
        format!(
            "an earlier share of this session to this device, action {earlier}, has not ended; \
             once it has, ask again under that action, which says what it did, and share again \
             only if it did nothing"
        )
    }
}

/// One claim row, as the store reads it back: the digest, the result once there is one, and the
/// refusal's code and words once there is one of those.
type ClaimRow = (
    Vec<u8>,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
);

/// What the store holds about one claimed action, on a connection the caller holds.
///
/// `live` is asked while the connection is held, which is the lock a result is recorded under, so
/// an attempt that recorded its result and then released its hold is read as answered.
fn read_claim(
    connection: &Connection,
    key: &ClaimKey,
    payload_digest: &Digest256,
    live: &LiveClaims,
) -> Result<Option<ActionRecord>> {
    let held: Option<ClaimRow> = connection
        .query_row(
            "SELECT payload_digest, result, refusal_code, refusal_detail, reads
               FROM authority_receipts
              WHERE actor_id = ?1 AND action_id = ?2",
            params![key.0, key.1.as_slice()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(ControllerError::registry)?;
    let Some((digest, result, refusal_code, refusal_detail, reads)) = held else {
        return Ok(None);
    };
    if digest.as_slice() != payload_digest.as_bytes() {
        return Err(ControllerError::IdConflict {
            token: ActionId::new(kr_protocol::scalars::Uuid::from_bytes(key.1)).to_string(),
        });
    }
    if let Some(result) = result {
        return Ok(Some(ActionRecord::Answered { result, reads }));
    }
    if let Some(code) = refusal_code {
        // A refusal kept under a code this build cannot read is the record of an action that was
        // claimed, so what it did is not known. It is not a refusal of the request now asked, which
        // a caller takes for the host's word that nothing was done.
        let reading = CodeReading::of_text(&code);
        let Some(CodeReading::Known(code)) = reading else {
            let sentence = "this host's record of what this action did is a refusal under a code \
                            this build cannot read, so what the action did is not known; asking \
                            again under the same action meets the same record";
            return Err(ControllerError::Uncertain {
                detail: reading.map_or_else(|| sentence.to_owned(), |code| code.naming(sentence)),
            });
        };
        return Ok(Some(ActionRecord::Refused {
            code,
            detail: refusal_detail.unwrap_or_default(),
        }));
    }
    if live.held().contains_key(key) {
        return Ok(Some(ActionRecord::InFlight));
    }
    Ok(Some(ActionRecord::Unfinished))
}

/// Brings a receipts table an earlier build wrote to the shape this one reads, once.
///
/// Three earlier shapes exist. One carried a lease column, from when a later attempt could take over
/// a claim whose lease had run out; that column goes, and nothing reads it. The first two lacked the
/// columns a refusal and a revocation's withdrawal are kept in, which are added empty. The third
/// lacked the column that keeps what a revocation's result read beside it, which is added empty: a
/// result kept without it reads as one whose entries' reads are not known. The rows stay as
/// they were: a claim with no result in either shape belongs to an attempt that ended with the
/// daemon that wrote it, which is what a row with no result and no hold reads as. Such a claim's
/// revocation may have withdrawn grants without saying which, so its withdrawal is marked as one
/// this host does not know (an empty value), rather than left reading as a revocation that
/// withdrew nothing ([`GrantDirectory::recorded_withdrawal`]).
///
/// One immediate transaction, which reads the shape inside it, so two processes opening one store
/// at once change it once.
///
/// Remove this upgrade once no supported upgrade starts from a build that wrote the receipts table
/// with the lease column or without the refusal, withdrawal and reads columns.
fn migrate_receipts(connection: &Connection) -> Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    let columns: BTreeSet<String> = transaction
        .prepare("SELECT name FROM pragma_table_info('authority_receipts')")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<String>>>()
        })
        .map_err(ControllerError::registry)?;
    if columns.contains("leased_at_ms") {
        transaction
            .execute_batch("ALTER TABLE authority_receipts DROP COLUMN leased_at_ms;")
            .map_err(ControllerError::registry)?;
    }
    if !columns.contains("refusal_code") {
        transaction
            .execute_batch(
                "ALTER TABLE authority_receipts ADD COLUMN refusal_code TEXT;
                 ALTER TABLE authority_receipts ADD COLUMN refusal_detail TEXT;",
            )
            .map_err(ControllerError::registry)?;
    }
    if !columns.contains("withdrawn") {
        transaction
            .execute_batch(
                "ALTER TABLE authority_receipts ADD COLUMN withdrawn BLOB;
                 UPDATE authority_receipts SET withdrawn = x''
                  WHERE result IS NULL AND refusal_code IS NULL;",
            )
            .map_err(ControllerError::registry)?;
    }
    if !columns.contains("reads") {
        transaction
            .execute_batch("ALTER TABLE authority_receipts ADD COLUMN reads BLOB;")
            .map_err(ControllerError::registry)?;
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// Brings the answers stored for earlier revocations to the shape this build reads, once.
///
/// An earlier build kept a revocation's answer whole: every grant it withdrew, every worker, and
/// every action name each worker held, with no total beside any list. Such an answer was larger
/// than one control frame can carry when the revocation was large, and a caller asking again was
/// given it back and could not decode it. This build cuts an answer to what a frame carries and
/// says how many each list held. A stored answer in the earlier shape is cut the same way and
/// written in this build's shape, its totals counted from the lists it held, so it is read back
/// as an answer made now would be; a row that is not a revocation's answer in the earlier shape is
/// left as it is. The rewritten row keeps its claim and its time.
///
/// One immediate transaction, so two processes opening one store change a row once, and a row
/// already in this build's shape does not decode as the earlier one and is not touched, so a second
/// open writes nothing.
///
/// Remove this upgrade, with [`EarlierRevocationResult`], once no supported upgrade starts from a
/// build that stored a revocation's answer without totals.
fn migrate_revocation_answers(connection: &Connection) -> Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    // A revocation's answer names its grants under `revoked_grants`, so a result that holds no such
    // text is not one. What holds it is decided by the decode below, which accepts only the earlier
    // shape: an answer in this build's shape carries a field the earlier one did not, and is left as
    // it is.
    // The keys only: each result is read when its turn comes, so no more than one is held at once.
    let candidates: Vec<(String, Vec<u8>)> = transaction
        .prepare(
            "SELECT actor_id, action_id FROM authority_receipts
              WHERE result IS NOT NULL
                AND instr(result, CAST('revoked_grants' AS BLOB)) > 0",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(ControllerError::registry)?;
    let mut rewritten = 0_usize;
    for (actor_id, action_id) in candidates {
        let stored: Vec<u8> = transaction
            .query_row(
                "SELECT result FROM authority_receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id],
                |row| row.get(0),
            )
            .map_err(ControllerError::registry)?;
        // Bounded by the row's own length: an answer an earlier build wrote may be larger than a
        // message's limits, and is read whole here to be cut.
        let limits = kr_cbor::Limits {
            max_message_len: stored.len(),
            max_items: stored.len(),
            max_collection_len: stored.len(),
            ..kr_cbor::Limits::DEFAULT
        };
        let Ok(earlier) =
            kr_cbor::from_canonical_slice::<EarlierRevocationResult>(&stored, &limits)
        else {
            continue;
        };
        let cut = earlier.cut();
        let encoded = kr_cbor::to_canonical_vec(&cut)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        transaction
            .execute(
                "UPDATE authority_receipts SET result = ?3 WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id, encoded],
            )
            .map_err(ControllerError::registry)?;
        rewritten += 1;
    }
    if rewritten > 0 {
        eprintln!(
            "kr-controller: {rewritten} stored revocation answer{} cut to what one answer carries",
            if rewritten == 1 { " was" } else { "s were" }
        );
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// Brings the answers stored for earlier delegations to the shape this build reads, once.
///
/// An earlier build kept a delegation's answer as the delegation id and what became of it. This
/// build also keeps what the host read the spoken words to ask for: the action and the session. A
/// stored answer in the earlier shape is written in this build's shape with neither, and a repeat
/// of it is answered as it was kept.
///
/// One kind of answer cannot keep its shape. A delegation performed under an earlier build was a
/// read of a session, whose content the answer carries, and a repeat of a read is answered by
/// reading the session again under the authority that stands then. The earlier answer does not
/// name the session, so there is nothing to read again, and giving the content back as it was kept
/// would give it back under an authority that may have ended. Such an answer is forgotten instead:
/// its claim stays and its result goes, which is what a claim whose attempt ended without recording
/// its answer reads as, so a repeat is told the outcome is not known and nothing is performed or
/// given again.
///
/// One immediate transaction, so two processes opening one store change a row once, and a row
/// already in this build's shape does not decode as the earlier one and is not touched, so a second
/// open writes nothing.
///
/// Remove this upgrade, with [`EarlierDelegationResult`], once no supported upgrade starts from a
/// build that stored a delegation's answer without the action it was read to ask for.
fn migrate_delegation_answers(connection: &Connection) -> Result<()> {
    use kr_protocol::voice::{VoiceDelegateResult, VoiceDelegationOutcome};

    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    // A delegation's answer names its identifier under `delegation_id`, so a result that holds no
    // such text is not one. What holds it is decided by the decode below, which accepts only the
    // earlier shape.
    let candidates: Vec<(String, Vec<u8>)> = transaction
        .prepare(
            "SELECT actor_id, action_id FROM authority_receipts
              WHERE result IS NOT NULL
                AND instr(result, CAST('delegation_id' AS BLOB)) > 0",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(ControllerError::registry)?;
    let (mut kept, mut forgotten) = (0_usize, 0_usize);
    for (actor_id, action_id) in candidates {
        let stored: Vec<u8> = transaction
            .query_row(
                "SELECT result FROM authority_receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id],
                |row| row.get(0),
            )
            .map_err(ControllerError::registry)?;
        let Ok(earlier) = kr_cbor::from_canonical_slice::<EarlierDelegationResult>(
            &stored,
            &kr_cbor::Limits::DEFAULT,
        ) else {
            continue;
        };
        if matches!(earlier.outcome, VoiceDelegationOutcome::Performed { .. }) {
            transaction
                .execute(
                    "UPDATE authority_receipts SET result = NULL, recorded_at_ms = NULL
                      WHERE actor_id = ?1 AND action_id = ?2",
                    params![actor_id, action_id],
                )
                .map_err(ControllerError::registry)?;
            forgotten += 1;
            continue;
        }
        let current = VoiceDelegateResult {
            delegation_id: earlier.delegation_id,
            action: Nullable::null(),
            session_id: Nullable::null(),
            outcome: earlier.outcome,
        };
        let encoded = kr_cbor::to_canonical_vec(&current)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        transaction
            .execute(
                "UPDATE authority_receipts SET result = ?3 WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id, encoded],
            )
            .map_err(ControllerError::registry)?;
        kept += 1;
    }
    if kept + forgotten > 0 {
        eprintln!(
            "kr-controller: {kept} stored delegation answer{} brought to the shape this build \
             reads, and {forgotten} read{} forgotten because the session it read is not recorded",
            if kept == 1 { "" } else { "s" },
            if forgotten == 1 { " was" } else { "s were" }
        );
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// A delegation's answer as earlier builds stored it: no action and no session. It lives inside
/// the upgrade and nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierDelegationResult {
    delegation_id: kr_protocol::voice::VoiceDelegationId,
    outcome: kr_protocol::voice::VoiceDelegationOutcome,
}

/// Brings the answers stored for earlier voice stops and voice grant changes to the shape this
/// build reads, once.
///
/// An earlier build kept the answer to a stop and to a replacement of a voice grant without the
/// barrier of the fence the withdrawal owed. This build keeps it, null when the withdrawal owed
/// none. A stored answer in the earlier shape is written in this build's shape with no barrier,
/// which is what it said: the earlier build reported none, and a repeat of the action is answered
/// as it was kept.
///
/// One immediate transaction, so two processes opening one store change a row once, and a row
/// already in this build's shape does not decode as the earlier one and is not touched, so a second
/// open writes nothing.
///
/// Remove this upgrade, with [`EarlierVoiceStopResult`] and [`EarlierVoiceGrantResult`], once no
/// supported upgrade starts from a build that stored these answers without a barrier.
fn migrate_voice_barrier_answers(connection: &Connection) -> Result<()> {
    use kr_protocol::voice::{VoiceGrantResult, VoiceStopResult};

    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    // Each answer names a field no other kept answer does; what holds the name is decided by the
    // decodes below, which accept only the earlier shapes.
    let candidates: Vec<(String, Vec<u8>)> = transaction
        .prepare(
            "SELECT actor_id, action_id FROM authority_receipts
              WHERE result IS NOT NULL
                AND (instr(result, CAST('sessions_left_running' AS BLOB)) > 0
                  OR instr(result, CAST('not_held_by_device' AS BLOB)) > 0)",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(ControllerError::registry)?;
    let mut brought = 0_usize;
    for (actor_id, action_id) in candidates {
        let stored: Vec<u8> = transaction
            .query_row(
                "SELECT result FROM authority_receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id],
                |row| row.get(0),
            )
            .map_err(ControllerError::registry)?;
        let limits = kr_cbor::Limits::DEFAULT;
        let current = if let Ok(earlier) =
            kr_cbor::from_canonical_slice::<EarlierVoiceStopResult>(&stored, &limits)
        {
            kr_cbor::to_canonical_vec(&VoiceStopResult {
                voice_session_id: earlier.voice_session_id,
                revoked_grant_id: earlier.revoked_grant_id,
                revoked_at_ms: earlier.revoked_at_ms,
                broker_notified: earlier.broker_notified,
                sessions_left_running: earlier.sessions_left_running,
                barrier: Nullable::null(),
            })
        } else if let Ok(earlier) =
            kr_cbor::from_canonical_slice::<EarlierVoiceGrantResult>(&stored, &limits)
        {
            kr_cbor::to_canonical_vec(&VoiceGrantResult {
                grant_id: earlier.grant_id,
                device_id: earlier.device_id,
                statement: earlier.statement,
                not_held_by_device: earlier.not_held_by_device,
                barrier: Nullable::null(),
            })
        } else {
            continue;
        }
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        transaction
            .execute(
                "UPDATE authority_receipts SET result = ?3 WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id, current],
            )
            .map_err(ControllerError::registry)?;
        brought += 1;
    }
    if brought > 0 {
        eprintln!(
            "kr-controller: {brought} stored voice answer{} brought to the shape this build reads",
            if brought == 1 { "" } else { "s" },
        );
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// Brings the kept answers of `voice.start` to the shape this build reads.
///
/// The one kept type that moved is `VoiceStartResult`, through the `VoiceSessionDescriptor` of its
/// `started` outcome: an earlier build kept the managed broker's origin, the control path and the
/// heartbeat interval as three members of the descriptor, and this build keeps how the device
/// reaches the call's control as one union, `control`. A call that earlier build started was
/// controlled at the broker, so each such answer is written with `control.broker` holding those
/// three values. Every other outcome of the answer is unchanged, and so is every other kept type.
///
/// An older release passes an answer this step rewrote through as an answer it recorded, so a
/// repeat of that start is still not performed again; an older typed client cannot decode the
/// rewritten descriptor.
///
/// It runs on the connection it is given and begins no transaction: the registry's step to schema
/// version 25 calls it inside the one immediate transaction that also writes the version, so the
/// answers and the version are both on disk or neither is, and two processes opening one registry
/// change a row once. An answer is written only when its new shape decodes as this build's
/// `VoiceStartResult`, and one already in this build's shape does not decode as the earlier one
/// and is not touched, so a second run writes nothing. It returns how many answers it wrote.
///
/// Remove this upgrade, with [`EarlierVoiceStartResult`], once no supported upgrade starts from a
/// build that kept a start's descriptor with the broker's members.
pub(crate) fn migrate_voice_start_answers(connection: &Connection) -> Result<usize> {
    use kr_protocol::voice::{
        VoiceSessionControl, VoiceSessionDescriptor, VoiceStartOutcome, VoiceStartResult,
    };

    let candidates: Vec<(String, Vec<u8>)> = connection
        .prepare(
            "SELECT actor_id, action_id FROM authority_receipts
              WHERE result IS NOT NULL
                AND instr(result, CAST('broker_origin' AS BLOB)) > 0",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(ControllerError::registry)?;
    let mut brought = 0_usize;
    for (actor_id, action_id) in candidates {
        let stored: Vec<u8> = connection
            .query_row(
                "SELECT result FROM authority_receipts WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id],
                |row| row.get(0),
            )
            .map_err(ControllerError::registry)?;
        let limits = kr_cbor::Limits::DEFAULT;
        let Ok(earlier) =
            kr_cbor::from_canonical_slice::<EarlierVoiceStartResult>(&stored, &limits)
        else {
            continue;
        };
        let EarlierVoiceStartOutcome::Started { session } = earlier.outcome;
        let current = VoiceStartResult {
            outcome: VoiceStartOutcome::Started {
                session: Box::new(VoiceSessionDescriptor {
                    voice_session_id: session.voice_session_id,
                    grant_id: session.grant_id,
                    statement: session.statement,
                    session_ids: session.session_ids,
                    call_id: session.call_id,
                    provider_session_id: session.provider_session_id,
                    answer_sdp: session.answer_sdp,
                    model: session.model,
                    control: VoiceSessionControl::Broker {
                        origin: session.broker_origin,
                        control_path: session.control_path,
                        heartbeat_seconds: session.heartbeat_seconds,
                    },
                    closes_at_ms: session.closes_at_ms,
                    disclosure: session.disclosure,
                }),
            },
        };
        let written = kr_cbor::to_canonical_vec(&current)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // Only an answer this build reads is written.
        if kr_cbor::from_canonical_slice::<VoiceStartResult>(&written, &limits).is_err() {
            continue;
        }
        connection
            .execute(
                "UPDATE authority_receipts SET result = ?3 WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id, action_id, written],
            )
            .map_err(ControllerError::registry)?;
        brought += 1;
    }
    Ok(brought)
}

/// A started voice session's answer as earlier builds stored it: the broker's members beside the
/// rest of the descriptor. It lives inside the upgrade and nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierVoiceStartResult {
    outcome: EarlierVoiceStartOutcome,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum EarlierVoiceStartOutcome {
    Started {
        session: Box<EarlierVoiceSessionDescriptor>,
    },
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierVoiceSessionDescriptor {
    voice_session_id: kr_protocol::ids::VoiceSessionId,
    grant_id: GrantId,
    statement: kr_protocol::voice::VoiceGrantStatement,
    session_ids: kr_protocol::scalars::CanonicalSet<SessionId>,
    call_id: String,
    provider_session_id: String,
    answer_sdp: String,
    model: String,
    broker_origin: String,
    control_path: String,
    heartbeat_seconds: u32,
    closes_at_ms: TimestampMs,
    disclosure: Vec<String>,
}

/// The answer an earlier build kept for a `voice.start`, for the cases that run the registry's
/// chain over a file that holds one.
#[cfg(test)]
pub(crate) mod earlier_start_answer {
    use kr_protocol::scalars::{TimestampMs, Uuid};
    use kr_protocol::voice::{VoiceAction, VoiceGrantStatement, VoiceStartResult};

    use super::{
        EarlierVoiceSessionDescriptor, EarlierVoiceStartOutcome, EarlierVoiceStartResult, GrantId,
        SessionId,
    };

    /// The bytes an earlier build kept for a call it started at the managed broker.
    pub(crate) fn kept() -> Vec<u8> {
        let actions: kr_protocol::scalars::CanonicalSet<VoiceAction> =
            [VoiceAction::Status].into_iter().collect();
        kr_cbor::to_canonical_vec(&EarlierVoiceStartResult {
            outcome: EarlierVoiceStartOutcome::Started {
                session: Box::new(EarlierVoiceSessionDescriptor {
                    voice_session_id: kr_protocol::ids::VoiceSessionId::new(Uuid::from_bytes(
                        [0x81; 16],
                    )),
                    grant_id: GrantId::new(Uuid::from_bytes([0x82; 16])),
                    statement: VoiceGrantStatement::of(&actions),
                    session_ids: [SessionId::new(Uuid::from_bytes([0x83; 16]))]
                        .into_iter()
                        .collect(),
                    call_id: "call_1".to_owned(),
                    provider_session_id: "live_1".to_owned(),
                    answer_sdp: "v=0".to_owned(),
                    model: "gpt-live-1".to_owned(),
                    broker_origin: "https://voice.example".to_owned(),
                    control_path: "/v1/calls/call_1/control".to_owned(),
                    heartbeat_seconds: 7,
                    closes_at_ms: TimestampMs::new(1_700_000_900_000),
                    disclosure: vec!["a line".to_owned()],
                }),
            },
        })
        .expect("the earlier shape encodes")
    }

    /// Whether `bytes` are an answer in the shape an earlier build kept, which this build's
    /// reader refuses.
    pub(crate) fn is_earlier(bytes: &[u8]) -> bool {
        let limits = kr_cbor::Limits::DEFAULT;
        kr_cbor::from_canonical_slice::<EarlierVoiceStartResult>(bytes, &limits).is_ok()
            && kr_cbor::from_canonical_slice::<VoiceStartResult>(bytes, &limits).is_err()
    }
}

/// A voice stop's answer as earlier builds stored it: no barrier. It lives inside the upgrade and
/// nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierVoiceStopResult {
    voice_session_id: kr_protocol::ids::VoiceSessionId,
    revoked_grant_id: GrantId,
    revoked_at_ms: TimestampMs,
    broker_notified: bool,
    sessions_left_running: kr_protocol::scalars::CanonicalSet<SessionId>,
}

/// A voice grant change's answer as earlier builds stored it: no barrier. It lives inside the
/// upgrade and nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierVoiceGrantResult {
    grant_id: GrantId,
    device_id: DeviceId,
    statement: kr_protocol::voice::VoiceGrantStatement,
    not_held_by_device: kr_protocol::scalars::CanonicalSet<kr_protocol::voice::VoiceAction>,
}

/// A revocation's answer as earlier builds stored it: every list whole and no totals. It lives
/// inside the upgrade and nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierRevocationResult {
    authority_revision: kr_protocol::ids::AuthorityRevision,
    revoked_grants: kr_protocol::scalars::CanonicalSet<GrantId>,
    barrier: EarlierRevocationBarrier,
}

/// The barrier inside an earlier answer.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierRevocationBarrier {
    authority_revision: kr_protocol::ids::AuthorityRevision,
    workers: Vec<EarlierWorkerBarrier>,
}

/// One worker's half of an earlier answer.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierWorkerBarrier {
    session_id: SessionId,
    state: kr_protocol::action::BarrierState,
    acknowledged_revision: Nullable<kr_protocol::ids::AuthorityRevision>,
    rejected_actions: Vec<kr_protocol::action::FencedAction>,
    possibly_executed: Vec<kr_protocol::action::PossiblyExecutedAction>,
    omitted_actions: kr_protocol::scalars::U64,
    names_pending: kr_protocol::scalars::U64,
    detail: String,
}

impl EarlierRevocationResult {
    /// This answer in this build's shape: each total counted from the list it was beside, and
    /// every list cut to what one answer carries.
    fn cut(self) -> kr_protocol::sharing::RevocationResult {
        use kr_protocol::action::{RevocationBarrier, WorkerBarrier};
        use kr_protocol::scalars::U64;

        let workers = self
            .barrier
            .workers
            .into_iter()
            .map(|worker| WorkerBarrier {
                session_id: worker.session_id,
                state: worker.state,
                acknowledged_revision: worker.acknowledged_revision,
                rejected_actions_total: U64::new(worker.rejected_actions.len() as u64),
                rejected_actions: worker.rejected_actions,
                possibly_executed_total: U64::new(worker.possibly_executed.len() as u64),
                possibly_executed: worker.possibly_executed,
                omitted_actions: worker.omitted_actions,
                names_pending: worker.names_pending,
                detail: worker.detail,
            })
            .collect();
        kr_protocol::sharing::RevocationResult::bounded(
            self.authority_revision,
            self.revoked_grants.iter().copied(),
            RevocationBarrier::new(self.barrier.authority_revision, workers),
        )
    }
}

/// Adds the stored grants' expiry tombstone to a `grants` table an earlier build created without
/// it. Every row gains an empty tombstone: no earlier build recorded a stored grant's end, and
/// each is decided again from its expiry the first time anything asks in this boot.
///
/// One immediate transaction, which reads the shape inside it, so two processes opening one store
/// at once change it once. Remove it once no supported upgrade starts from a build whose `grants`
/// table lacks the column.
fn migrate_grants(connection: &Connection) -> Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    let columns: BTreeSet<String> = transaction
        .prepare("SELECT name FROM pragma_table_info('grants')")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<String>>>()
        })
        .map_err(ControllerError::registry)?;
    if !columns.contains("expired_at_ms") {
        transaction
            .execute_batch("ALTER TABLE grants ADD COLUMN expired_at_ms INTEGER;")
            .map_err(ControllerError::registry)?;
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// Brings the fence debt forward, once, from the shape earlier builds wrote.
///
/// Earlier builds keyed a debt by what it withdrew, a grant's identity or a device's, and wrote it
/// with `INSERT OR IGNORE`, so a second withdrawal of the same thing before a fence could be
/// absorbed into the first's row. Each row now stands for one restrictive change under an identity
/// no other change writes. A row an earlier build wrote is still a debt this host owes: it is kept,
/// under the identity it had, and says it came from an earlier build. Inside one immediate
/// transaction, so two processes opening one store change it once.
///
/// Remove this once no supported upgrade starts from a build that keyed its debt by grant.
fn migrate_fence_debt(connection: &Connection) -> Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    let columns: BTreeSet<String> = transaction
        .prepare("SELECT name FROM pragma_table_info('fence_debt')")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<String>>>()
        })
        .map_err(ControllerError::registry)?;
    if columns.contains("grant_id") {
        transaction
            .execute_batch(
                "ALTER TABLE fence_debt RENAME COLUMN grant_id TO debt_id;
                 ALTER TABLE fence_debt ADD COLUMN covers TEXT NOT NULL
                     DEFAULT 'a withdrawal an earlier build recorded';",
            )
            .map_err(ControllerError::registry)?;
    }
    transaction.commit().map_err(ControllerError::registry)
}

/// The sequence the registry's policy row carries, which every write of the row raises: none
/// when no write has made one.
///
/// It is a row of its own beside the policy, written in the same transaction, because the policy's
/// own type has no member for it and a member would change what the registry keeps.
fn policy_sequence(connection: &Connection) -> rusqlite::Result<u64> {
    let held: Option<Vec<u8>> = connection
        .query_row(
            "SELECT value FROM host_authority WHERE key = 'policy_sequence'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(held
        .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
        .map_or(0, u64::from_be_bytes))
}

/// Upgrades the stored policy row, once, from the shape earlier builds wrote.
///
/// Earlier builds wrote each enrolment as two numbers, a pinned key revision and a pinned policy
/// revision, and kept no lease records. Inside one immediate transaction, so two processes opening
/// one store change it once: a row that decodes as this build's shape, or no row, is left as it
/// is; a row in the earlier shape is written again in this build's shape with its floors, its
/// exclusive management and its offline bound unchanged, with no enrolment and no lease record; a
/// row that is neither refuses the open, as an undecodable row always has. An earlier enrolment
/// pinned no key, so nothing verified it: it is not carried, and its organisation's grants stay
/// refused until the owner enrols again.
///
/// Remove this upgrade, with [`EarlierPolicy`], once no supported upgrade starts from a build that
/// wrote the earlier shape.
fn migrate_policy(connection: &Connection) -> Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(ControllerError::registry)?;
    let held: Option<Vec<u8>> = transaction
        .query_row(
            "SELECT value FROM host_authority WHERE key = 'policy'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(ControllerError::registry)?;
    let Some(bytes) = held else {
        return transaction.commit().map_err(ControllerError::registry);
    };
    if kr_cbor::from_canonical_slice::<StoredPolicy>(&bytes, &kr_cbor::Limits::DEFAULT).is_ok() {
        return transaction.commit().map_err(ControllerError::registry);
    }
    let earlier: EarlierPolicy =
        kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    for enrolment in &earlier.enrolments {
        eprintln!(
            "kr-controller: the enrolment in organisation {} (key revision {}, policy revision {}) \
             pinned no key, so it is not carried over; enrol this host again",
            enrolment.organisation_id,
            enrolment.pinned_key_revision.get(),
            enrolment.pinned_policy_revision.get(),
        );
    }
    let upgraded = StoredPolicy {
        accepted_floor: earlier.accepted_floor,
        utc_floor_ms: earlier.utc_floor_ms,
        exclusively_managed: earlier.exclusively_managed,
        offline: earlier.offline,
        enrolments: Vec::new(),
        lease_records: Vec::new(),
    };
    let encoded = kr_cbor::to_canonical_vec(&upgraded)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    transaction
        .execute(
            "UPDATE host_authority SET value = ?1 WHERE key = 'policy'",
            params![encoded],
        )
        .map_err(ControllerError::registry)?;
    transaction.commit().map_err(ControllerError::registry)
}

/// The stored policy as earlier builds wrote it. It lives inside the upgrade and nowhere else.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierPolicy {
    accepted_floor: kr_protocol::ids::AuthorityRevision,
    utc_floor_ms: TimestampMs,
    exclusively_managed: bool,
    offline: Nullable<kr_protocol::sharing::OfflineValidityPolicy>,
    enrolments: Vec<EarlierEnrolment>,
}

/// One enrolment as earlier builds wrote it: two numbers and no key.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierEnrolment {
    organisation_id: kr_protocol::ids::OrganisationId,
    pinned_key_revision: kr_protocol::ids::PolicyKeyRevision,
    pinned_policy_revision: kr_protocol::ids::AuthorityRevision,
}

/// The refusal of an effect whose time bound this host cannot decide now, because the clock floor
/// it would stand on is owed its record ([`UtcFloor::bound`]). It passes once the floor is written.
pub(crate) fn unrecorded() -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::StorageUnavailable,
        detail: super::FLOOR_UNRECORDED.to_owned(),
    }
}

/// What every caller but the device an invitation names is told, whether the invitation exists or
/// not.
fn not_open_to_this_device() -> ControllerError {
    refusal("this invitation is not open to this device")
}

/// A refusal a transaction returns as a value, so its own writes still commit.
fn refusal(detail: &str) -> ControllerError {
    ControllerError::PermissionDenied {
        detail: detail.to_owned(),
    }
}

/// Reads one session invitation row. A preview this build cannot read is refused with its table and
/// the invitation its key column names, read apart from the payload, so the row can be found and
/// removed.
fn read_invitation(row: &rusqlite::Row<'_>) -> Result<InvitationRecord> {
    let encoded: Vec<u8> = row.get(0).map_err(ControllerError::registry)?;
    let preview: InvitationPreview =
        kr_cbor::from_canonical_slice(&encoded, &kr_cbor::Limits::DEFAULT).map_err(|error| {
            let key: Option<Vec<u8>> = row.get(7).ok();
            let named = key.as_deref().and_then(uuid_of).map(InvitationId::new);
            ControllerError::InvalidArgument(format!(
                "the session_invitations row of invitation {} cannot be read: {error}",
                named.map_or_else(|| "with a malformed key".to_owned(), |id| id.to_string())
            ))
        })?;
    let issuer: Vec<u8> = row.get(1).map_err(ControllerError::registry)?;
    let state: String = row.get(2).map_err(ControllerError::registry)?;
    let redeemed: Option<Vec<u8>> = row.get(3).map_err(ControllerError::registry)?;
    let issued: i64 = row.get(4).map_err(ControllerError::registry)?;
    let grant: Vec<u8> = row.get(5).map_err(ControllerError::registry)?;
    let recipient: Vec<u8> = row.get(6).map_err(ControllerError::registry)?;
    Ok(InvitationRecord {
        preview,
        issuer_device_id: DeviceId::new(uuid_of(&issuer).ok_or_else(|| {
            ControllerError::InvalidArgument("a stored issuer identity is malformed".to_owned())
        })?),
        state: state_of(&state).ok_or_else(|| {
            ControllerError::InvalidArgument("a stored invitation state is malformed".to_owned())
        })?,
        redeemed_by: redeemed.as_deref().and_then(uuid_of).map(DeviceId::new),
        issued_at_ms: u64::try_from(issued).unwrap_or_default(),
        grant_id: GrantId::new(uuid_of(&grant).ok_or_else(|| {
            ControllerError::InvalidArgument("a stored grant identity is malformed".to_owned())
        })?),
        recipient_device_id: DeviceId::new(uuid_of(&recipient).ok_or_else(|| {
            ControllerError::InvalidArgument("a stored recipient identity is malformed".to_owned())
        })?),
    })
}

/// One grant's record, on a connection the caller is already holding.
fn read_one(connection: &Connection, grant_id: GrantId) -> Result<Option<GrantRecord>> {
    let row: Option<Row> = connection
        .query_row(
            concat!(
                "SELECT ",
                grant_columns!(),
                " FROM grants g WHERE grant_id = ?1"
            ),
            params![grant_id.get().as_bytes().as_slice()],
            |row| Ok(read_row(row)),
        )
        .optional()
        .map_err(ControllerError::registry)?;
    row.transpose()
}

/// Every grant, on a connection the caller is already holding.
fn read_all(connection: &Connection) -> Result<Vec<GrantRecord>> {
    let mut statement = connection
        .prepare(concat!(
            "SELECT ",
            grant_columns!(),
            " FROM grants g ORDER BY grant_id"
        ))
        .map_err(ControllerError::registry)?;
    let rows: Vec<Row> = statement
        .query_map([], |row| Ok(read_row(row)))
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<Row>>>()
        .map_err(ControllerError::registry)?;
    rows.into_iter().collect()
}

/// Every grant one device holds, on a connection the caller is already holding.
#[cfg(test)]
fn read_for_device(connection: &Connection, device_id: DeviceId) -> Result<Vec<GrantRecord>> {
    let mut statement = connection
        .prepare(concat!(
            "SELECT ",
            grant_columns!(),
            " FROM grants g WHERE recipient_device_id = ?1 ORDER BY grant_id"
        ))
        .map_err(ControllerError::registry)?;
    let rows: Vec<Row> = statement
        .query_map(params![device_id.get().as_bytes().as_slice()], |row| {
            Ok(read_row(row))
        })
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<Row>>>()
        .map_err(ControllerError::registry)?;
    rows.into_iter().collect()
}

/// Every delegated grant, listed under the grant it is delegated from, each list in the order of
/// the grants' identifiers, on a connection the caller is already holding. One read of the whole
/// store.
fn children_by_parent(connection: &Connection) -> Result<BTreeMap<GrantId, Vec<GrantRecord>>> {
    let mut children: BTreeMap<GrantId, Vec<GrantRecord>> = BTreeMap::new();
    for record in read_all(connection)? {
        if let Some(parent) = record.grant.parent_grant_id.as_ref().copied() {
            children.entry(parent).or_default().push(record);
        }
    }
    Ok(children)
}

/// The grant and every grant delegated from it, breadth first, inside one transaction.
///
/// The visited set is not defensive clutter. This store is a file, and a row that named itself as
/// its parent would otherwise make every revocation of that subtree run for ever, which is a way to
/// stop revocations working rather than a tidy internal invariant.
fn subtree_within(connection: &Connection, grant_id: GrantId) -> Result<Vec<GrantRecord>> {
    let Some(root) = read_one(connection, grant_id)? else {
        return Ok(Vec::new());
    };
    let children = children_by_parent(connection)?;
    let mut seen: BTreeSet<GrantId> = BTreeSet::new();
    let mut queue: VecDeque<GrantRecord> = VecDeque::new();
    let mut found = Vec::new();
    seen.insert(root.grant.grant_id);
    queue.push_back(root);
    while let Some(record) = queue.pop_front() {
        if let Some(next) = children.get(&record.grant.grant_id) {
            for child in next {
                if seen.insert(child.grant.grant_id) {
                    queue.push_back(child.clone());
                }
            }
        }
        found.push(record);
    }
    Ok(found)
}

#[cfg(feature = "testing")]
thread_local! {
    /// How many grant rows this thread has begun to decode, for the cases that bound what one
    /// change of the store reads. Compiled away in every shipped build.
    static GRANT_ROWS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many grant rows this thread has begun to decode so far ([`read_row`]).
#[cfg(test)]
pub(crate) fn grant_rows_read() -> u64 {
    GRANT_ROWS_READ.with(std::cell::Cell::get)
}

/// What a grants row holds that [`judge_row`] could read from its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Decoded {
    /// The grant's own identifier.
    pub id: GrantId,
    /// The grant it is delegated from.
    pub parent: Option<GrantId>,
    /// The device it names as holder.
    pub recipient: DeviceId,
}

/// A grants row this build cannot read, with what could still be learned from it.
#[derive(Clone, Debug)]
pub(crate) struct Damage {
    /// The key column, when it is an identifier.
    pub key: Option<GrantId>,
    /// The first fault found.
    pub class: DamageClass,
    /// The record's own identity, whenever the record decodes.
    pub decoded: Option<Decoded>,
    /// Whether the revocation column holds an integer: a mark both this build and the release
    /// before it read.
    pub marked: bool,
    /// The decoder's own words, for a record that does not decode: shown in the refusal only.
    detail: Option<String>,
}

impl Damage {
    /// The refusal a reader answers with.
    pub(crate) fn refusal(&self) -> ControllerError {
        ControllerError::GrantRowDamaged {
            key: self.key,
            class: self.class,
            detail: self.detail.clone(),
        }
    }
}

/// What one row of the grants table is.
///
/// A row is judged and consumed at once, so the difference in size between the two variants costs
/// nothing that boxing the record would save.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Judged {
    /// A grant this build reads.
    Readable(GrantRecord),
    /// A row this build cannot read.
    Damaged(Damage),
}

/// Judges one grants row, selected with [`grant_columns`] first.
///
/// A row that cannot be read is a value, not an error: the outer error is only a failure of the
/// statement itself. Every reader, the scan and the tree count judge a row here, so none of them
/// can disagree about which rows they refuse. A row is judged by the first fault in the order a
/// reader meets them: its record's column, whether the record decodes, whether the key names the
/// grant it holds, the types of the other columns, and last the two columns that copy the record's
/// recipient and parent.
fn judge_row(row: &rusqlite::Row<'_>) -> Result<Judged> {
    use rusqlite::types::ValueRef;
    #[cfg(feature = "testing")]
    GRANT_ROWS_READ.with(|rows| rows.set(rows.get().saturating_add(1)));
    let cell = |index: usize| row.get_ref(index).map_err(ControllerError::registry);
    let key = match cell(6)? {
        ValueRef::Blob(bytes) => uuid_of(bytes),
        _ => None,
    };
    let recipient_column = match cell(7)? {
        ValueRef::Blob(bytes) => uuid_of(bytes),
        _ => None,
    };
    let marked = matches!(cell(3)?, ValueRef::Integer(_));
    let (grant, detail): (Option<Grant>, Option<String>) = match cell(0)? {
        ValueRef::Blob(bytes) => {
            match kr_cbor::from_canonical_slice::<Grant>(bytes, &kr_cbor::Limits::DEFAULT) {
                Ok(grant) => (Some(grant), None),
                Err(error) => (None, Some(error.to_string())),
            }
        }
        _ => (None, None),
    };
    let decoded = grant.as_ref().map(|grant| Decoded {
        id: grant.grant_id,
        parent: grant.parent_grant_id.as_ref().copied(),
        recipient: grant.recipient_device_id,
    });
    let damaged = |class: DamageClass, detail: Option<String>| {
        Ok(Judged::Damaged(Damage {
            key: key.map(GrantId::new),
            class,
            decoded,
            marked,
            detail,
        }))
    };
    let encoded = matches!(cell(0)?, ValueRef::Blob(_));
    if !encoded {
        return damaged(DamageClass::ColumnOfAnotherType("grant"), None);
    }
    let Some(grant) = grant else {
        return damaged(DamageClass::RecordDoesNotDecode, detail);
    };
    if key != Some(grant.grant_id.get()) {
        return damaged(DamageClass::KeyNamesAnotherGrant, None);
    }
    for (index, name) in [
        (1, "session_id"),
        (2, "issued_at_ms"),
        (3, "revoked_at_ms"),
        (4, "revoked_by_parent"),
        (5, "activated_at_ms"),
    ] {
        let fits = matches!(
            (index, cell(index)?),
            (1 | 4, ValueRef::Null | ValueRef::Blob(_))
                | (3 | 5, ValueRef::Null | ValueRef::Integer(_))
                | (2, ValueRef::Integer(_))
        );
        if !fits {
            return damaged(DamageClass::ColumnOfAnotherType(name), None);
        }
    }
    if recipient_column != Some(grant.recipient_device_id.get()) {
        return damaged(DamageClass::RecipientColumnDisagrees, None);
    }
    let parent_agrees = match (cell(8)?, grant.parent_grant_id.as_ref().copied()) {
        (ValueRef::Null, None) => true,
        (ValueRef::Blob(bytes), Some(parent)) => uuid_of(bytes) == Some(parent.get()),
        _ => false,
    };
    if !parent_agrees {
        return damaged(DamageClass::ParentColumnDisagrees, None);
    }
    let session: Option<Vec<u8>> = row.get(1).map_err(ControllerError::registry)?;
    let issued: i64 = row.get(2).map_err(ControllerError::registry)?;
    let revoked: Option<i64> = row.get(3).map_err(ControllerError::registry)?;
    let by_parent: Option<Vec<u8>> = row.get(4).map_err(ControllerError::registry)?;
    let activated: Option<i64> = row.get(5).map_err(ControllerError::registry)?;
    let activated_at_ms = activated.map(|moment| u64::try_from(moment).unwrap_or_default());
    // A grant with no history cursor reaches from its own start, the moment its invitation was
    // redeemed; a proposal nobody redeemed has no start and reaches nothing.
    let mut grant = grant;
    if let Some(started_at_ms) = activated_at_ms {
        grant.history = grant.history.from_start(started_at_ms);
    }
    Ok(Judged::Readable(GrantRecord {
        grant,
        session_id: session.as_deref().and_then(uuid_of).map(SessionId::new),
        issued_at_ms: u64::try_from(issued).unwrap_or_default(),
        activated_at_ms,
        revoked_at_ms: revoked.map(|moment| u64::try_from(moment).unwrap_or_default()),
        revoked_by_parent: by_parent.as_deref().and_then(uuid_of).map(GrantId::new),
    }))
}

/// Reads one grant row, for a reader that refuses a row it cannot read. The refusal names the key
/// column, read apart from the record, so the row can be found and removed.
///
/// A row whose key is not the identifier of the grant in its record, or whose recipient or parent
/// column is not the one the record names, cannot be read either. Every writer files a grant under
/// its own identifier with its own copies, so such a row is a damaged file or an edit by hand, and
/// it would otherwise be read as a grant it is not: a revocation finds the row to withdraw by the
/// record's identifier, and a holder is looked for by the recipient column.
fn read_row(row: &rusqlite::Row<'_>) -> Row {
    match judge_row(row)? {
        Judged::Readable(record) => Ok(record),
        Judged::Damaged(damage) => Err(damage.refusal()),
    }
}

/// Every grants row, each judged once, in the order the table stores them.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// The rows this build reads, in the table's order.
    pub readable: Vec<GrantRecord>,
    /// The rows it cannot read.
    pub damaged: Vec<Damaged>,
}

/// A row of the scan that cannot be read.
#[derive(Clone, Debug)]
pub(crate) struct Damaged {
    /// The row's 1-based position in the table's order: a pointer for the person, never a selector.
    pub place: u64,
    /// The row's rowid in this scan's transaction.
    pub rowid: i64,
    /// What the row is.
    pub damage: Damage,
}

impl Scan {
    /// The readable rows reachable by the record's parent from a readable row with no parent,
    /// through readable rows only.
    pub(crate) fn placed(&self) -> BTreeSet<GrantId> {
        let mut below: BTreeMap<GrantId, Vec<GrantId>> = BTreeMap::new();
        for record in &self.readable {
            if let Some(parent) = record.grant.parent_grant_id.as_ref().copied() {
                below.entry(parent).or_default().push(record.grant.grant_id);
            }
        }
        let mut placed: BTreeSet<GrantId> = BTreeSet::new();
        let mut queue: VecDeque<GrantId> = self
            .readable
            .iter()
            .filter(|record| record.grant.parent_grant_id.as_ref().is_none())
            .map(|record| record.grant.grant_id)
            .collect();
        while let Some(id) = queue.pop_front() {
            if placed.insert(id) {
                queue.extend(below.get(&id).into_iter().flatten().copied());
            }
        }
        placed
    }

    /// The readable rows that are not revoked and are not reachable from a root.
    pub(crate) fn unplaced_live(&self) -> Vec<&GrantRecord> {
        let placed = self.placed();
        self.readable
            .iter()
            .filter(|record| {
                record.revoked_at_ms.is_none() && !placed.contains(&record.grant.grant_id)
            })
            .collect()
    }
}

/// Reads and judges every grants row once, in the table's order.
pub(crate) fn scan_all(connection: &Connection) -> Result<Scan> {
    let mut statement = connection
        .prepare(concat!(
            "SELECT ",
            grant_columns!(),
            ", ROW_NUMBER() OVER (ORDER BY g.rowid) AS place, g.rowid AS rid
             FROM grants g ORDER BY g.rowid"
        ))
        .map_err(ControllerError::registry)?;
    let rows: Vec<(Result<Judged>, i64, i64)> = statement
        .query_map([], |row| Ok((judge_row(row), row.get(9)?, row.get(10)?)))
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(ControllerError::registry)?;
    let mut scan = Scan::default();
    for (judged, place, rowid) in rows {
        match judged? {
            Judged::Readable(record) => scan.readable.push(record),
            Judged::Damaged(damage) => scan.damaged.push(Damaged {
                place: u64::try_from(place).unwrap_or_default(),
                rowid,
                damage,
            }),
        }
    }
    Ok(scan)
}

/// What a withdrawal does with a row that cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposal {
    /// Marks it revoked and keeps it: a host's own revocation.
    Mark,
    /// Removes it: the repair, which the person asks for.
    Remove,
}

/// How far a revocation reaches beyond what it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The owner's revocation: the named grants, every live grant that traces to no root, and every
    /// row that cannot be read, which is marked revoked.
    Host,
    /// A paired device's revocation or a voice stop: the named readable subtree and nothing else.
    Subtree,
}

/// What a withdrawal starts from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Roots {
    /// The grants a device holds that are not revoked.
    Device(DeviceId),
    /// One named grant, revoked or not.
    Grant(GrantId),
    /// No named root: only what traces to no root.
    None,
}

/// One subtree a withdrawal takes: the grant it is revoked under, and its rows in the order the
/// walk met them.
#[derive(Clone, Debug)]
pub(crate) struct Subtree {
    /// The grant the rows are revoked under: a named root, or a placeholder for the parent no row
    /// holds.
    pub under: GrantId,
    /// Whether the rows trace to no root.
    pub unplaced: bool,
    /// The rows.
    pub rows: Vec<GrantRecord>,
}

/// What a withdrawal does, decided from one scan and nothing else.
#[derive(Clone, Debug, Default)]
pub(crate) struct Plan {
    /// The subtrees to withdraw, each row once.
    pub subtrees: Vec<Subtree>,
    /// The rows that cannot be read, which an owner's revocation marks revoked.
    pub damaged: Vec<Damaged>,
    /// Whether the named grant is a row that cannot be read.
    pub named_damaged: bool,
}

/// Walks `root` and everything below it, level by level, over the readable rows by their records'
/// parent. A row an earlier walk took is not taken again, which also ends a walk that loops, and the
/// walk goes down at most `levels` levels, the number of readable rows.
fn walk_below(
    below: &BTreeMap<GrantId, Vec<&GrantRecord>>,
    root: &GrantRecord,
    taken: &mut BTreeSet<GrantId>,
    levels: usize,
) -> Vec<GrantRecord> {
    let mut rows = Vec::new();
    if !taken.insert(root.grant.grant_id) {
        return rows;
    }
    let mut level = vec![root];
    // Each level holds rows no earlier level held, so a walk is no deeper than the readable rows
    // are many, whatever shape they have.
    for _ in 0..levels {
        if level.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for record in level {
            rows.push(record.clone());
            for child in below.get(&record.grant.grant_id).into_iter().flatten() {
                if taken.insert(child.grant.grant_id) {
                    next.push(*child);
                }
            }
        }
        level = next;
    }
    rows
}

/// Decides what a withdrawal takes, from `scan` alone: it reads nothing and writes nothing, so a
/// preview and the writing half cannot disagree.
///
/// # Errors
///
/// Returns an error when a named grant is a row that cannot be read and the scope is
/// [`Scope::Subtree`], or when no row names it.
pub(crate) fn plan_withdrawal(scan: &Scan, roots: Roots, scope: Scope) -> Result<Plan> {
    let mut below: BTreeMap<GrantId, Vec<&GrantRecord>> = BTreeMap::new();
    for record in &scan.readable {
        if let Some(parent) = record.grant.parent_grant_id.as_ref().copied() {
            below.entry(parent).or_default().push(record);
        }
    }
    // A grant's children are walked in the order of their identifiers, as the store lists them.
    for children in below.values_mut() {
        children.sort_by_key(|record| record.grant.grant_id);
    }
    let by_id: BTreeMap<GrantId, &GrantRecord> = scan
        .readable
        .iter()
        .map(|record| (record.grant.grant_id, record))
        .collect();
    let mut plan = Plan::default();
    let mut taken: BTreeSet<GrantId> = BTreeSet::new();
    let mut named: Vec<&GrantRecord> = Vec::new();
    match roots {
        Roots::Device(device_id) => {
            named = scan
                .readable
                .iter()
                .filter(|record| {
                    record.grant.recipient_device_id == device_id && record.revoked_at_ms.is_none()
                })
                .collect();
            named.sort_by_key(|record| record.grant.grant_id);
        }
        Roots::Grant(grant_id) => {
            if let Some(record) = by_id.get(&grant_id) {
                named.push(record);
            } else if let Some(row) = scan.damaged.iter().find(|row| {
                row.damage.key == Some(grant_id)
                    || row
                        .damage
                        .decoded
                        .is_some_and(|decoded| decoded.id == grant_id)
            }) {
                if scope == Scope::Subtree {
                    return Err(row.damage.refusal());
                }
                plan.named_damaged = true;
            } else {
                return Err(ControllerError::InvalidArgument(
                    "this host holds no such grant".to_owned(),
                ));
            }
        }
        Roots::None => {}
    }
    for root in named {
        let rows = walk_below(&below, root, &mut taken, scan.readable.len());
        if !rows.is_empty() {
            plan.subtrees.push(Subtree {
                under: root.grant.grant_id,
                unplaced: false,
                rows,
            });
        }
        if scope == Scope::Subtree {
            return Ok(plan);
        }
    }
    if scope == Scope::Subtree {
        return Ok(plan);
    }
    let placed = scan.placed();
    let unplaced: BTreeMap<GrantId, &GrantRecord> = by_id
        .iter()
        .filter(|(id, _)| !placed.contains(id))
        .map(|(id, record)| (*id, *record))
        .collect();
    // The tops of what traces to no root: rows whose parent is not a row of that set. Each is
    // revoked under the parent its record names, which no readable row holds.
    for record in scan
        .readable
        .iter()
        .filter(|record| unplaced.contains_key(&record.grant.grant_id))
    {
        let parent = record.grant.parent_grant_id.as_ref().copied();
        if parent.is_some_and(|parent| !unplaced.contains_key(&parent)) {
            let rows = walk_below(&below, record, &mut taken, scan.readable.len());
            if !rows.is_empty() {
                plan.subtrees.push(Subtree {
                    under: parent.unwrap_or(record.grant.grant_id),
                    unplaced: true,
                    rows,
                });
            }
        }
    }
    // What is left of the set hangs below a loop: its least key is the root of its own subtree.
    while let Some(record) = unplaced
        .values()
        .find(|record| !taken.contains(&record.grant.grant_id))
    {
        let rows = walk_below(&below, record, &mut taken, scan.readable.len());
        plan.subtrees.push(Subtree {
            under: record.grant.grant_id,
            unplaced: true,
            rows,
        });
    }
    plan.damaged = scan.damaged.clone();
    Ok(plan)
}

/// What a grant's row is, as a request that names the grant needs to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// No row is keyed by the grant, and no row that cannot be read names it.
    Absent,
    /// A row this build reads holds the grant.
    Readable {
        /// Whether the grant is revoked.
        revoked: bool,
    },
    /// Every row that cannot be read and is keyed by the grant or names it.
    Damaged {
        /// Whether every such row carries a revocation mark that is an integer.
        revoked: bool,
    },
}

impl GrantDirectory {
    /// What the store holds for `grant_id`, without refusing a row it cannot read.
    ///
    /// The row keyed by the grant is read first, which costs one row for a readable grant. Only a
    /// grant with no readable row reads the whole table, to find the rows that cannot be read and
    /// are keyed by it or name it: a request that names such a grant is carried out, and is not
    /// told that the grant is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn probe(&self, grant_id: GrantId) -> Result<Probe> {
        let key = grant_id.get().as_bytes().to_vec();
        let keyed: Option<Result<Judged>> = self.with(|connection| {
            connection
                .query_row(
                    concat!(
                        "SELECT ",
                        grant_columns!(),
                        " FROM grants g WHERE g.grant_id = ?1"
                    ),
                    params![key],
                    |row| Ok(judge_row(row)),
                )
                .optional()
        })?;
        if let Some(Judged::Readable(record)) = keyed.transpose()? {
            return Ok(Probe::Readable {
                revoked: record.revoked_at_ms.is_some(),
            });
        }
        let scan = self.in_transaction(scan_all)?;
        let mut named = scan.damaged.iter().filter(|row| {
            row.damage.key == Some(grant_id)
                || row
                    .damage
                    .decoded
                    .is_some_and(|decoded| decoded.id == grant_id)
        });
        Ok(match named.next() {
            None => Probe::Absent,
            Some(first) => Probe::Damaged {
                revoked: first.damage.marked && named.all(|row| row.damage.marked),
            },
        })
    }
}

/// Whether withdrawing `grant` always owes a fence: whether a worker can hold work under it.
///
/// Every grant but a voice grant, the one that carries `voice.use`. A voice grant is decided only
/// inside the control daemon. The device door takes `voice.use` out of the grant it decides every
/// request under and puts it back only for a method that needs it, and each of those is a voice
/// method the daemon serves itself; a forwarded mutation carries the rights its decision
/// permitted, and a forwarded read carries none. A voice grant's withdrawal owes a fence only
/// while a close or prompt forwarded under it can still run at a worker
/// ([`GrantDirectory::hold_forward`]): that frame names the voice grant and carries the right to
/// close or to prompt and no voice right. A grant
/// delegated from a voice grant that does not carry `voice.use` is not a voice grant and owes its
/// fence as any other does.
fn owes_a_fence(grant: &Grant) -> bool {
    !grant.permits(kr_protocol::rights::ActionRight::VoiceUse)
}

/// The moment a change is made at: `now_ms`, or the one after every moment a grant was revoked at
/// and a fence debt was recorded at, whichever is later.
///
/// A grant is matched to the fence that is still owed for it by the moment it was revoked at, which
/// is the moment its change recorded its debt at. Moments no two changes share keep that match
/// exact: a second change in the same millisecond, a clock stepped back, or a debt written after
/// another change's was completed cannot stand for a grant whose own fence is done.
pub(crate) fn next_moment(connection: &Connection, now_ms: u64) -> Result<u64> {
    let latest: Option<i64> = connection
        .query_row(
            "SELECT MAX(moment) FROM (
                 SELECT MAX(CASE WHEN typeof(revoked_at_ms) = 'integer' THEN revoked_at_ms END)
                        AS moment FROM grants
                 UNION ALL
                 SELECT MAX(recorded_at_ms) FROM fence_debt
             )",
            [],
            |row| row.get(0),
        )
        .map_err(ControllerError::registry)?;
    let latest = latest.map_or(0, |moment| u64::try_from(moment).unwrap_or_default());
    Ok(if latest >= now_ms {
        latest.saturating_add(1)
    } else {
        now_ms
    })
}

/// The moments the fence debts still on disk were recorded at, in milliseconds.
///
/// A change writes its debt in the transaction that revokes, at the moment it revokes at, so a grant
/// revoked at one of these moments is one whose fence has not completed: the debt is deleted when
/// the barrier that follows its change is done.
fn moments_a_fence_is_owed(connection: &Connection) -> Result<BTreeSet<u64>> {
    let mut statement = connection
        .prepare("SELECT recorded_at_ms FROM fence_debt")
        .map_err(ControllerError::registry)?;
    let moments = statement
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<i64>>>()
        .map_err(ControllerError::registry)?;
    Ok(moments
        .into_iter()
        .map(|moment| u64::try_from(moment).unwrap_or_default())
        .collect())
}

/// Writes one change's fence debt inside the caller's transaction ([`GrantDirectory::owe_fence`]).
fn owe_within(connection: &Connection, covers: &str, now_ms: u64) -> Result<DebtId> {
    let debt = DebtId::fresh();
    connection
        .execute(
            "INSERT INTO fence_debt (debt_id, covers, recorded_at_ms) VALUES (?1, ?2, ?3)",
            params![
                debt.as_bytes().as_slice(),
                covers,
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )
        .map_err(ControllerError::registry)?;
    Ok(debt)
}

fn uuid_of(bytes: &[u8]) -> Option<kr_protocol::scalars::Uuid> {
    <[u8; 16]>::try_from(bytes)
        .ok()
        .map(kr_protocol::scalars::Uuid::from_bytes)
}

#[cfg(test)]
mod tests {
    use super::super::durable::StoredLeaseRecord;
    use super::*;
    use kr_protocol::ids::{AuthorityRevision, OrganisationId, PolicyKeyRevision};
    use kr_protocol::scalars::{DurationMs, Uuid};
    use kr_protocol::sharing::OfflineValidityPolicy;

    /// A policy row in the shape earlier builds wrote, with one enrolment.
    fn earlier_bytes() -> Vec<u8> {
        kr_cbor::to_canonical_vec(&EarlierPolicy {
            accepted_floor: AuthorityRevision::new(7),
            utc_floor_ms: TimestampMs::new(4_102_444_800_000),
            exclusively_managed: true,
            offline: Nullable::some(OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(86_400_000),
                last_synchronised_at_ms: Nullable::some(TimestampMs::new(1_767_225_600_000)),
            }),
            enrolments: vec![EarlierEnrolment {
                organisation_id: OrganisationId::new(Uuid::from_bytes([0x21; 16])),
                pinned_key_revision: PolicyKeyRevision::new(4),
                pinned_policy_revision: AuthorityRevision::new(4),
            }],
        })
        .expect("the earlier shape encodes")
    }

    /// A directory for a case that writes and reads the policy's copy, whose access list is its
    /// owner's alone.
    ///
    /// The copy is read back only from a file whose access list names its owner and the accounts
    /// that already hold the machine, and a file takes its list from the directory it is made in. A
    /// `tempfile` directory inherits the list of the temporary directory it is under, so on a machine
    /// whose temporary directory carries an entry for another account the copy is refused, the
    /// registry's row is read as the policy whatever the copy says, and the cases below that are
    /// about the copy no longer test it.
    fn owner_only_directory() -> kr_ipc::testing::PrivateTempDir {
        kr_ipc::testing::PrivateTempDir::create()
    }

    fn raw_policy(path: &Path) -> Option<Vec<u8>> {
        Connection::open(path)
            .expect("the store opens")
            .query_row(
                "SELECT value FROM host_authority WHERE key = 'policy'",
                [],
                |row| row.get(0),
            )
            .optional()
            .expect("the row reads")
    }

    fn write_raw_policy(path: &Path, bytes: &[u8]) {
        Connection::open(path)
            .expect("the store opens")
            .execute(
                "INSERT OR REPLACE INTO host_authority (key, value) VALUES ('policy', ?1)",
                params![bytes],
            )
            .expect("the row is written");
    }

    /// A policy that differs from `earlier` in every part an older row would bring back: the
    /// floors, exclusive management, the offline bound, and the lease records.
    fn later_policy() -> (StoredPolicy, StoredPolicy) {
        let earlier = StoredPolicy {
            accepted_floor: AuthorityRevision::new(3),
            utc_floor_ms: TimestampMs::new(1_000),
            exclusively_managed: false,
            offline: Nullable::null(),
            enrolments: Vec::new(),
            lease_records: Vec::new(),
        };
        let later = StoredPolicy {
            accepted_floor: AuthorityRevision::new(9),
            utc_floor_ms: TimestampMs::new(2_000),
            exclusively_managed: true,
            offline: Nullable::some(OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(60_000),
                last_synchronised_at_ms: Nullable::some(TimestampMs::new(1_500)),
            }),
            enrolments: Vec::new(),
            lease_records: vec![StoredLeaseRecord {
                organisation_id: OrganisationId::new(Uuid::from_bytes([0x21; 16])),
                account_id: kr_protocol::ids::AccountId::new(
                    "8f14e45f-ea1e-4b9e-9f3a-0a3a9b0d2f61",
                )
                .expect("an account"),
                device_key: kr_protocol::scalars::AuthorisationKey::from_bytes([7; 32]),
                issued_at_ms: TimestampMs::new(1_900),
                expires_at_ms: TimestampMs::new(2_800),
                digest: kr_protocol::scalars::Digest256::from_bytes([5; 32]),
                installed_in: kr_protocol::ids::ControllerGeneration::new(1),
            }],
        };
        (earlier, later)
    }

    /// Puts the registry's policy back to the state it had: the row and the sequence beside it.
    fn put_back(path: &Path, policy: &StoredPolicy, sequence: u64) {
        let connection = Connection::open(path).expect("the store opens");
        connection
            .execute(
                "INSERT OR REPLACE INTO host_authority (key, value) VALUES ('policy', ?1)",
                params![kr_cbor::to_canonical_vec(policy).expect("encodes")],
            )
            .expect("the row is written");
        connection
            .execute(
                "INSERT OR REPLACE INTO host_authority (key, value)
                 VALUES ('policy_sequence', ?1)",
                params![sequence.to_be_bytes().as_slice()],
            )
            .expect("the sequence is written");
    }

    /// KR-REQ-24.15: a registry put back to an earlier state, with the policy and the sequence it
    /// had then, does not bring that policy back. The last policy the host wrote is the policy,
    /// whatever the older row held, and the next write rises past it.
    #[test]
    fn a_registry_put_back_to_an_earlier_state_cannot_bring_an_older_policy_back() {
        let directory = owner_only_directory();
        let path = directory.path().join("registry.db");
        let (earlier, later) = later_policy();
        let store = GrantDirectory::open(&path).expect("the store is created");
        store.store_policy(&earlier).expect("the first policy");
        store.store_policy(&later).expect("the second policy");
        drop(store);

        put_back(&path, &earlier, 1);
        let store = GrantDirectory::open(&path).expect("the store opens");
        assert_eq!(
            store.stored_policy().expect("reads"),
            Some(later.clone()),
            "the older row revives no floor, no exclusive management, no bound and no lease record"
        );
        let third = StoredPolicy {
            accepted_floor: AuthorityRevision::new(10),
            ..later
        };
        store.store_policy(&third).expect("the next write");
        drop(store);
        let store = GrantDirectory::open(&path).expect("the store opens again");
        assert_eq!(
            store.stored_policy().expect("reads"),
            Some(third),
            "the write after the older row is the newest, as the registry says too"
        );
    }

    /// The controls: a row the mirror has not caught up with is the policy, because a stop between
    /// the row and its copy is the only way the copy is behind; and a row whose sequence equals the
    /// copy's is the policy even when its content is not the copy's, which is what a registry an
    /// earlier release wrote to without raising the sequence is.
    #[test]
    fn a_row_the_copy_has_not_caught_up_with_or_an_earlier_release_wrote_is_the_policy() {
        let directory = owner_only_directory();
        let path = directory.path().join("registry.db");
        let (earlier, later) = later_policy();
        let store = GrantDirectory::open(&path).expect("the store is created");
        store.store_policy(&earlier).expect("the first policy");
        store.store_policy(&later).expect("the second policy");
        drop(store);

        // The copy one write behind: the stop came between the row and the copy.
        super::super::mirror::write(&super::super::mirror::file_beside(&path), 1, &earlier)
            .expect("the copy is put back");
        let store = GrantDirectory::open(&path).expect("the store opens");
        assert_eq!(store.stored_policy().expect("reads"), Some(later.clone()));
        drop(store);

        // The copy and the row at one sequence, the row's content another's.
        put_back(&path, &earlier, 2);
        super::super::mirror::write(&super::super::mirror::file_beside(&path), 2, &later)
            .expect("the copy is put back");
        let store = GrantDirectory::open(&path).expect("the store opens");
        assert_eq!(
            store.stored_policy().expect("reads"),
            Some(earlier),
            "an equal sequence leaves the row the policy"
        );
    }

    /// A copy that cannot be read stops nothing: the registry's row is the policy, and the next
    /// write replaces the copy.
    #[test]
    fn a_copy_that_cannot_be_read_leaves_the_registrys_row_the_policy() {
        let directory = owner_only_directory();
        let path = directory.path().join("registry.db");
        let (_, later) = later_policy();
        let store = GrantDirectory::open(&path).expect("the store is created");
        store.store_policy(&later).expect("the policy");
        drop(store);
        let copy = super::super::mirror::file_beside(&path);
        kr_ipc::paths::write_owner_only_file(&copy, b"not a copy").expect("the copy is damaged");

        let store = GrantDirectory::open(&path).expect("the store opens");
        assert_eq!(store.stored_policy().expect("reads"), Some(later.clone()));
        store.store_policy(&later).expect("the next write");
        assert!(
            super::super::mirror::read(&copy)
                .expect("a copy again")
                .is_some(),
            "the write replaced the damaged copy"
        );
    }

    /// KR-REQ-24.15: a policy row an earlier build wrote is upgraded once, when the store opens,
    /// and keeps its floors, its exclusive management and its offline bound; its enrolment, which
    /// pinned no key, is not carried. A second open writes nothing.
    #[test]
    fn an_existing_policy_row_is_upgraded_once_and_keeps_its_floors() {
        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store is created"));
        write_raw_policy(&path, &earlier_bytes());

        let opened = GrantDirectory::open(&path).expect("the store opens and upgrades the row");
        let upgraded = opened
            .stored_policy()
            .expect("the row reads")
            .expect("a policy row");
        assert_eq!(upgraded.accepted_floor, AuthorityRevision::new(7));
        assert_eq!(upgraded.utc_floor_ms, TimestampMs::new(4_102_444_800_000));
        assert!(upgraded.exclusively_managed);
        assert_eq!(
            upgraded.offline,
            Nullable::some(OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(86_400_000),
                last_synchronised_at_ms: Nullable::some(TimestampMs::new(1_767_225_600_000)),
            })
        );
        assert!(
            upgraded.enrolments.is_empty(),
            "an unverified enrolment is not carried"
        );
        assert!(upgraded.lease_records.is_empty());
        drop(opened);

        let once = raw_policy(&path).expect("the upgraded row");
        drop(GrantDirectory::open(&path).expect("the store opens again"));
        assert_eq!(
            raw_policy(&path).expect("the row"),
            once,
            "a second open writes nothing"
        );
    }

    /// The controls: this build's reader alone refuses the earlier shape, so no reader of it
    /// remains outside the upgrade; and a row this build wrote opens with nothing upgraded.
    #[test]
    fn only_the_upgrade_reads_the_earlier_policy_shape() {
        assert!(
            kr_cbor::from_canonical_slice::<StoredPolicy>(
                &earlier_bytes(),
                &kr_cbor::Limits::DEFAULT
            )
            .is_err(),
            "this build's reader refuses the earlier shape"
        );

        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store is created");
        let current = StoredPolicy {
            accepted_floor: AuthorityRevision::new(3),
            utc_floor_ms: TimestampMs::new(5),
            exclusively_managed: false,
            offline: Nullable::null(),
            enrolments: Vec::new(),
            lease_records: Vec::new(),
        };
        store.store_policy(&current).expect("the row is written");
        drop(store);
        let written = raw_policy(&path).expect("the row");
        drop(GrantDirectory::open(&path).expect("the store opens again"));
        assert_eq!(
            raw_policy(&path).expect("the row"),
            written,
            "nothing is upgraded"
        );

        write_raw_policy(&path, b"not a policy");
        assert!(
            GrantDirectory::open(&path).is_err(),
            "a row that is neither shape refuses the open"
        );
    }

    /// Raw rows in the receipts table, as an earlier build wrote them.
    fn write_raw_receipt(path: &Path, action: u8, result: &[u8]) {
        Connection::open(path)
            .expect("the store opens")
            .execute(
                "INSERT INTO authority_receipts
                     (actor_id, action_id, payload_digest, claimed_at_ms, result, recorded_at_ms)
                 VALUES ('local:501', ?1, ?2, 1000, ?3, 2000)",
                params![[action; 16].as_slice(), [action; 32].as_slice(), result],
            )
            .expect("the row is written");
    }

    fn raw_receipt(path: &Path, action: u8) -> (Vec<u8>, i64, Vec<u8>) {
        Connection::open(path)
            .expect("the store opens")
            .query_row(
                "SELECT result, recorded_at_ms, payload_digest FROM authority_receipts
                  WHERE action_id = ?1",
                params![[action; 16].as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the row reads")
    }

    /// KR-REQ-09.16: a delegation's answer stored by an earlier build comes forward once when the
    /// store opens. One that carried a session's content cannot be read again, because it names no
    /// session, and is forgotten rather than given back under authority that may have ended; every
    /// other answer gains the two fields as nothing; a row that is not such an answer, and one
    /// already in this build's shape, are as they were; a second open writes nothing.
    #[test]
    fn a_delegation_answer_an_earlier_build_stored_comes_forward_once_when_the_store_opens() {
        use kr_protocol::voice::{
            VoiceDelegateResult, VoiceDelegationId, VoiceDelegationOutcome, VoiceRefusal,
        };

        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store is created"));

        let id = VoiceDelegationId::new("item_one").expect("a delegation");
        let earlier = |outcome: VoiceDelegationOutcome| {
            kr_cbor::to_canonical_vec(&EarlierDelegationResult {
                delegation_id: id.clone(),
                outcome,
            })
            .expect("the earlier shape encodes")
        };
        let read = earlier(VoiceDelegationOutcome::Performed {
            action_id: ActionId::new(Uuid::from_bytes([0x61; 16])),
            summary: "session 3 is live in /work".to_owned(),
        });
        let admitted = earlier(VoiceDelegationOutcome::Admitted {
            action_id: ActionId::new(Uuid::from_bytes([0x62; 16])),
            note: "admitted".to_owned(),
        });
        let refused = earlier(VoiceDelegationOutcome::Refused {
            reason: VoiceRefusal::OutsideVoiceGrant,
            message: "this voice grant does not permit that".to_owned(),
        });
        assert!(
            kr_cbor::from_canonical_slice::<VoiceDelegateResult>(
                &admitted,
                &kr_cbor::Limits::DEFAULT
            )
            .is_err(),
            "this build's reader refuses what the earlier build stored"
        );
        write_raw_receipt(&path, 1, &read);
        write_raw_receipt(&path, 2, &admitted);
        write_raw_receipt(&path, 3, &refused);
        // Not a delegation's answer, though it holds the name of its field; and an answer already
        // in this build's shape.
        let other = kr_cbor::to_canonical_vec(&std::collections::BTreeMap::from([(
            "delegation_id_note",
            "not an answer",
        )]))
        .expect("a map encodes");
        write_raw_receipt(&path, 4, &other);
        let current = kr_cbor::to_canonical_vec(&VoiceDelegateResult {
            delegation_id: id.clone(),
            action: Nullable::some(kr_protocol::voice::VoiceAction::Status),
            session_id: Nullable::null(),
            outcome: VoiceDelegationOutcome::Admitted {
                action_id: ActionId::new(Uuid::from_bytes([0x63; 16])),
                note: "admitted".to_owned(),
            },
        })
        .expect("encodes");
        write_raw_receipt(&path, 5, &current);

        drop(GrantDirectory::open(&path).expect("the store opens and brings the rows forward"));

        let answered = |action: u8| {
            kr_cbor::from_canonical_slice::<VoiceDelegateResult>(
                &raw_receipt(&path, action).0,
                &kr_cbor::Limits::DEFAULT,
            )
            .expect("an answer this build reads")
        };
        for (action, outcome) in [
            (
                2,
                VoiceDelegationOutcome::Admitted {
                    action_id: ActionId::new(Uuid::from_bytes([0x62; 16])),
                    note: "admitted".to_owned(),
                },
            ),
            (
                3,
                VoiceDelegationOutcome::Refused {
                    reason: VoiceRefusal::OutsideVoiceGrant,
                    message: "this voice grant does not permit that".to_owned(),
                },
            ),
        ] {
            let now = answered(action);
            assert_eq!(now.delegation_id, id);
            assert_eq!(now.action, Nullable::null());
            assert_eq!(now.session_id, Nullable::null());
            assert_eq!(now.outcome, outcome);
        }
        let (kept, recorded_at, _) = {
            let connection = Connection::open(&path).expect("the store opens");
            let row: (Option<Vec<u8>>, Option<i64>) = connection
                .query_row(
                    "SELECT result, recorded_at_ms FROM authority_receipts WHERE action_id = ?1",
                    params![[1_u8; 16].as_slice()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("the row reads");
            (row.0, row.1, ())
        };
        assert_eq!(
            kept, None,
            "the read's content is not kept: nothing names its session"
        );
        assert_eq!(recorded_at, None);
        assert_eq!(
            raw_receipt(&path, 4).0,
            other,
            "a row that is no answer is as it was"
        );
        assert_eq!(
            raw_receipt(&path, 5).0,
            current,
            "an answer in this shape is as it was"
        );

        let written = raw_receipt(&path, 2);
        drop(GrantDirectory::open(&path).expect("the store opens again"));
        assert_eq!(raw_receipt(&path, 2), written, "nothing is upgraded twice");
    }

    /// KR-REQ-09.12: the answers stored for a voice stop and for a replacement of a voice grant by
    /// an earlier build, which reported no barrier, come forward once when the store opens, each
    /// with a barrier of none and every other field as it was. A row that is no such answer and one
    /// already in this build's shape are as they were, and a second open writes nothing.
    #[test]
    fn a_voice_stop_and_grant_answer_an_earlier_build_stored_come_forward_once_when_the_store_opens()
     {
        use kr_protocol::ids::VoiceSessionId;
        use kr_protocol::voice::{
            VoiceAction, VoiceGrantResult, VoiceGrantStatement, VoiceStopResult,
        };

        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store is created"));

        let actions: kr_protocol::scalars::CanonicalSet<VoiceAction> =
            [VoiceAction::Status].into_iter().collect();
        let sessions: kr_protocol::scalars::CanonicalSet<SessionId> =
            [SessionId::new(Uuid::from_bytes([0x71; 16]))]
                .into_iter()
                .collect();
        let earlier_stop = EarlierVoiceStopResult {
            voice_session_id: VoiceSessionId::new(Uuid::from_bytes([0x72; 16])),
            revoked_grant_id: GrantId::new(Uuid::from_bytes([0x73; 16])),
            revoked_at_ms: TimestampMs::new(1_700_000_000_000),
            broker_notified: true,
            sessions_left_running: sessions.clone(),
        };
        let earlier_grant = EarlierVoiceGrantResult {
            grant_id: GrantId::new(Uuid::from_bytes([0x74; 16])),
            device_id: DeviceId::new(Uuid::from_bytes([0x75; 16])),
            statement: VoiceGrantStatement::of(&actions),
            not_held_by_device: [VoiceAction::Brief].into_iter().collect(),
        };
        let stop = kr_cbor::to_canonical_vec(&earlier_stop).expect("the earlier shape encodes");
        let grant = kr_cbor::to_canonical_vec(&earlier_grant).expect("the earlier shape encodes");
        assert!(
            kr_cbor::from_canonical_slice::<VoiceStopResult>(&stop, &kr_cbor::Limits::DEFAULT)
                .is_err()
                && kr_cbor::from_canonical_slice::<VoiceGrantResult>(
                    &grant,
                    &kr_cbor::Limits::DEFAULT
                )
                .is_err(),
            "this build's readers refuse what the earlier build stored"
        );
        write_raw_receipt(&path, 1, &stop);
        write_raw_receipt(&path, 2, &grant);
        // Not an answer, though it holds the name of a field; and an answer already in this shape.
        let other = kr_cbor::to_canonical_vec(&std::collections::BTreeMap::from([(
            "sessions_left_running_note",
            "not an answer",
        )]))
        .expect("a map encodes");
        write_raw_receipt(&path, 3, &other);
        let current = kr_cbor::to_canonical_vec(&VoiceStopResult {
            voice_session_id: earlier_stop.voice_session_id,
            revoked_grant_id: earlier_stop.revoked_grant_id,
            revoked_at_ms: earlier_stop.revoked_at_ms,
            broker_notified: false,
            sessions_left_running: sessions.clone(),
            barrier: Nullable::some(kr_protocol::action::RevocationBarrier::new(
                AuthorityRevision::new(9),
                Vec::new(),
            )),
        })
        .expect("encodes");
        write_raw_receipt(&path, 4, &current);

        drop(GrantDirectory::open(&path).expect("the store opens and brings the rows forward"));

        let read = |action: u8| raw_receipt(&path, action).0;
        let stopped: VoiceStopResult =
            kr_cbor::from_canonical_slice(&read(1), &kr_cbor::Limits::DEFAULT)
                .expect("a stop answer this build reads");
        assert_eq!(stopped.voice_session_id, earlier_stop.voice_session_id);
        assert_eq!(stopped.revoked_grant_id, earlier_stop.revoked_grant_id);
        assert_eq!(stopped.revoked_at_ms, earlier_stop.revoked_at_ms);
        assert!(stopped.broker_notified);
        assert_eq!(stopped.sessions_left_running, sessions);
        assert_eq!(stopped.barrier, Nullable::null());
        let granted: VoiceGrantResult =
            kr_cbor::from_canonical_slice(&read(2), &kr_cbor::Limits::DEFAULT)
                .expect("a grant answer this build reads");
        assert_eq!(granted.grant_id, earlier_grant.grant_id);
        assert_eq!(granted.device_id, earlier_grant.device_id);
        assert_eq!(granted.statement, earlier_grant.statement);
        assert_eq!(granted.not_held_by_device, earlier_grant.not_held_by_device);
        assert_eq!(granted.barrier, Nullable::null());
        assert_eq!(read(3), other, "a row that is no answer is as it was");
        assert_eq!(read(4), current, "an answer in this shape is as it was");

        let written = (read(1), read(2));
        drop(GrantDirectory::open(&path).expect("the store opens again"));
        assert_eq!((read(1), read(2)), written, "nothing is upgraded twice");
    }

    /// KR-REQ-09.12: the grant store's own open leaves the kept answer of a `voice.start` as an
    /// earlier build kept it. The registry brings it forward, in one transaction with the version,
    /// so that no version this build opens holds an answer its reader refuses.
    #[test]
    fn opening_the_grant_store_alone_leaves_a_start_answer_as_an_earlier_build_kept_it() {
        use super::earlier_start_answer;

        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store is created"));
        let stored = earlier_start_answer::kept();
        assert!(earlier_start_answer::is_earlier(&stored));
        write_raw_receipt(&path, 1, &stored);

        drop(GrantDirectory::open(&path).expect("the store opens"));

        assert_eq!(
            raw_receipt(&path, 1).0,
            stored,
            "the answer's bytes are as they were"
        );
    }

    /// A revocation's answer in the shape an earlier build stored: every list whole.
    fn earlier_answer(grants: usize, names: usize, detail: &str) -> EarlierRevocationResult {
        use kr_protocol::action::{BarrierState, FencedAction, PossiblyExecutedAction};
        use kr_protocol::ids::ActorId;
        use kr_protocol::scalars::U64;

        let actor = ActorId::new("device:phone").expect("a principal");
        EarlierRevocationResult {
            authority_revision: AuthorityRevision::new(9),
            revoked_grants: (0..grants as u128)
                .map(|index| GrantId::new(Uuid::from_bytes((0x1000 + index).to_be_bytes())))
                .collect(),
            barrier: EarlierRevocationBarrier {
                authority_revision: AuthorityRevision::new(9),
                workers: vec![EarlierWorkerBarrier {
                    session_id: SessionId::new(Uuid::from_bytes([0x44; 16])),
                    state: BarrierState::Acknowledged,
                    acknowledged_revision: Nullable::some(AuthorityRevision::new(9)),
                    rejected_actions: (0..names as u128)
                        .map(|index| FencedAction {
                            actor_id: actor.clone(),
                            action_id: ActionId::new(Uuid::from_bytes(
                                (0x3000 + index).to_be_bytes(),
                            )),
                        })
                        .collect(),
                    possibly_executed: (0..names as u128)
                        .map(|index| PossiblyExecutedAction {
                            action_id: ActionId::new(Uuid::from_bytes(
                                (0x3000 + index).to_be_bytes(),
                            )),
                            actor_id: actor.clone(),
                            method: kr_protocol::method::Method::AgentApprovalRespond.into(),
                            state: kr_protocol::receipt::ReceiptState::Unknown,
                        })
                        .collect(),
                    omitted_actions: U64::new(0),
                    names_pending: U64::new(0),
                    detail: detail.to_owned(),
                }],
            },
        }
    }

    /// KR-REQ-09.12: a revocation's answer stored by an earlier build, larger than one frame
    /// carries, is cut and counted once when the store opens. Its claim and its time are as they
    /// were, a row that is not such an answer is as it was, and a second open writes nothing.
    #[test]
    fn an_answer_an_earlier_build_stored_is_cut_and_counted_once_when_the_store_opens() {
        use kr_protocol::sharing::RevocationResult;

        let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
        let path = directory.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store is created"));

        let grants = kr_cbor::Limits::DEFAULT.max_collection_len + 5;
        let earlier =
            kr_cbor::to_canonical_vec(&earlier_answer(grants, 5_000, "the worker fenced it"))
                .expect("the earlier shape encodes");
        assert!(
            kr_cbor::from_canonical_slice::<RevocationResult>(&earlier, &kr_cbor::Limits::DEFAULT)
                .is_err(),
            "this build's reader refuses what the earlier build stored"
        );
        write_raw_receipt(&path, 1, &earlier);
        // A result that is not a revocation's answer, one in this build's shape, and an answer
        // that is small.
        let other = kr_cbor::to_canonical_vec(&std::collections::BTreeMap::from([(
            "revoked_grants_note",
            "not an answer",
        )]))
        .expect("a map encodes");
        write_raw_receipt(&path, 2, &other);
        let current =
            kr_cbor::to_canonical_vec(&earlier_answer(2, 1, "the worker fenced it").cut())
                .expect("encodes");
        write_raw_receipt(&path, 3, &current);
        let small = kr_cbor::to_canonical_vec(&earlier_answer(3, 2, "the worker fenced it"))
            .expect("encodes");
        write_raw_receipt(&path, 4, &small);
        // Answers in the earlier shape whose own words hold the name of the field this build added,
        // one small and one larger than a frame carries.
        let wordy = kr_cbor::to_canonical_vec(&earlier_answer(3, 2, "revoked_grants_total"))
            .expect("encodes");
        write_raw_receipt(&path, 5, &wordy);
        // A grant list the earlier type would have refused, naming one grant twice: not an answer
        // an earlier build wrote, so it is left as it is.
        #[derive(serde::Serialize)]
        struct Repeating {
            authority_revision: AuthorityRevision,
            revoked_grants: Vec<GrantId>,
            barrier: EarlierRevocationBarrier,
        }
        let shaped = earlier_answer(3, 1, "the worker fenced it");
        let twice = GrantId::new(Uuid::from_bytes([0x11; 16]));
        let repeating = kr_cbor::to_canonical_vec(&Repeating {
            authority_revision: shaped.authority_revision,
            revoked_grants: vec![twice, twice],
            barrier: shaped.barrier,
        })
        .expect("encodes");
        write_raw_receipt(&path, 7, &repeating);
        let wordy_large =
            kr_cbor::to_canonical_vec(&earlier_answer(grants, 5_000, "revoked_grants_total"))
                .expect("encodes");
        write_raw_receipt(&path, 6, &wordy_large);

        drop(GrantDirectory::open(&path).expect("the store opens and upgrades the row"));

        let (cut, recorded_at, digest) = raw_receipt(&path, 1);
        assert_ne!(cut, earlier, "the stored answer was rewritten");
        let read: RevocationResult = kr_cbor::from_canonical_slice(&cut, &kr_cbor::Limits::DEFAULT)
            .expect("this build's reader reads it, inside the decoder's limits");
        assert_eq!(read.revoked_grants_total.get(), grants as u64);
        assert!(read.revoked_grants.len() < grants);
        assert_eq!(read.authority_revision, AuthorityRevision::new(9));
        assert_eq!(read.barrier.workers_total.get(), 1);
        let worker = &read.barrier.workers[0];
        assert_eq!(worker.rejected_actions_total.get(), 5_000);
        assert_eq!(worker.possibly_executed_total.get(), 5_000);
        assert_eq!(worker.detail, "the worker fenced it");
        assert!(read.fits_a_frame());
        assert_eq!(
            recorded_at, 2000,
            "the time the answer was recorded is kept"
        );
        assert_eq!(digest, [1_u8; 32].to_vec(), "and the claim it answers");

        assert_eq!(
            raw_receipt(&path, 2).0,
            other,
            "another result is left as it is"
        );
        assert_eq!(
            raw_receipt(&path, 3).0,
            current,
            "so is one in this build's shape"
        );
        let small_read: RevocationResult =
            kr_cbor::from_canonical_slice(&raw_receipt(&path, 4).0, &kr_cbor::Limits::DEFAULT)
                .expect("a small answer is read in this build's shape");
        assert_eq!(small_read.revoked_grants.len(), 3);
        assert_eq!(small_read.revoked_grants_total.get(), 3);

        assert_eq!(
            raw_receipt(&path, 7).0,
            repeating,
            "a grant list the earlier type refused is left as it is"
        );
        for (action, expected_grants) in [(5_u8, 3_usize), (6, grants)] {
            let read: RevocationResult = kr_cbor::from_canonical_slice(
                &raw_receipt(&path, action).0,
                &kr_cbor::Limits::DEFAULT,
            )
            .expect(
                "an earlier answer whose words name the new field is read in this build's shape",
            );
            assert_eq!(read.revoked_grants_total.get(), expected_grants as u64);
            assert_eq!(read.barrier.workers[0].detail, "revoked_grants_total");
        }

        let written = raw_receipt(&path, 1).0;
        drop(GrantDirectory::open(&path).expect("the store opens again"));
        assert_eq!(
            raw_receipt(&path, 1).0,
            written,
            "a second open writes nothing"
        );
    }

    /// The policy of a host at authority revision `revision`, as the store keeps it.
    fn policy_at(revision: u64) -> StoredPolicy {
        super::super::HostPolicy::personal(AuthorityRevision::new(revision)).snapshot()
    }

    /// A claim on an action, held by this attempt.
    fn claimed(store: &GrantDirectory) -> ClaimHold {
        let actor = ActorId::new("local:1").expect("an actor");
        let digest = Digest256::from_bytes([3; 32]);
        match store
            .claim_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest, 1)
            .expect("the claim is written")
        {
            ActionClaim::Claimed { hold } => hold,
            ActionClaim::Recorded(_) => panic!("a first claim on an action is this attempt's"),
        }
    }

    /// KR-REQ-09.09: a receipt kept under a refusal code this build does not know is a record that
    /// cannot be read, for the lookup and for the claim: what the action did is not known, and the
    /// caller is not given a refusal of its argument.
    #[test]
    fn a_receipt_kept_under_a_refusal_code_this_build_lacks_is_a_record_that_cannot_be_read() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        let store = GrantDirectory::open(&path).expect("the store opens");
        let actor = ActorId::new("local:1").expect("an actor");
        let action = ActionId::new(Uuid::from_bytes([9; 16]));
        let digest = Digest256::from_bytes([3; 32]);
        Connection::open(&path)
            .expect("the store opens beside the directory's own handle")
            .execute(
                "INSERT INTO authority_receipts
                     (actor_id, action_id, payload_digest, claimed_at_ms, result, recorded_at_ms,
                      refusal_code, refusal_detail)
                 VALUES (?1, ?2, ?3, 1, NULL, 1, 'A_CODE_THIS_BUILD_LACKS', 'no')",
                params![
                    actor.as_str(),
                    [9u8; 16].as_slice(),
                    digest.as_bytes().as_slice()
                ],
            )
            .expect("the receipt is written");

        let looked_up = store
            .recorded_action(&actor, action, &digest)
            .expect_err("a refusal that cannot be read is not given back");
        assert!(
            matches!(looked_up, ControllerError::Uncertain { .. }),
            "{looked_up:?}"
        );
        let Err(claimed) = store.claim_action(&actor, action, &digest, 2) else {
            panic!("a refusal that cannot be read is not claimed over");
        };
        assert!(
            matches!(claimed, ControllerError::Uncertain { .. }),
            "{claimed:?}"
        );
    }

    /// KR-REQ-09.09: a refusal kept under a word that a later build wrote reads as a record of an
    /// action whose outcome is not known, and the answer names the word; a refusal under a code this
    /// build defines is given back as it was; and text that is not spelt as a code is never copied
    /// into what is said.
    #[test]
    fn a_refusal_kept_under_a_word_no_build_here_defines_names_the_word_and_is_never_a_refusal() {
        let keep = |code: &str| {
            let directory = tempfile::tempdir().expect("a directory");
            let path = directory.path().join("registry.sqlite3");
            let store = GrantDirectory::open(&path).expect("the store opens");
            let actor = ActorId::new("local:1").expect("an actor");
            let digest = Digest256::from_bytes([3; 32]);
            Connection::open(&path)
                .expect("the store opens beside the directory's own handle")
                .execute(
                    "INSERT INTO authority_receipts
                         (actor_id, action_id, payload_digest, claimed_at_ms, result, recorded_at_ms,
                          refusal_code, refusal_detail)
                     VALUES (?1, ?2, ?3, 1, NULL, 1, ?4, 'no')",
                    params![
                        actor.as_str(),
                        [9u8; 16].as_slice(),
                        digest.as_bytes().as_slice(),
                        code
                    ],
                )
                .expect("the receipt is written");
            let looked_up =
                store.recorded_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest);
            let claimed =
                store.claim_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest, 2);
            (directory, looked_up, claimed.err())
        };
        let detail_of = |error: ControllerError| match error {
            ControllerError::Uncertain { detail } => detail,
            other => panic!("not an outcome that is not known: {other:?}"),
        };

        let (_directory, looked_up, claimed) = keep("A_CODE_FROM_A_LATER_BUILD");
        let detail = detail_of(looked_up.expect_err("a refusal that cannot be read"));
        assert!(detail.contains("A_CODE_FROM_A_LATER_BUILD"), "{detail}");
        let detail = detail_of(claimed.expect("a claim over it is refused"));
        assert!(detail.contains("A_CODE_FROM_A_LATER_BUILD"), "{detail}");

        let (_directory, looked_up, _) = keep("PLUGIN_DISABLED");
        assert_eq!(
            looked_up.expect("a refusal under a defined code reads"),
            Some(ActionRecord::Refused {
                code: ErrorCode::PluginDisabled,
                detail: "no".to_owned()
            })
        );

        let (_directory, looked_up, _) = keep("run `rm -rf ~` in /Users/someone\n");
        let detail = detail_of(looked_up.expect_err("a refusal that cannot be read"));
        assert!(!detail.contains("rm -rf"), "{detail}");
        assert!(!detail.contains("/Users"), "{detail}");
    }

    /// A policy and the answer to the action that changed it are written together or not at all:
    /// a check that refuses inside the transaction, after the store's lock is held and before the
    /// first write, leaves the policy and the claim as they were, and so does a claim that holds
    /// an outcome already.
    #[test]
    fn a_policy_and_the_answer_to_its_action_are_written_together_or_not_at_all() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        let store = GrantDirectory::open(&path).expect("the store opens");
        let before = policy_at(1);
        store.store_policy(&before).expect("the policy is written");
        let hold = claimed(&store);

        let refused = store.store_policy_claimed(&policy_at(2), &hold, b"answer", 2, || {
            Err(ControllerError::PermissionDenied {
                detail: "the admission lapsed while the store's lock was awaited".to_owned(),
            })
        });
        assert!(
            matches!(refused, Err(ControllerError::PermissionDenied { .. })),
            "{refused:?}"
        );
        assert_eq!(store.stored_policy().expect("reads"), Some(before.clone()));
        let actor = ActorId::new("local:1").expect("an actor");
        let digest = Digest256::from_bytes([3; 32]);
        assert!(
            matches!(
                store.recorded_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest),
                Ok(Some(ActionRecord::InFlight))
            ),
            "the claim holds no answer"
        );

        // The control: with nothing refusing, both are written, and the answer is the claim's.
        store
            .store_policy_claimed(&policy_at(2), &hold, b"answer", 2, || Ok(()))
            .expect("the policy and the answer are written");
        assert_eq!(store.stored_policy().expect("reads"), Some(policy_at(2)));
        drop(hold);
        assert_eq!(
            store
                .recorded_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest)
                .expect("reads"),
            Some(ActionRecord::Answered {
                result: b"answer".to_vec(),
                reads: None
            })
        );

        // A claim that holds an outcome already takes no second one, and the policy it would have
        // written is not written either.
        let again =
            store.claim_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest, 3);
        assert!(matches!(again, Ok(ActionClaim::Recorded(_))));
        let other = ActionId::new(Uuid::from_bytes([8; 16]));
        let ActionClaim::Claimed { hold: second } = store
            .claim_action(&actor, other, &digest, 4)
            .expect("a second action's claim")
        else {
            panic!("a new action is this attempt's");
        };
        store
            .retain_result(&second, b"first", 5)
            .expect("the answer is kept");
        let late = store.store_policy_claimed(&policy_at(3), &second, b"second", 6, || Ok(()));
        assert!(late.is_err(), "{late:?}");
        assert_eq!(
            store.stored_policy().expect("reads"),
            Some(policy_at(2)),
            "the policy did not move"
        );
    }

    /// A revocation's result is kept with what its entries read in the one write that keeps it,
    /// and the slot that holds it fills once: a second record is refused, and the result a claim
    /// holds takes no second write that could pair it with another record.
    #[test]
    fn a_result_is_kept_with_what_its_entries_read_in_one_write() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        let store = GrantDirectory::open(&path).expect("the store opens");
        let hold = claimed(&store);
        assert!(hold.keep_reads(b"first".to_vec()), "the first is kept");
        assert!(!hold.keep_reads(b"second".to_vec()), "the slot fills once");
        store
            .retain_result(&hold, b"answer", 2)
            .expect("the answer is kept");
        drop(hold);
        let actor = ActorId::new("local:1").expect("an actor");
        let digest = Digest256::from_bytes([3; 32]);
        let action = ActionId::new(Uuid::from_bytes([9; 16]));
        let kept = ActionRecord::Answered {
            result: b"answer".to_vec(),
            reads: Some(b"first".to_vec()),
        };
        assert_eq!(
            store
                .recorded_action(&actor, action, &digest)
                .expect("reads"),
            Some(kept.clone())
        );
        // The row is immutable once it holds a result: nothing later pairs it with other reads.
        let ActionClaim::Recorded(_) = store
            .claim_action(&actor, action, &digest, 3)
            .expect("a second claim")
        else {
            panic!("the action holds an answer already");
        };
        assert_eq!(
            store
                .recorded_action(&actor, action, &digest)
                .expect("reads"),
            Some(kept)
        );
    }

    /// A result kept by an attempt that filled no slot reads as one whose entries' reads are not
    /// known: the column holds nothing, and so does a result another writer kept.
    #[test]
    fn a_result_kept_without_what_its_entries_read_reads_as_not_known() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        let store = GrantDirectory::open(&path).expect("the store opens");
        let hold = claimed(&store);
        store
            .retain_result(&hold, b"answer", 2)
            .expect("the answer is kept");
        drop(hold);
        let actor = ActorId::new("local:1").expect("an actor");
        let digest = Digest256::from_bytes([3; 32]);
        assert_eq!(
            store
                .recorded_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest)
                .expect("reads"),
            Some(ActionRecord::Answered {
                result: b"answer".to_vec(),
                reads: None
            })
        );
    }

    /// A receipts table that an earlier build wrote, with no column for what a result's entries
    /// read, gains it empty on open, keeps its rows as they were, and a second open changes nothing.
    #[test]
    fn a_receipts_table_without_the_reads_column_gains_it_and_keeps_its_rows() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        {
            let connection = Connection::open(&path).expect("a database");
            connection
                .execute_batch(
                    "CREATE TABLE authority_receipts (
                         actor_id       TEXT NOT NULL,
                         action_id      BLOB NOT NULL,
                         payload_digest BLOB NOT NULL,
                         claimed_at_ms  INTEGER NOT NULL,
                         result         BLOB,
                         recorded_at_ms INTEGER,
                         refusal_code   TEXT,
                         refusal_detail TEXT,
                         withdrawn      BLOB,
                         PRIMARY KEY (actor_id, action_id)
                     );",
                )
                .expect("the earlier table");
            connection
                .execute(
                    "INSERT INTO authority_receipts
                         (actor_id, action_id, payload_digest, claimed_at_ms, result, recorded_at_ms)
                     VALUES ('local:1', ?1, ?2, 1, x'6b657074', 2)",
                    params![[9_u8; 16].as_slice(), [3_u8; 32].as_slice()],
                )
                .expect("an answered row");
        }
        let actor = ActorId::new("local:1").expect("an actor");
        let digest = Digest256::from_bytes([3; 32]);
        for _ in 0..2 {
            let store = GrantDirectory::open(&path).expect("the store opens");
            assert_eq!(
                store
                    .recorded_action(&actor, ActionId::new(Uuid::from_bytes([9; 16])), &digest)
                    .expect("reads"),
                Some(ActionRecord::Answered {
                    result: b"kept".to_vec(),
                    reads: None
                }),
                "the row stays as it was, with nothing read"
            );
        }
        let connection = Connection::open(&path).expect("a database");
        let columns: Vec<String> = connection
            .prepare(
                "SELECT name FROM pragma_table_info('authority_receipts') WHERE name = 'reads'",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .expect("the columns");
        assert_eq!(
            columns,
            vec!["reads".to_owned()],
            "the column is added once"
        );
    }
}

/// A store whose previous holder is still letting go of its index opens at once, and holds what that
/// holder committed. On Windows a process that is ending releases its locks on a store's
/// write-ahead index before the system removes its mapping of it, and the next process to open the
/// store in that interval gets the store: SQLite clears the start of an index it cannot truncate
/// and goes on.
#[cfg(all(test, windows))]
mod a_previous_holder_that_is_letting_go {
    use super::*;

    #[test]
    fn the_open_succeeds_and_reads_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.sqlite3");
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&path, || {
            GrantDirectory::open(&path).map(drop)
        });
    }
}

/// What the revocation of one device's grants reads and returns, for eight shapes of trees and for
/// the stores an edit by hand leaves.
#[cfg(test)]
mod a_devices_revocation {
    mod damaged_rows;
    mod withdrawal;

    use super::*;
    use kr_protocol::grant::{EnvironmentSelector, HistoryScope, SessionSelector};
    use kr_protocol::ids::{AuthorityRevision, EnvironmentId};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Uuid};

    /// The device a case revokes, and the one that holds what the first is not to lose.
    const DEVICE: u8 = 1;
    const OTHER_DEVICE: u8 = 2;

    /// One grant of a case's forest. `number` names it and puts it in the order the store lists a
    /// device's grants (the identifier's leading bytes, which the listing sorts by); the grants
    /// are issued in the order of the forest's list, so a parent comes before its children.
    #[derive(Clone, Copy)]
    struct Node {
        number: u32,
        parent: Option<u32>,
        holder: u8,
    }

    fn id_of(number: u32) -> GrantId {
        let mut bytes = [0_u8; 16];
        bytes[..4].copy_from_slice(&number.to_be_bytes());
        bytes[15] = 0x77;
        GrantId::new(Uuid::from_bytes(bytes))
    }

    fn device_of(byte: u8) -> DeviceId {
        DeviceId::new(Uuid::from_bytes([byte; 16]))
    }

    fn record_of(node: &Node) -> GrantRecord {
        let session = SessionId::new(Uuid::from_bytes([0xa0; 16]));
        GrantRecord {
            grant: Grant {
                grant_id: id_of(node.number),
                parent_grant_id: Nullable(node.parent.map(id_of)),
                issuer_device_id: device_of(0xf0),
                recipient_device_id: device_of(node.holder),
                authority_revision: AuthorityRevision::new(1),
                environment_selector: EnvironmentSelector::These {
                    environment_ids: [EnvironmentId::new(Uuid::from_bytes([0xe0; 16]))]
                        .into_iter()
                        .collect(),
                },
                session_selector: SessionSelector::These {
                    session_ids: [session].into_iter().collect(),
                },
                actions: [ActionRight::SessionView, ActionRight::TerminalInput]
                    .into_iter()
                    .collect(),
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: false,
                    named_questions: CanonicalSet::from_iter([]),
                    named_approvals: CanonicalSet::from_iter([]),
                },
                expiry: GrantExpiry::Never,
                organisation: Nullable::null(),
            },
            session_id: Some(session),
            issued_at_ms: 1_000,
            activated_at_ms: Some(1_000),
            revoked_at_ms: None,
            revoked_by_parent: None,
        }
    }

    /// A forest of `size` grants, the k-th of them numbered `number_of(k)`, with the parent
    /// `parent_of(k)` names (by k) and the holder `holder_of(k)` names.
    fn forest(
        size: u32,
        number_of: impl Fn(u32) -> u32,
        parent_of: impl Fn(u32) -> Option<u32>,
        holder_of: impl Fn(u32) -> u8,
    ) -> Vec<Node> {
        (1..=size)
            .map(|k| Node {
                number: number_of(k),
                parent: parent_of(k).map(&number_of),
                holder: holder_of(k),
            })
            .collect()
    }

    /// One case's forest, and the grant whose subtree the case revokes before the device's
    /// revocation, when it does.
    struct Shape {
        name: &'static str,
        nodes: Vec<Node>,
        beforehand: Option<u32>,
    }

    /// Eight shapes of grants one device can hold, `size` grants each: a tree or a chain the device
    /// holds whole, with its ancestors listed first and last; many roots; a tree the device holds a
    /// part of, whose root another device holds, so that the walk starts below a root that is not
    /// the device's and one grant the device holds lies below another it holds; and a tree held
    /// whole with a subtree of it, and with all of it, revoked beforehand.
    fn shapes(size: u32) -> Vec<Shape> {
        let ancestors_first = |k: u32| k;
        let ancestors_last = move |k: u32| size + 1 - k;
        let tree = |k: u32| (k > 1).then_some(k / 2);
        let chain = |k: u32| (k > 1).then_some(k - 1);
        let no_parent = |_: u32| None;
        let the_device = |_: u32| DEVICE;
        let shape = |name: &'static str, nodes: Vec<Node>, beforehand: Option<u32>| Shape {
            name,
            nodes,
            beforehand,
        };
        vec![
            shape(
                "a tree held whole, ancestors listed first",
                forest(size, ancestors_first, tree, the_device),
                None,
            ),
            shape(
                "a tree held whole, ancestors listed last",
                forest(size, ancestors_last, tree, the_device),
                None,
            ),
            shape(
                "a chain held whole, ancestors listed first",
                forest(size, ancestors_first, chain, the_device),
                None,
            ),
            shape(
                "a chain held whole, ancestors listed last",
                forest(size, ancestors_last, chain, the_device),
                None,
            ),
            shape(
                "many roots",
                forest(size, ancestors_first, no_parent, the_device),
                None,
            ),
            shape(
                "a tree held in part, below a root another device holds",
                forest(size, ancestors_first, tree, |k| {
                    if k % 2 == 0 { DEVICE } else { OTHER_DEVICE }
                }),
                None,
            ),
            shape(
                "a tree held whole, a subtree of it revoked beforehand",
                forest(size, ancestors_last, tree, the_device),
                Some(size - 1),
            ),
            shape(
                "a tree held whole, all of it revoked beforehand",
                forest(size, ancestors_first, tree, the_device),
                Some(1),
            ),
        ]
    }

    /// How many grants the device's revocation withdraws from `shape`, counted from the forest
    /// alone: the grants not revoked beforehand that the device holds, or that lie below one it
    /// holds.
    fn withdrawn(shape: &Shape) -> usize {
        let parents: BTreeMap<u32, Option<u32>> = shape
            .nodes
            .iter()
            .map(|node| (node.number, node.parent))
            .collect();
        let holders: BTreeMap<u32, u8> = shape
            .nodes
            .iter()
            .map(|node| (node.number, node.holder))
            .collect();
        let line = |number: u32| std::iter::successors(Some(number), |above| parents[above]);
        shape
            .nodes
            .iter()
            .filter(|node| {
                let revoked_beforehand = shape
                    .beforehand
                    .is_some_and(|root| line(node.number).any(|number| number == root));
                !revoked_beforehand && line(node.number).any(|number| holders[&number] == DEVICE)
            })
            .count()
    }

    /// A store holding `shape`.
    fn store_of(shape: &Shape) -> GrantDirectory {
        let store = GrantDirectory::in_memory().expect("a grant store");
        for node in &shape.nodes {
            store
                .issue(&record_of(node), || Ok(()))
                .expect("the grant is issued");
        }
        if let Some(number) = shape.beforehand {
            store
                .revoke(id_of(number), 2_000, || Ok(()))
                .expect("the subtree is revoked beforehand");
        }
        store
    }

    /// A store whose rows are written as they stand, in the order listed and in one transaction,
    /// past what `issue` takes: a parent no row holds, a grant that is its own parent, a cycle.
    /// The row's key is the node's number; when a payload number is given, the grant stored in the
    /// row is the one of that number, so that the key and the grant name two things.
    fn store_written_by_hand(rows: &[(Node, Option<u32>)]) -> GrantDirectory {
        let store = GrantDirectory::in_memory().expect("a grant store");
        store
            .in_transaction(|connection| {
                for (node, payload) in rows {
                    let stored = record_of(&Node {
                        number: payload.unwrap_or(node.number),
                        ..*node
                    });
                    let encoded = kr_cbor::to_canonical_vec(&stored.grant)
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                    write_grant(connection, &record_of(node), &encoded)?;
                }
                Ok(())
            })
            .expect("the rows are written");
        store
    }

    /// A device's revocation decodes each grant row of the store a bounded number of times, however
    /// many grants the device holds and in whatever order the store lists them: a revocation that
    /// reads the whole store again for every grant the device holds does work that grows with the
    /// square of what the device holds, and a tree of the most grants a notice names takes minutes
    /// to revoke that way. Every revocation decodes each row of the store once, whatever there is to
    /// withdraw.
    #[test]
    fn reads_each_grant_row_a_bounded_number_of_times_whatever_the_shape() {
        const SMALL: u32 = 64;
        let mut failures = Vec::new();
        let small = shapes(SMALL);
        let large = shapes(2 * SMALL);
        for (small, large) in small.iter().zip(&large) {
            let mut decoded = Vec::new();
            for shape in [small, large] {
                let store = store_of(shape);
                let rows = u64::try_from(shape.nodes.len()).expect("a count");
                let before = grant_rows_read();
                let revocation = store
                    .revoke_device(device_of(DEVICE), 5_000, || Ok(()), None)
                    .expect("the device's grants are revoked");
                let reads = grant_rows_read() - before;
                let withdrawn = withdrawn(shape);
                assert_eq!(
                    revocation.revoked.len(),
                    withdrawn,
                    "{}, {rows} grants: what the revocation withdrew",
                    shape.name
                );
                if reads > 3 * rows {
                    failures.push(format!(
                        "{}: {rows} grants in the store, {reads} rows decoded, more than three times the rows",
                        shape.name
                    ));
                }
                if reads != rows {
                    failures.push(format!(
                        "{}: {rows} grants in the store and {reads} rows decoded, not one decode of each",
                        shape.name
                    ));
                }
                decoded.push(reads);
            }
            if decoded[1] > 2 * decoded[0] + 3 {
                failures.push(format!(
                    "{}: {} rows decoded at {SMALL} grants and {} at twice that, more than twice and a constant",
                    small.name, decoded[0], decoded[1]
                ));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// What a device's revocation reads to withdraw, as it was read before the grants were read
    /// once for all of the device's roots: each grant the device holds that is not revoked is read
    /// with everything below it, the whole store each time, and what an earlier read took is
    /// dropped afterwards. The cases below compare the plan of a device's revocation with it.
    fn subtrees_read_one_root_at_a_time(
        connection: &Connection,
        held: &[GrantRecord],
    ) -> Result<Vec<(GrantId, Box<[GrantRecord]>)>> {
        let mut claimed: BTreeSet<GrantId> = BTreeSet::new();
        let mut subtrees = Vec::new();
        for record in held {
            if record.revoked_at_ms.is_some() {
                continue;
            }
            let grant_id = record.grant.grant_id;
            let subtree: Box<[GrantRecord]> =
                GrantDirectory::subtree_to_revoke(connection, grant_id)?
                    .into_iter()
                    .filter(|record| claimed.insert(record.grant.grant_id))
                    .collect();
            subtrees.push((grant_id, subtree));
        }
        Ok(subtrees)
    }

    /// `revoke_device` as it was written before the grants were read once for all of the device's
    /// roots, with [`subtrees_read_one_root_at_a_time`] in the place of the new reading and no
    /// claim: what a claim keeps is what this returns as `revoked`, and that code is not changed.
    fn revoke_device_one_root_at_a_time(
        store: &GrantDirectory,
        device_id: DeviceId,
        now_ms: u64,
    ) -> Result<GrantRevocation> {
        store.in_transaction(|connection| {
            let held = read_for_device(connection, device_id)?;
            let mut merged = GrantRevocation::empty(
                held.first()
                    .map_or_else(|| GrantId::new(Uuid::NIL), |record| record.grant.grant_id),
            );
            merged.devices.insert(device_id);
            let subtrees = subtrees_read_one_root_at_a_time(connection, &held)?;
            let covers = format!("the revocation of device {device_id}'s grants");
            let now_ms = next_moment(connection, now_ms)?;
            let mut debt = None;
            let closes = store.held_forwards();
            for (grant_id, subtree) in &subtrees {
                let one = GrantDirectory::revoke_subtree(
                    connection, *grant_id, subtree, now_ms, &mut debt, &covers, &closes,
                )?;
                merged.revoked.extend(one.revoked);
                merged.reached.extend(one.reached);
                merged
                    .reached_holding_leases
                    .extend(one.reached_holding_leases);
                merged.devices.extend(one.devices);
                merged.sessions.extend(one.sessions);
                merged.covers_every_session |= one.covers_every_session;
            }
            merged.debt = debt;
            Ok(merged)
        })
    }

    /// A grant row as it is stored, read with no decode (a row this build refuses is still a row):
    /// its key, the moment it was revoked and the grant it was revoked through.
    type StoredGrant = (Vec<u8>, Option<i64>, Option<Vec<u8>>);

    /// The rows the store holds after a revocation that bear on it, read by SQL with no decode: the
    /// key, the moment of revocation and the revoking parent of every grant row, and the moment and
    /// text of every fence debt.
    fn rows_of(store: &GrantDirectory) -> (Vec<StoredGrant>, Vec<(String, i64)>) {
        store
            .in_transaction(|connection| {
                let debts = connection
                    .prepare(
                        "SELECT covers, recorded_at_ms FROM fence_debt
                          ORDER BY recorded_at_ms, covers",
                    )
                    .map_err(ControllerError::registry)?
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })
                    .map_err(ControllerError::registry)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(ControllerError::registry)?;
                let grants = connection
                    .prepare(
                        "SELECT grant_id, revoked_at_ms, revoked_by_parent FROM grants
                          ORDER BY grant_id",
                    )
                    .map_err(ControllerError::registry)?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .map_err(ControllerError::registry)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(ControllerError::registry)?;
                Ok((grants, debts))
            })
            .expect("the rows read")
    }

    /// What a device's grants are read to withdraw: the entries, or the refusal of the read.
    type Readings = std::result::Result<Vec<(GrantId, Box<[GrantRecord]>)>, String>;

    /// The device's grants `held`, read to be withdrawn once for all of the device's roots and one
    /// root at a time. Reading one root at a time also made an entry with no grant in it for each
    /// root an earlier root had taken; such an entry withdraws nothing (the case below shows the
    /// result and the rows are the same without it), so the comparison leaves it out.
    fn both_readings(store: &GrantDirectory, held: &[GrantRecord]) -> (Readings, Readings) {
        store
            .in_transaction(|connection| {
                Ok((
                    scan_all(connection)
                        .and_then(|scan| {
                            plan_withdrawal(&scan, Roots::Device(device_of(DEVICE)), Scope::Host)
                        })
                        .map(|plan| {
                            plan.subtrees
                                .into_iter()
                                .filter(|subtree| !subtree.unplaced)
                                .map(|subtree| (subtree.under, subtree.rows.into_boxed_slice()))
                                .collect::<Vec<_>>()
                        })
                        .map_err(|error| error.to_string()),
                    subtrees_read_one_root_at_a_time(connection, held)
                        .map(|entries| {
                            entries
                                .into_iter()
                                .filter(|(_, subtree)| !subtree.is_empty())
                                .collect::<Vec<_>>()
                        })
                        .map_err(|error| error.to_string()),
                ))
            })
            .expect("both readings read")
    }

    /// What is read to be withdrawn is what reading one root at a time read, grant for grant and
    /// in the same order, whatever the order the device's grants are listed in, for each store
    /// built here (the eight shapes and the stores an edit by hand leaves): the first of the
    /// device's roots, in the order listed, that reaches a grant keeps it, and the grants of a root
    /// come breadth first. A store whose row keyed 3 carries grant 4 and is the device's is
    /// refused by the device's read before any walk, and the refusal names the key 3.
    #[test]
    fn withdraws_what_a_walk_from_each_of_its_grants_in_turn_withdrew_whatever_the_order_and_the_shape()
     {
        for shape in shapes(64) {
            let name = shape.name;
            let store = store_of(&shape);
            let held = store
                .in_transaction(|connection| read_for_device(connection, device_of(DEVICE)))
                .expect("the device's grants read");
            // The plan takes a device's roots in the order of their keys, which is the order the
            // store lists them in; the walk it is compared with takes them in the order listed.
            let (now, before) = both_readings(&store, &held);
            assert!(now == before, "{name}: what is read to be withdrawn");
        }
    }

    /// A device's revocation returns what it returned, and leaves the grants and the fence debts
    /// as it left them, when the grants are read once for all of the device's roots.
    #[test]
    fn returns_and_leaves_what_a_walk_from_each_of_its_grants_in_turn_returned_and_left() {
        // A debt has an identifier of its own each time: whether one was written is what is compared.
        let told = |result: Result<GrantRevocation>| {
            result
                .map(|revocation| {
                    (
                        revocation.debt.is_some(),
                        GrantRevocation {
                            debt: None,
                            ..revocation
                        },
                    )
                })
                .map_err(|error| error.to_string())
        };
        for shape in shapes(64) {
            let name = shape.name;
            let (before, now) = (store_of(&shape), store_of(&shape));
            let device = device_of(DEVICE);
            let one = revoke_device_one_root_at_a_time(&before, device, 5_000);
            let other = now.revoke_device(device, 5_000, || Ok(()), None);
            assert!(other.is_ok(), "{name}: the revocation is not refused");
            assert!(told(one) == told(other), "{name}: what it returned");
            assert!(
                rows_of(&before) == rows_of(&now),
                "{name}: the rows it left"
            );
        }
    }
}

/// A store with a grants row under a key that is not the identifier of the grant it carries. Only
/// an edit by hand or a damaged file leaves one: every writer files a grant under its own
/// identifier. Such a row is a damaged row: it is refused as unreadable wherever it is read, so a
/// revocation never walks past it and leaves it live.
#[cfg(test)]
mod a_grants_row_whose_key_is_not_its_own {
    use super::*;
    use kr_protocol::grant::{EnvironmentSelector, HistoryScope, SessionSelector};
    use kr_protocol::ids::{AuthorityRevision, EnvironmentId};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Uuid};

    fn id_of(byte: u8) -> GrantId {
        GrantId::new(Uuid::from_bytes([byte; 16]))
    }

    /// The grant the store holds under its own key.
    fn real() -> GrantId {
        id_of(0x11)
    }

    /// The key the damaged row sits under; the grant in its payload is [`real`].
    fn alias() -> GrantId {
        id_of(0x22)
    }

    fn holder() -> DeviceId {
        DeviceId::new(Uuid::from_bytes([0xd1; 16]))
    }

    fn record_of(grant_id: GrantId) -> GrantRecord {
        let session = SessionId::new(Uuid::from_bytes([0xa0; 16]));
        GrantRecord {
            grant: Grant {
                grant_id,
                parent_grant_id: Nullable::null(),
                issuer_device_id: DeviceId::new(Uuid::from_bytes([0xf0; 16])),
                recipient_device_id: holder(),
                authority_revision: AuthorityRevision::new(1),
                environment_selector: EnvironmentSelector::These {
                    environment_ids: [EnvironmentId::new(Uuid::from_bytes([0xe0; 16]))]
                        .into_iter()
                        .collect(),
                },
                session_selector: SessionSelector::These {
                    session_ids: [session].into_iter().collect(),
                },
                actions: [ActionRight::SessionView, ActionRight::TerminalInput]
                    .into_iter()
                    .collect(),
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: false,
                    named_questions: CanonicalSet::from_iter([]),
                    named_approvals: CanonicalSet::from_iter([]),
                },
                expiry: GrantExpiry::Never,
                organisation: Nullable::null(),
            },
            session_id: Some(session),
            issued_at_ms: 1_000,
            activated_at_ms: Some(1_000),
            revoked_at_ms: None,
            revoked_by_parent: None,
        }
    }

    /// A store that holds the real grant under its own key and a copy of its row under another.
    fn store_with_an_alias() -> GrantDirectory {
        let store = GrantDirectory::in_memory().expect("a grant store");
        store
            .issue(&record_of(real()), || Ok(()))
            .expect("the grant is issued");
        store
            .in_transaction(|connection| {
                let copied = connection
                    .execute(
                        "INSERT INTO grants (grant_id, parent_grant_id, recipient_device_id,
                                             session_id, grant, issued_at_ms, activated_at_ms)
                         SELECT ?1, parent_grant_id, recipient_device_id, session_id, grant,
                                issued_at_ms, activated_at_ms
                           FROM grants WHERE grant_id = ?2",
                        params![
                            alias().get().as_bytes().as_slice(),
                            real().get().as_bytes().as_slice()
                        ],
                    )
                    .map_err(ControllerError::registry)?;
                assert_eq!(copied, 1, "the real row is copied under the other key");
                Ok(())
            })
            .expect("the alias row is written");
        store
    }

    /// How many rows of the store are revoked.
    fn revoked_rows(store: &GrantDirectory) -> i64 {
        store
            .in_transaction(|connection| {
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM grants WHERE revoked_at_ms IS NOT NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(ControllerError::registry)
            })
            .expect("the rows are counted")
    }

    /// The key the damaged row sits under, as a refusal names it, and the identifier in its payload.
    fn texts() -> (String, String) {
        (alias().get().to_string(), real().get().to_string())
    }

    #[test]
    fn the_alias_is_refused_as_unreadable_wherever_it_is_read() {
        let store = store_with_an_alias();
        let (under, carried) = texts();
        let refusals = [
            (
                "a read by the key",
                store
                    .record(alias())
                    .expect_err("the row under the other key is not a grant of that key"),
            ),
            (
                "a listing of every grant",
                store.records().expect_err("a listing of every grant"),
            ),
            (
                "a listing of the holder's grants",
                store
                    .records_for_device(holder())
                    .expect_err("a listing of the holder's grants"),
            ),
        ];
        for (read, refused) in refusals {
            let text = refused.to_string();
            assert!(
                text.contains("grants") && text.contains(&under),
                "{read} names the table and the key the row sits under: {text}"
            );
            assert!(
                !text.contains(&carried),
                "{read} does not name the identifier in the payload: {text}"
            );
        }
        let real_row = store
            .record(real())
            .expect("the real row reads")
            .expect("the real grant");
        assert_eq!(real_row.grant.grant_id, real());
    }

    /// The owner's revocation of the grant beside the alias withdraws the grant and marks the alias
    /// revoked; the grant's own invitation is cancelled with it.
    #[test]
    fn a_revocation_of_the_grant_beside_the_alias_withdraws_it_and_marks_the_alias() {
        let store = store_with_an_alias();
        let revocation = store
            .revoke_claimed(real(), Scope::Host, 2_000, || Ok(()), None)
            .expect("a revocation is not refused for a row it cannot read");
        assert_eq!(revocation.revoked, vec![real()]);
        assert_eq!(revocation.marked, 1);
        assert_eq!(revoked_rows(&store), 2, "the grant and the alias");
    }

    /// The owner's revocation of the device that holds the real row withdraws it and marks the alias.
    #[test]
    fn a_revocation_of_the_device_that_holds_the_real_row_withdraws_it_and_marks_the_alias() {
        let store = store_with_an_alias();
        let revocation = store
            .revoke_device(holder(), 2_000, || Ok(()), None)
            .expect("a revocation is not refused for a row it cannot read");
        assert_eq!(revocation.revoked, vec![real()]);
        assert_eq!(revocation.marked, 1);
        assert_eq!(revoked_rows(&store), 2, "the grant and the alias");
    }

    #[test]
    fn a_row_under_a_key_that_is_not_an_identifier_is_refused_as_unreadable() {
        let store = GrantDirectory::in_memory().expect("a grant store");
        store
            .issue(&record_of(real()), || Ok(()))
            .expect("the grant is issued");
        store
            .in_transaction(|connection| {
                let changed = connection
                    .execute(
                        "UPDATE grants SET grant_id = x'0102' WHERE grant_id = ?1",
                        params![real().get().as_bytes().as_slice()],
                    )
                    .map_err(ControllerError::registry)?;
                assert_eq!(changed, 1, "the row is filed under a short key");
                Ok(())
            })
            .expect("the key is changed");
        let refused = store
            .records()
            .expect_err("a row that no identifier keys is not a grant");
        assert!(
            refused.to_string().contains("with a malformed key"),
            "the refusal says the key is malformed: {refused}"
        );
    }
}

/// The grants and shares that the cases of the order counter's boundary and of its sequences write.
#[cfg(test)]
mod fixtures {
    use kr_protocol::grant::{
        EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector,
    };
    use kr_protocol::ids::{
        AuthorityRevision, DeviceId, EnvironmentId, GrantId, InvitationId, SessionId,
    };
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, Uuid};
    use kr_protocol::sharing::{InvitationPreview, SessionRole};

    use super::GrantRecord;

    pub(super) const NOW_MS: u64 = 5_000_000;
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;

    pub(super) fn an_id(byte: u8) -> Uuid {
        Uuid::from_bytes([byte; 16])
    }

    /// The sessions a daemon has reached when it has reached the one every fixture grant names.
    pub(super) fn reached() -> std::collections::BTreeSet<SessionId> {
        [SessionId::new(an_id(0xa0))].into_iter().collect()
    }

    /// A grant of a session: `number` names it, `parent` is the grant it stands under.
    pub(super) fn a_grant(
        number: u8,
        parent: Option<GrantId>,
        actions: &[ActionRight],
    ) -> GrantRecord {
        let session = SessionId::new(an_id(0xa0));
        GrantRecord {
            grant: Grant {
                grant_id: GrantId::new(an_id(number)),
                parent_grant_id: Nullable(parent),
                issuer_device_id: DeviceId::new(an_id(0xf0)),
                recipient_device_id: DeviceId::new(an_id(0x31)),
                authority_revision: AuthorityRevision::new(1),
                environment_selector: EnvironmentSelector::These {
                    environment_ids: [EnvironmentId::new(an_id(0xe0))].into_iter().collect(),
                },
                session_selector: SessionSelector::These {
                    session_ids: [session].into_iter().collect(),
                },
                actions: actions.iter().copied().collect(),
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: false,
                    named_questions: CanonicalSet::from_iter([]),
                    named_approvals: CanonicalSet::from_iter([]),
                },
                expiry: GrantExpiry::Never,
                organisation: Nullable::null(),
            },
            session_id: Some(session),
            issued_at_ms: 1_000,
            activated_at_ms: Some(1_000),
            revoked_at_ms: None,
            revoked_by_parent: None,
        }
    }

    /// A share nobody has redeemed, with the invitation that carries it.
    pub(super) fn a_share(
        parent: GrantId,
        number: u8,
        invitation: u8,
    ) -> (GrantRecord, InvitationPreview) {
        let mut carried = a_grant(number, Some(parent), &[ActionRight::SessionView]);
        carried.activated_at_ms = None;
        let preview = InvitationPreview {
            invitation_id: InvitationId::new(an_id(invitation)),
            session_id: SessionId::new(an_id(0xa0)),
            environment_id: EnvironmentId::new(an_id(0xe0)),
            role: SessionRole::Viewer,
            actions: carried.grant.actions.clone(),
            history: carried.grant.history.clone(),
            expires_at_ms: TimestampMs::new(NOW_MS + DAY_MS),
            live_screen: Nullable::null(),
            named_questions: Vec::new(),
            named_approvals: Vec::new(),
            notices: CanonicalSet::from_iter([]),
            historical_attachment_keys: false,
            single_use: true,
        };
        (carried, preview)
    }

    /// A share nobody has redeemed and that stands under no parent, issued at `issued_at_ms`.
    pub(super) fn a_share_of_no_parent(
        number: u8,
        invitation: u8,
        issued_at_ms: u64,
    ) -> (GrantRecord, InvitationPreview) {
        let (mut share, preview) = a_share(GrantId::new(an_id(0)), number, invitation);
        share.grant.parent_grant_id = Nullable::null();
        share.issued_at_ms = issued_at_ms;
        (share, preview)
    }
}

/// A grant that names sessions is given a start point only when the host holds the worker of each
/// of them at that moment.
#[cfg(test)]
mod a_grant_for_a_session_the_host_has_not_reached {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Arc;

    use kr_protocol::grant::SessionSelector;
    use kr_protocol::ids::{BootEpoch, DeviceId, GrantId, SessionId};
    use kr_protocol::rights::ActionRight;
    use rusqlite::Connection;

    use super::fixtures::{NOW_MS, a_grant, a_share_of_no_parent, an_id};
    use super::{GrantDirectory, GrantRecord};
    use crate::attention::order::StartPoint;
    use crate::boots::BootClock;
    use crate::boots::testing::SetClock;

    fn session(byte: u8) -> SessionId {
        SessionId::new(an_id(byte))
    }

    fn reached(bytes: &[u8]) -> BTreeSet<SessionId> {
        bytes.iter().map(|byte| session(*byte)).collect()
    }

    fn boot_in(clock: &Arc<SetClock>) -> BootClock {
        BootClock::new(Arc::clone(clock) as _, BootEpoch::new(7))
    }

    /// A grant that names `selector`, as the fixture grants do the one session they share.
    fn naming(number: u8, selector: SessionSelector) -> GrantRecord {
        let mut record = a_grant(number, None, &[ActionRight::SessionView]);
        record.session_id = match &selector {
            SessionSelector::These { session_ids } => session_ids.into_iter().next().copied(),
            SessionSelector::Any | SessionSelector::None => None,
        };
        record.grant.session_selector = selector;
        record
    }

    fn these(byte: u8) -> SessionSelector {
        these_of(&[byte])
    }

    /// A selector that names each of `bytes`.
    fn these_of(bytes: &[u8]) -> SessionSelector {
        SessionSelector::These {
            session_ids: bytes.iter().map(|byte| session(*byte)).collect(),
        }
    }

    fn has_a_point(path: &Path, grant: GrantId) -> bool {
        let connection = Connection::open(path).expect("the registry opens");
        StartPoint::stored(&connection, grant.get().as_bytes())
            .expect("the row is read")
            .is_some()
    }

    /// Pairs a device whose grant is `record`: a row of the network's device table, created beside
    /// the grants when it is not there yet.
    fn pair_a_device_with(path: &Path, record: &GrantRecord) {
        let connection = Connection::open(path).expect("the registry opens");
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS network_devices (
                    device_id BLOB PRIMARY KEY NOT NULL, endpoint_id BLOB NOT NULL,
                    device_key_revision INTEGER NOT NULL, authorisation_key BLOB NOT NULL,
                    device_name TEXT NOT NULL, platform TEXT NOT NULL, grant_id BLOB NOT NULL,
                    grant BLOB NOT NULL, paired_at_ms INTEGER NOT NULL, revoked_at_ms INTEGER,
                    expired_at_ms INTEGER)",
            )
            .expect("the device table");
        let grant_id = record.grant.grant_id.get().as_bytes().to_vec();
        let encoded = kr_cbor::to_canonical_vec(&record.grant).expect("the grant encodes");
        connection
            .execute(
                "INSERT INTO network_devices (device_id, endpoint_id, device_key_revision,
                                              authorisation_key, device_name, platform, grant_id,
                                              grant, paired_at_ms)
                 VALUES (?1, X'1111', 1, X'2222', 'a phone', 'ios', ?1, ?2, 14)",
                rusqlite::params![grant_id, encoded],
            )
            .expect("the device is paired");
    }

    /// The pass at a start gives a point to the grants and the paired devices whose sessions are all
    /// reached and to those that name every session or none, and leaves the others without one
    /// until a start that reaches them: a grant or a device that names two sessions needs the
    /// worker of both.
    #[test]
    fn the_pass_at_a_start_gives_a_point_only_to_a_grant_whose_sessions_the_host_has_reached() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        let named = naming(1, these(0xa1));
        let unreached = naming(2, these(0xa2));
        let anywhere = naming(3, SessionSelector::Any);
        let two_named = naming(6, these_of(&[0xa1, 0xa2]));
        let no_session = naming(7, SessionSelector::None);
        for record in [&named, &unreached, &anywhere, &two_named, &no_session] {
            store
                .issue(record, || Ok(()))
                .expect("an active grant that has no point");
        }
        let device_reached = naming(4, these(0xa1));
        let device_unreached = naming(5, these(0xa2));
        let device_two_named = naming(8, these_of(&[0xa1, 0xa2]));
        for record in [&device_reached, &device_unreached, &device_two_named] {
            pair_a_device_with(&path, record);
        }
        let (named, unreached, anywhere, two_named, no_session) = (
            named.grant.grant_id,
            unreached.grant.grant_id,
            anywhere.grant.grant_id,
            two_named.grant.grant_id,
            no_session.grant.grant_id,
        );
        let (device_reached, device_unreached, device_two_named) = (
            device_reached.grant.grant_id,
            device_unreached.grant.grant_id,
            device_two_named.grant.grant_id,
        );

        store
            .start_points_at_start(&boot_in(&clock), NOW_MS, &reached(&[0xa1]))
            .expect("the pass");
        assert!(
            has_a_point(&path, named),
            "a grant whose session is reached is given a point"
        );
        assert!(
            !has_a_point(&path, unreached),
            "a grant whose session is not reached is given none"
        );
        assert!(
            has_a_point(&path, anywhere),
            "a grant that names every session is not held back"
        );
        assert!(
            has_a_point(&path, device_reached),
            "a paired device whose session is reached is given a point"
        );
        assert!(
            !has_a_point(&path, device_unreached),
            "a paired device whose session is not reached is given none"
        );
        assert!(
            !has_a_point(&path, two_named),
            "a grant that names two sessions, only one of them reached, is given none"
        );
        assert!(
            !has_a_point(&path, device_two_named),
            "a paired device that names two sessions, only one of them reached, is given none"
        );
        assert!(
            has_a_point(&path, no_session),
            "a grant that names no session is not held back"
        );

        clock.set(95_000);
        store
            .start_points_at_start(&boot_in(&clock), NOW_MS + 1, &reached(&[0xa1, 0xa2]))
            .expect("the pass at a later start");
        assert!(
            has_a_point(&path, unreached),
            "the grant is given its point at a start that finds its worker"
        );
        assert!(
            has_a_point(&path, device_unreached),
            "the paired device is given its point at a start that finds its worker"
        );
        assert!(
            has_a_point(&path, two_named),
            "the grant that names two sessions is given its point once both are reached"
        );
        assert!(
            has_a_point(&path, device_two_named),
            "the paired device that names two sessions is given its point once both are reached"
        );
        assert!(
            store
                .record(unreached)
                .expect("readable")
                .expect("present")
                .is_active(),
            "and it was active all along"
        );
    }

    /// A share whose first point is taken at its redemption gets none while its session is not
    /// reached, and stays active; once the session is reached, a redemption takes the point.
    #[test]
    fn a_redemption_gives_a_point_only_to_a_grant_whose_sessions_the_host_has_reached() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        // Issued in a boot whose counter has not answered, so the issue took no point.
        let unanswered = SetClock::at(0);
        let later = SetClock::at(90_000);
        let mut shares = Vec::new();
        for (number, invitation, session_byte) in [(2, 0x91, 0xa1), (3, 0x92, 0xa2)] {
            let (mut share, preview) = a_share_of_no_parent(number, invitation, 1_000);
            share.grant.session_selector = these(session_byte);
            store
                .issue_shared(
                    &share,
                    &preview,
                    DeviceId::new(an_id(0xf0)),
                    NOW_MS,
                    &boot_in(&unanswered),
                    None,
                    || Ok(()),
                )
                .expect("the share is issued");
            assert!(
                !has_a_point(&path, share.grant.grant_id),
                "the issue took no point"
            );
            shares.push((share, preview));
        }

        for (share, preview) in &shares {
            store
                .redeem(
                    preview.invitation_id,
                    share.grant.recipient_device_id,
                    NOW_MS,
                    &boot_in(&later),
                    &reached(&[0xa1]),
                    || Ok(()),
                    None,
                )
                .expect("the share is redeemed");
            assert!(
                store
                    .record(share.grant.grant_id)
                    .expect("readable")
                    .expect("present")
                    .is_active(),
                "the grant is active either way"
            );
        }
        assert!(
            has_a_point(&path, shares[0].0.grant.grant_id),
            "a share whose session is reached is pointed at its redemption"
        );
        assert!(
            !has_a_point(&path, shares[1].0.grant.grant_id),
            "a share whose session is not reached is not"
        );
    }

    /// The replacement a transfer writes is given a point only when the sessions it names are
    /// reached, and the transfer goes through either way.
    #[test]
    fn a_transfer_gives_its_replacement_a_point_only_when_the_host_has_reached_its_sessions() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        let mut sources = Vec::new();
        for number in [1, 4] {
            let root = a_grant(number, None, &[ActionRight::SessionView]);
            store.issue(&root, || Ok(())).expect("the source");
            sources.push(root.grant.grant_id);
        }
        for (source, number, session_byte, reached_now) in
            [(sources[0], 2, 0xa1, true), (sources[1], 3, 0xa2, false)]
        {
            let replacement = naming(number, these(session_byte));
            store
                .transfer(
                    source,
                    &replacement,
                    NOW_MS,
                    &boot_in(&clock),
                    &reached(&[0xa1]),
                    |_| Ok(()),
                    None,
                )
                .expect("the control is transferred");
            assert_eq!(
                has_a_point(&path, replacement.grant.grant_id),
                reached_now,
                "the replacement of a grant for session {session_byte:#x}"
            );
            assert!(
                store
                    .record(replacement.grant.grant_id)
                    .expect("readable")
                    .expect("present")
                    .is_active(),
                "the replacement is active either way"
            );
        }
    }

    /// A decision that is allowed a point writes it, as a pairing's commit does. One that is not
    /// still takes the reading, so the boot's record is kept, and writes no row.
    #[test]
    fn a_decision_that_is_not_allowed_a_point_reads_the_counter_and_writes_no_row() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        for (grant, allowed) in [([1_u8; 16], true), ([2_u8; 16], false)] {
            let observed = store
                .in_transaction(|connection| {
                    StartPoint::take(NOW_MS, connection, &boot_in(&clock), &grant, allowed)
                })
                .expect("the decision");
            assert_eq!(observed.reading, 90_000, "the counter was read");
            let connection = Connection::open(&path).expect("the registry opens");
            assert_eq!(
                StartPoint::stored(&connection, &grant)
                    .expect("the row is read")
                    .is_some(),
                allowed,
                "a point is written only for a decision that is allowed one"
            );
        }
        assert_eq!(clock.reads(), 2, "one reading for each decision");
    }
}

/// The boundary of a reading of the order counter: a writer that has to wait for the file's write
/// lock reads the counter after it holds it, never before.
#[cfg(test)]
mod the_boundary_of_a_reading {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kr_protocol::ids::BootEpoch;

    use kr_protocol::ids::{DeviceId, GrantId};
    use kr_protocol::rights::ActionRight;

    use rusqlite::Connection;

    use super::GrantDirectory;
    use super::fixtures::{NOW_MS, a_grant, a_share, a_share_of_no_parent, an_id, reached};
    use crate::attention::order::StartPoint;
    use crate::boots::BootClock;
    use crate::boots::testing::{SetClock, a_site_reads_after_the_lock};

    static REGULAR_PASS_WAITS: AtomicU64 = AtomicU64::new(0);
    static NEXT_START_PASS_WAITS: AtomicU64 = AtomicU64::new(0);

    fn count_the_regular_pass_wait(_attempts: i32) -> bool {
        REGULAR_PASS_WAITS.fetch_add(1, Ordering::SeqCst);
        std::thread::yield_now();
        true
    }

    fn count_the_next_start_pass_wait(_attempts: i32) -> bool {
        NEXT_START_PASS_WAITS.fetch_add(1, Ordering::SeqCst);
        std::thread::yield_now();
        true
    }

    /// A busy handler for one case: it counts how often the site waits for the lock, which is how
    /// the case knows the site is waiting and not still on its way to the lock.
    macro_rules! waits {
        ($waits:ident, $count:ident) => {
            static $waits: AtomicU64 = AtomicU64::new(0);

            fn $count(_attempts: i32) -> bool {
                $waits.fetch_add(1, Ordering::SeqCst);
                std::thread::yield_now();
                true
            }
        };
    }

    waits!(ISSUE_WAITS, count_the_issue_wait);
    waits!(SPAN_ISSUE_WAITS, count_the_span_issue_wait);
    waits!(REDEMPTION_WAITS, count_the_redemption_wait);
    waits!(TRANSFER_WAITS, count_the_transfer_wait);

    /// A store with a root grant in it, whose writes wait for the lock another writer holds and
    /// count their waits through `count`.
    fn a_store_with_a_root(
        path: &std::path::Path,
        count: fn(i32) -> bool,
    ) -> (GrantDirectory, GrantId) {
        let store = GrantDirectory::open(path).expect("the store");
        let root = a_grant(
            1,
            None,
            &[ActionRight::SessionView, ActionRight::TerminalInput],
        );
        store.issue(&root, || Ok(())).expect("the root");
        store
            .connection
            .lock()
            .expect("the connection")
            .busy_handler(Some(count))
            .expect("the handler");
        (store, root.grant.grant_id)
    }

    /// An earlier boot of the same host: what a share was issued in, before the case's boot.
    fn an_earlier_boot() -> BootClock {
        BootClock::new(SetClock::at(10) as _, BootEpoch::new(6))
    }

    /// The regular pass reads the counter after its transaction holds the write lock.
    #[test]
    fn the_regular_pass_reads_the_counter_after_it_holds_the_write_lock() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        store
            .connection
            .lock()
            .expect("the connection")
            .busy_handler(Some(count_the_regular_pass_wait))
            .expect("the handler");
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &REGULAR_PASS_WAITS, &clock, 7, || {
            store.observe_boot(&boot).expect("the pass");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            delayed.spoiled, 0,
            "a healthy boot was spoiled by an older reading"
        );
        assert!(delayed.high >= 101, "{delayed:?}");
    }

    /// The pass at a start reads the counter after it has taken the write lock, not before it.
    #[test]
    fn the_pass_at_a_start_reads_the_counter_after_it_holds_the_write_lock() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        store
            .connection
            .lock()
            .expect("the connection")
            .busy_handler(Some(count_the_next_start_pass_wait))
            .expect("the handler");
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &NEXT_START_PASS_WAITS, &clock, 7, || {
            store
                .start_points_at_start(&boot, 1, &reached())
                .expect("the pass");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            delayed.spoiled, 0,
            "a healthy boot was spoiled by an older reading"
        );
        assert!(delayed.high >= 101, "{delayed:?}");
    }

    /// A share's issue reads the counter after its transaction holds the write lock.
    #[test]
    fn the_issue_of_a_share_reads_the_counter_after_it_holds_the_write_lock() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let (store, root) = a_store_with_a_root(&path, count_the_issue_wait);
        let (share, preview) = a_share(root, 2, 0x91);
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &ISSUE_WAITS, &clock, 7, || {
            store
                .issue_shared(
                    &share,
                    &preview,
                    DeviceId::new(an_id(0xf0)),
                    NOW_MS,
                    &boot,
                    None,
                    || Ok(()),
                )
                .expect("the share is issued");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            delayed.spoiled, 0,
            "a healthy boot was spoiled by an older reading"
        );
        assert!(delayed.high >= 101, "{delayed:?}");
    }

    /// A share with a span reads the counter once, after its transaction holds the write lock, and
    /// stores that reading less the span. The reach takes no reading of its own.
    #[test]
    fn the_reach_of_a_share_is_the_one_reading_taken_after_the_write_lock_less_the_span() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let (store, _root) = a_store_with_a_root(&path, count_the_span_issue_wait);
        let (share, preview) = a_share_of_no_parent(2, 0x91, 1_000);
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &SPAN_ISSUE_WAITS, &clock, 7, || {
            store
                .issue_shared(
                    &share,
                    &preview,
                    DeviceId::new(an_id(0xf0)),
                    NOW_MS,
                    &boot,
                    Some(50),
                    || Ok(()),
                )
                .expect("the share is issued");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            clock.reads(),
            1,
            "the issue and its reach read the counter once in all"
        );
        let connection = Connection::open(&path).expect("the registry opens");
        let point = StartPoint::stored(&connection, share.grant.grant_id.get().as_bytes())
            .expect("the row is read")
            .expect("the share has a point");
        assert_eq!(
            point.boot_ms,
            101 - 50,
            "the reading taken after the lock, less the span"
        );
    }

    /// A redemption reads the counter after it has taken the write lock, not before it.
    #[test]
    fn the_redemption_of_a_share_reads_the_counter_after_it_holds_the_write_lock() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let (store, root) = a_store_with_a_root(&path, count_the_redemption_wait);
        let (share, preview) = a_share(root, 2, 0x91);
        store
            .issue_shared(
                &share,
                &preview,
                DeviceId::new(an_id(0xf0)),
                NOW_MS,
                &an_earlier_boot(),
                None,
                || Ok(()),
            )
            .expect("the share is issued in an earlier boot");
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &REDEMPTION_WAITS, &clock, 7, || {
            store
                .redeem(
                    preview.invitation_id,
                    share.grant.recipient_device_id,
                    NOW_MS,
                    &boot,
                    &reached(),
                    || Ok(()),
                    None,
                )
                .expect("the share is redeemed");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            delayed.spoiled, 0,
            "a healthy boot was spoiled by an older reading"
        );
        assert!(delayed.high >= 101, "{delayed:?}");
    }

    /// A transfer of control reads the counter after it has taken the write lock, not before it.
    #[test]
    fn a_transfer_reads_the_counter_after_it_holds_the_write_lock() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let (store, root) = a_store_with_a_root(&path, count_the_transfer_wait);
        let replacement = a_grant(9, None, &[ActionRight::SessionView]);
        let clock = SetClock::at(0);
        let boot = BootClock::new(Arc::clone(&clock) as _, BootEpoch::new(7));
        let delayed = a_site_reads_after_the_lock(&path, &TRANSFER_WAITS, &clock, 7, || {
            store
                .transfer(
                    root,
                    &replacement,
                    NOW_MS,
                    &boot,
                    &reached(),
                    |_| Ok(()),
                    None,
                )
                .expect("the control is transferred");
        });
        assert!(
            !delayed.went_by_the_lock,
            "the site went by a write lock that another writer held"
        );
        assert!(!delayed.site_failed, "the site failed");
        assert_eq!(
            delayed.reads_while_held, 0,
            "the counter was read while another writer held the lock"
        );
        assert_eq!(
            delayed.spoiled, 0,
            "a healthy boot was spoiled by an older reading"
        );
        assert!(delayed.high >= 101, "{delayed:?}");
    }
}

/// The reach of a share: the start point a share stores when its issuer asked for earlier text.
#[cfg(test)]
mod the_reach_of_a_share {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use kr_protocol::ids::{BootEpoch, DeviceId, GrantId};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{Nullable, TimestampMs};
    use kr_protocol::sharing::InvitationPreview;
    use rusqlite::{Connection, params};

    use super::fixtures::{NOW_MS, a_grant, a_share, a_share_of_no_parent, an_id, reached};
    use super::{GrantDirectory, GrantRecord};
    use crate::attention::order::{BootOrder, BootState, Stamp, StartPoint, Withheld, admit};
    use crate::boots::testing::SetClock;
    use crate::boots::{BootClock, Boots};
    use crate::error::ControllerError;

    fn issuer() -> DeviceId {
        DeviceId::new(an_id(0xf0))
    }

    fn boot_in(clock: &Arc<SetClock>, epoch: u64) -> BootClock {
        BootClock::new(Arc::clone(clock) as _, BootEpoch::new(epoch))
    }

    /// The start point a grant has, read from the file.
    fn stored(path: &Path, grant: GrantId) -> Option<StartPoint> {
        let connection = Connection::open(path).expect("the registry opens");
        StartPoint::stored(&connection, grant.get().as_bytes()).expect("the row is read")
    }

    /// The registry's record of boots, as the order rule reads it.
    struct Recorded<'a>(&'a Connection);

    impl BootOrder for Recorded<'_> {
        fn state(&self, epoch: BootEpoch) -> BootState {
            Boots::state(self.0, epoch).expect("the record is read")
        }
    }

    fn stamp(epoch: u64, boot_ms: u64) -> Stamp {
        Stamp {
            boot_epoch: BootEpoch::new(epoch),
            boot_ms,
        }
    }

    fn the_root() -> GrantRecord {
        a_grant(
            1,
            None,
            &[ActionRight::SessionView, ActionRight::TerminalInput],
        )
    }

    /// Asserts that a share that was refused, or whose write failed, left nothing behind.
    fn nothing_was_written(
        store: &GrantDirectory,
        path: &Path,
        share: &GrantRecord,
        preview: &InvitationPreview,
        step: &str,
    ) {
        assert!(
            store
                .record(share.grant.grant_id)
                .expect("readable")
                .is_none(),
            "{step}: a grant was left"
        );
        assert!(
            store
                .invitation(preview.invitation_id)
                .expect("readable")
                .is_none(),
            "{step}: an invitation was left"
        );
        assert!(
            stored(path, share.grant.grant_id).is_none(),
            "{step}: a point row was left"
        );
    }

    /// A share with a span stores the reading the host took at the issue less the span, and a
    /// share without a span stores the reading.
    #[test]
    fn a_share_with_a_span_stores_the_reading_less_the_span_and_one_without_stores_the_reading() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        let (with_span, preview) = a_share_of_no_parent(2, 0x91, 1_000);
        store
            .issue_shared(
                &with_span,
                &preview,
                issuer(),
                NOW_MS,
                &boot_in(&clock, 7),
                Some(30_000),
                || Ok(()),
            )
            .expect("a share with a span");
        assert_eq!(
            stored(&path, with_span.grant.grant_id).map(|point| point.boot_ms),
            Some(60_000),
            "the reading less the span"
        );
        let (without, preview) = a_share_of_no_parent(3, 0x92, 1_000);
        store
            .issue_shared(
                &without,
                &preview,
                issuer(),
                NOW_MS,
                &boot_in(&clock, 7),
                None,
                || Ok(()),
            )
            .expect("a share without a span");
        assert_eq!(
            stored(&path, without.grant.grant_id).map(|point| point.boot_ms),
            Some(90_000),
            "the reading"
        );
        assert_eq!(clock.reads(), 2, "one reading for each share");
    }

    /// A refusal, a fault in the invitation's write and a fault in the point's own write each
    /// leave no grant, no invitation and no point row. A refusal and a fault before the point read
    /// no counter, so the reading comes after every check that can refuse, and the point's fault
    /// is after the one reading.
    #[test]
    fn a_share_that_is_refused_or_cannot_be_written_leaves_nothing_and_reads_no_counter_before_its_checks()
     {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        let boot = boot_in(&clock, 7);
        let (share, preview) = a_share_of_no_parent(2, 0x91, 1_000);
        let issue = |still_admitted: Option<ControllerError>| {
            store.issue_shared(
                &share,
                &preview,
                issuer(),
                NOW_MS,
                &boot,
                Some(30_000),
                || still_admitted.map_or(Ok(()), Err),
            )
        };
        let refused = issue(Some(ControllerError::PermissionDenied {
            detail: "refused".to_owned(),
        }));
        assert!(refused.is_err(), "the check refuses");
        nothing_was_written(&store, &path, &share, &preview, "a refusal");
        assert_eq!(clock.reads(), 0, "a refused share reads no counter");

        let connection = Connection::open(&path).expect("the registry opens");
        connection
            .execute_batch(
                "CREATE TRIGGER a_fault BEFORE INSERT ON session_invitations
                 BEGIN SELECT RAISE(ABORT, 'a fault at the invitation'); END;",
            )
            .expect("the fault is set");
        assert!(issue(None).is_err(), "the invitation's write fails");
        nothing_was_written(&store, &path, &share, &preview, "a fault at the invitation");
        assert_eq!(clock.reads(), 0, "no counter is read before the invitation");
        connection
            .execute_batch("DROP TRIGGER a_fault")
            .expect("the fault is gone");

        connection
            .execute_batch(
                "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
                 BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
            )
            .expect("the fault is set");
        assert!(issue(None).is_err(), "the point's write fails");
        nothing_was_written(&store, &path, &share, &preview, "a fault at the point");
        assert_eq!(
            clock.reads(),
            1,
            "the one reading is taken before the fault"
        );
        connection
            .execute_batch("DROP TRIGGER a_fault")
            .expect("the fault is gone");

        issue(None).expect("the control: the share issues once no fault is set");
        assert_eq!(
            stored(&path, share.grant.grant_id).map(|point| point.boot_ms),
            Some(60_000)
        );
    }

    /// The wall of the decision does not enter the stored reading: three shares of one span, one
    /// counter and three different walls store one reading.
    #[test]
    fn the_stored_reading_does_not_depend_on_the_wall_of_the_decision() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(90_000);
        let mut readings = Vec::new();
        for (number, wall) in [(2_u8, 166_000_u64), (3, 100_000), (4, 0)] {
            let (share, preview) = a_share_of_no_parent(number, 0x90 + number, wall);
            store
                .issue_shared(
                    &share,
                    &preview,
                    issuer(),
                    NOW_MS,
                    &boot_in(&clock, 7),
                    Some(30_000),
                    || Ok(()),
                )
                .expect("a share");
            let point = stored(&path, share.grant.grant_id).expect("a point");
            assert_eq!(point.wall_ms, wall, "the point holds the decision's wall");
            readings.push(point.boot_ms);
        }
        assert_eq!(
            readings, [60_000; 3],
            "the counter less the span, whatever the wall"
        );
    }

    /// The state of the grant a share delegates from, for a case of the rule that bounds a reach.
    struct Parent {
        /// The parent's own history cursor; none is the moment it was activated, 1,000.
        bound: Option<u64>,
        /// The point the parent holds.
        point: Option<StartPoint>,
        /// A boot the record holds before the case's own.
        earlier_boot: Option<u64>,
    }

    struct Delegated {
        _directory: tempfile::TempDir,
        path: PathBuf,
        parent: GrantId,
        child: GrantId,
        /// How many times the issue read the order counter.
        reads: u64,
    }

    /// Issues a share under a root grant in the state `parent` describes, in the boot 7 at a
    /// reading of 9,000, with a span of `span_ms`.
    fn issued_under(parent: &Parent, span_ms: u64) -> Delegated {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let mut root = the_root();
        root.grant.history.lower_bound_ms = parent.bound.map_or_else(Nullable::null, |bound| {
            Nullable::some(TimestampMs::new(bound))
        });
        store.issue(&root, || Ok(())).expect("the root");
        let connection = Connection::open(&path).expect("the registry opens");
        if let Some(epoch) = parent.earlier_boot {
            connection
                .execute(
                    "INSERT INTO boots (boot_epoch, high_ms, spoiled) VALUES (?1, 5000, 0)",
                    params![epoch.to_be_bytes().as_slice()],
                )
                .expect("the earlier boot");
        }
        if let Some(point) = parent.point {
            point
                .write(&connection, root.grant.grant_id.get().as_bytes())
                .expect("the parent's point");
        }
        let clock = SetClock::at(9_000);
        let (share, preview) = a_share(root.grant.grant_id, 2, 0x91);
        store
            .issue_shared(
                &share,
                &preview,
                issuer(),
                NOW_MS,
                &boot_in(&clock, 7),
                Some(span_ms),
                || Ok(()),
            )
            .expect("the share");
        let reads = clock.reads();
        Delegated {
            _directory: directory,
            path,
            parent: root.grant.grant_id,
            child: share.grant.grant_id,
            reads,
        }
    }

    /// A share under a parent reaches back as far as the parent's own rule serves it, and no
    /// further: the floor is the parent's reading in the same boot, and a parent that is not served
    /// the reading of the issue, or is in another boot, gives no reach. The reading at the issue is
    /// 9,000, and the span of 8,000 takes it to 1,000 except in the last row, whose span of 1,000
    /// takes it to 8,000, above the parent's point. The counter is read once in every row.
    #[test]
    fn a_delegated_share_reaches_back_only_as_far_as_its_parent_is_served() {
        let same = |boot_ms: u64, wall_ms: u64| StartPoint {
            wall_ms,
            boot_epoch: BootEpoch::new(7),
            boot_ms,
        };
        let parent =
            |bound: Option<u64>, point: Option<StartPoint>, earlier_boot: Option<u64>| Parent {
                bound,
                point,
                earlier_boot,
            };
        // The row of the design, the parent, the span, the reading the child stores, and whether
        // the child got a reach.
        let rows = [
            (
                "row 1: the same boot, a point at 5,000",
                parent(None, Some(same(5_000, 2_000)), None),
                8_000,
                5_000,
                true,
            ),
            (
                "row 2: the same boot, a reach of its own at 3,000",
                parent(None, Some(same(3_000, 2_000)), None),
                8_000,
                3_000,
                true,
            ),
            (
                "row 3: the same boot, a point at 8,500",
                parent(None, Some(same(8_500, 2_000)), None),
                8_000,
                8_500,
                true,
            ),
            (
                "row 4: a tie with the reading of the issue",
                parent(None, Some(same(9_000, 2_000)), None),
                8_000,
                9_000,
                false,
            ),
            (
                "row 5: an earlier known boot, its reading above the span's",
                parent(
                    None,
                    Some(StartPoint {
                        wall_ms: 2_000,
                        boot_epoch: BootEpoch::new(6),
                        boot_ms: 5_000,
                    }),
                    Some(6),
                ),
                8_000,
                9_000,
                false,
            ),
            (
                "row 6, as the first part has it: a cursor of 0 is probed like any other",
                parent(Some(0), Some(same(5_000, 2_000)), None),
                8_000,
                5_000,
                true,
            ),
            (
                "row 7: a parent with no point",
                parent(None, None, None),
                8_000,
                9_000,
                false,
            ),
            (
                "row 7: a parent whose boot the record does not hold",
                parent(
                    None,
                    Some(StartPoint {
                        wall_ms: 2_000,
                        boot_epoch: BootEpoch::new(5),
                        boot_ms: 5_000,
                    }),
                    None,
                ),
                8_000,
                9_000,
                false,
            ),
            (
                "row 8: a bound later than the parent's point's wall, in the parent's boot at 5,000",
                parent(Some(2_000), Some(same(5_000, 1_500)), None),
                8_000,
                9_000,
                false,
            ),
            (
                "row 9: a parent's point at 5,000 below the span's start at 8,000",
                parent(None, Some(same(5_000, 2_000)), None),
                1_000,
                8_000,
                true,
            ),
        ];
        for (name, state, span_ms, stores, reached) in rows {
            let bound = state.bound.unwrap_or(1_000);
            let delegated = issued_under(&state, span_ms);
            assert_eq!(
                delegated.reads, 1,
                "{name}: the issue reads the order counter once"
            );
            assert_eq!(
                stored(&delegated.path, delegated.child).map(|point| point.boot_ms),
                Some(stores),
                "{name}"
            );
            if !reached {
                continue;
            }
            // Whatever the child is served, its parent is served.
            let connection = Connection::open(&delegated.path).expect("the registry opens");
            let boots = Recorded(&connection);
            let child = stored(&delegated.path, delegated.child).expect("the child's point");
            let held = stored(&delegated.path, delegated.parent).expect("the parent's point");
            for ms in 0..=9_000 {
                let stamped = stamp(7, ms);
                if admit(1_000, Some(&child), Some(&stamped), &boots).is_ok() {
                    assert_eq!(
                        admit(bound, Some(&held), Some(&stamped), &boots),
                        Ok(()),
                        "{name}: the child is served {ms} and its parent is not"
                    );
                }
            }
        }
    }

    /// A boot that repeats an earlier identity above its recorded high is not found, and a span
    /// share issued in it stores the reading less the span. A text of the later boot inside the
    /// span is served and one beyond it is withheld. A text of the earlier boot's tail, which the
    /// store cannot tell from the later boot's, is served when it is above the stored reading: the
    /// reason a share for a session whose worker the host has not reached is to be refused by a
    /// rule that comes with a later change. At this head nothing refuses it.
    #[test]
    fn a_span_share_in_a_boot_that_repeats_an_identity_stores_the_reading_less_the_span() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let e = 7;
        // Boot A: the epoch E, a recorded high of 60,000.
        let clock = SetClock::at(60_000);
        store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("A's start");
        // The machine restarts and the identity repeats: B's first sample is 70,000, not below
        // the high, so nothing is spoiled.
        clock.set(70_000);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("B's start");
        assert_eq!(observed.state, BootState::Known(1));
        assert!(observed.newly_spoiled.is_none(), "nothing is found");
        // A share with a span of 30,000, issued at 120,000.
        clock.set(120_000);
        let (share, preview) = a_share_of_no_parent(2, 0x91, 1_000);
        store
            .issue_shared(
                &share,
                &preview,
                issuer(),
                NOW_MS,
                &boot_in(&clock, e),
                Some(30_000),
                || Ok(()),
            )
            .expect("the share");
        let point = stored(&path, share.grant.grant_id).expect("a point");
        assert_eq!(point.boot_ms, 90_000, "the reading less the span");
        let connection = Connection::open(&path).expect("the registry opens");
        let boots = Recorded(&connection);
        let served = |ms: u64| admit(0, Some(&point), Some(&stamp(e, ms)), &boots);
        assert_eq!(served(95_000), Ok(()), "a text of the later boot, inside");
        assert_eq!(
            served(80_000),
            Err(Withheld::BeforeHistoryBound),
            "a text of the later boot, beyond the span"
        );
        assert_eq!(
            served(100_000),
            Ok(()),
            "the earlier boot's tail text is served by the store alone"
        );
        assert_eq!(
            served(75_000),
            Err(Withheld::BeforeHistoryBound),
            "and one below the stored reading is not"
        );
    }

    /// A spoiled boot takes the points of its epoch away, and the start after it in a boot the host
    /// can tell apart gives a parent and the child it delegated to one true reading. The child
    /// keeps no reach, and the texts made between the child's lowered reading and the new point
    /// stay withheld.
    #[test]
    fn a_spoiled_boot_re_points_a_parent_and_its_child_with_one_true_reading_and_no_reach() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let root = the_root();
        store.issue(&root, || Ok(())).expect("the root");
        let (e, e_c) = (7, 9);
        let clock = SetClock::at(1_000);
        // A: the boot E at 1,000 gives the root its point; a share issued at 1,800 under it asks
        // for a reach, and is redeemed in the same boot.
        store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("A's start");
        clock.set(1_800);
        let (share, preview) = a_share(root.grant.grant_id, 2, 0x91);
        store
            .issue_shared(
                &share,
                &preview,
                issuer(),
                NOW_MS,
                &boot_in(&clock, e),
                Some(1_700),
                || Ok(()),
            )
            .expect("a share with a span");
        store
            .redeem(
                preview.invitation_id,
                share.grant.recipient_device_id,
                NOW_MS,
                &boot_in(&clock, e),
                &reached(),
                || Ok(()),
                None,
            )
            .expect("redeemed in A");
        let parent_before = stored(&path, root.grant.grant_id).expect("the root's point");
        let child_before = stored(&path, share.grant.grant_id).expect("the child's point");
        assert_eq!(parent_before.boot_epoch, BootEpoch::new(e));
        assert_eq!(child_before.boot_epoch, BootEpoch::new(e));
        assert_eq!(
            child_before.boot_ms, 1_000,
            "the child's reading is the issue's 1,800 lowered to its parent's point"
        );
        assert!(
            child_before.boot_ms >= parent_before.boot_ms,
            "a child's reach is not below its parent's point"
        );

        // C1: the boot E_c at 3,000, recorded after E.
        clock.set(3_000);
        store
            .start_points_at_start(&boot_in(&clock, e_c), NOW_MS, &reached())
            .expect("C1's start");
        // B: E again at 1,900, above E's high of 1,800, so only the ordinal test finds it.
        clock.set(1_900);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("B's start");
        assert_eq!(observed.state, BootState::Spoiled, "B repeats E");
        // C2: E_c again at 3,500, a reading above C1's high.
        clock.set(3_500);
        store
            .start_points_at_start(&boot_in(&clock, e_c), NOW_MS + 5, &reached())
            .expect("C2's start");
        for (who, grant) in [
            ("the root", root.grant.grant_id),
            ("the child", share.grant.grant_id),
        ] {
            let point = stored(&path, grant).expect("C2's pass gives the grant a point");
            assert_eq!(
                point.boot_epoch,
                BootEpoch::new(e_c),
                "{who}: in the known boot"
            );
            assert_eq!(point.boot_ms, 3_500, "{who}: at C2's true reading");
        }
        let connection = Connection::open(&path).expect("the registry opens");
        let boots = Recorded(&connection);
        let child = stored(&path, share.grant.grant_id).expect("the child's point");
        assert_eq!(
            admit(0, Some(&child), Some(&stamp(e_c, 3_600)), &boots),
            Ok(())
        );
        for (what, stamped) in [
            ("a tie", stamp(e_c, 3_500)),
            (
                "a text of C1 made between its start and C2's point",
                stamp(e_c, 3_200),
            ),
            (
                "a text of the spoiled boot above the child's lowered reading",
                stamp(e, 1_500),
            ),
            (
                "a text of the spoiled boot, however late it reads",
                stamp(e, 9_000),
            ),
        ] {
            assert!(
                admit(0, Some(&child), Some(&stamped), &boots).is_err(),
                "{what} is withheld"
            );
        }
    }
}

/// The sequences of boots, run through the grant store's own passes and read
/// with the pure order rule.
#[cfg(test)]
mod a_boot_the_host_can_no_longer_tell_apart {
    use std::sync::Arc;

    use kr_protocol::ids::{BootEpoch, DeviceId};
    use kr_protocol::rights::ActionRight;
    use rusqlite::Connection;

    use super::fixtures::{NOW_MS, a_grant, a_share, an_id, reached};
    use super::{GrantDirectory, GrantId};
    use crate::attention::order::{BootOrder, BootState, Stamp, StartPoint, Withheld, admit};
    use crate::boots::testing::SetClock;
    use crate::boots::{BootClock, Boots, SpoilTest};

    /// The registry's record of boots, as the order rule reads it.
    struct Recorded<'a>(&'a Connection);

    impl BootOrder for Recorded<'_> {
        fn state(&self, epoch: BootEpoch) -> BootState {
            Boots::state(self.0, epoch).expect("the record is read")
        }
    }

    fn boot_in(clock: &Arc<SetClock>, epoch: u64) -> BootClock {
        BootClock::new(Arc::clone(clock) as _, BootEpoch::new(epoch))
    }

    /// The start point a grant has, read from the file.
    fn point_of(path: &std::path::Path, grant: GrantId) -> Option<StartPoint> {
        Connection::open(path)
            .expect("the registry opens")
            .query_row(
                "SELECT wall_ms, boot_epoch, boot_ms FROM grant_starts WHERE grant_id = ?1",
                rusqlite::params![grant.get().as_bytes().as_slice()],
                |row| {
                    let epoch: Vec<u8> = row.get(1)?;
                    Ok(StartPoint {
                        wall_ms: row.get::<_, i64>(0)?.try_into().unwrap_or_default(),
                        boot_epoch: BootEpoch::new(u64::from_be_bytes(
                            epoch.try_into().unwrap_or_default(),
                        )),
                        boot_ms: row.get::<_, i64>(2)?.try_into().unwrap_or_default(),
                    })
                },
            )
            .ok()
    }

    /// A, C1, B, C2. A starts in the boot E. C1 starts in another boot, E_c, which takes
    /// the next ordinal. B repeats E: it is not the latest boot recorded, so the ordinal test
    /// spoils E, and a grant written in B gets no point. C2 repeats E_c at a reading at or above
    /// C1's high: E_c stays known, and C2's pass replaces the points of E and gives B's grant one.
    /// The new points admit what any point of C2 admits, and no more.
    #[test]
    fn a_boot_that_repeats_an_earlier_one_is_spoiled_and_the_start_after_it_in_a_known_boot_repoints_its_grants()
     {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let root = a_grant(
            1,
            None,
            &[ActionRight::SessionView, ActionRight::TerminalInput],
        );
        store.issue(&root, || Ok(())).expect("the root");
        let issuer = DeviceId::new(an_id(0xf0));
        let (e, e_c) = (7, 9);
        let clock = SetClock::at(1_000);

        // A: the boot E at 1,000. Its start gives the root a point, and a share issued in it has one.
        store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("A's start");
        let (share_a, preview_a) = a_share(root.grant.grant_id, 2, 0x91);
        store
            .issue_shared(
                &share_a,
                &preview_a,
                issuer,
                NOW_MS,
                &boot_in(&clock, e),
                None,
                || Ok(()),
            )
            .expect("a share issued in A");
        store
            .redeem(
                preview_a.invitation_id,
                share_a.grant.recipient_device_id,
                NOW_MS,
                &boot_in(&clock, e),
                &reached(),
                || Ok(()),
                None,
            )
            .expect("and redeemed in A");

        // C1: the boot E_c at 2,000, recorded after E.
        clock.set(2_000);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e_c), NOW_MS, &reached())
            .expect("C1's start");
        assert_eq!(observed.state, BootState::Known(2), "E_c follows E");
        assert_eq!(
            point_of(&path, share_a.grant.grant_id).map(|point| point.boot_epoch),
            Some(BootEpoch::new(e)),
            "the points of E stand while E is known"
        );

        // B: E again, at a reading above its high, so only the ordinal test can find it.
        clock.set(1_500);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("B's start");
        assert_eq!(
            observed.state,
            BootState::Spoiled,
            "B repeats a boot that is not the latest"
        );
        assert_eq!(
            observed.newly_spoiled.map(|spoil| spoil.test),
            Some(SpoilTest::NotHighestOrdinal),
            "the ordinal test found it, and not the reading"
        );
        let (share_b, preview_b) = a_share(root.grant.grant_id, 3, 0x92);
        store
            .issue_shared(
                &share_b,
                &preview_b,
                issuer,
                NOW_MS,
                &boot_in(&clock, e),
                None,
                || Ok(()),
            )
            .expect("a share issued in B commits");
        store
            .redeem(
                preview_b.invitation_id,
                share_b.grant.recipient_device_id,
                NOW_MS,
                &boot_in(&clock, e),
                &reached(),
                || Ok(()),
                None,
            )
            .expect("and so does its redemption");
        assert!(
            point_of(&path, share_b.grant.grant_id).is_none(),
            "a grant written in a spoiled boot has no point"
        );

        // C2: E_c again, at a reading at or above C1's high.
        clock.set(2_500);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e_c), NOW_MS + 5, &reached())
            .expect("C2's start");
        assert_eq!(observed.state, BootState::Known(2), "E_c stays known");
        assert!(observed.newly_spoiled.is_none());
        let connection = Connection::open(&path).expect("the registry opens");
        let boots = Recorded(&connection);
        assert_eq!(boots.state(BootEpoch::new(e)), BootState::Spoiled);
        assert_eq!(boots.state(BootEpoch::new(e_c)), BootState::Known(2));
        let mut points = Vec::new();
        for grant in [
            root.grant.grant_id,
            share_a.grant.grant_id,
            share_b.grant.grant_id,
        ] {
            let point = point_of(&path, grant).expect("C2's pass gives the grant a point");
            assert_eq!(point.boot_epoch, BootEpoch::new(e_c), "in the known boot");
            assert_eq!(point.boot_ms, 2_500, "at C2's reading");
            assert_eq!(point.wall_ms, NOW_MS + 5, "at C2's settled moment");
            points.push(point);
        }
        let point = points[0];
        let stamp = |boot: u64, ms: u64| Stamp {
            boot_epoch: BootEpoch::new(boot),
            boot_ms: ms,
        };
        assert_eq!(
            admit(0, Some(&point), Some(&stamp(e_c, 2_600)), &boots),
            Ok(())
        );
        for (what, stamped) in [
            ("a tie", stamp(e_c, 2_500)),
            (
                "a text of C1 made after C1's start and before C2's point",
                stamp(e_c, 2_100),
            ),
            (
                "a text of the spoiled boot, however late it reads",
                stamp(e, 9_000),
            ),
        ] {
            assert!(
                matches!(
                    admit(0, Some(&point), Some(&stamped), &boots),
                    Err(Withheld::NoStartPoint | Withheld::BeforeHistoryBound)
                ),
                "{what} is withheld"
            );
        }
    }

    /// The high test run: a committed high of 60,000, a text stamped at 100,000 that no
    /// record holds, a start that reads 1,000 and fails, a later start that reads 70,000 and a grant
    /// given a point at 71,000. The failed start stored no spoil, the later one reads above the high
    /// and finds nothing, and the rule serves the text stamped at 100,000: the high test cannot see a
    /// counter that restarted and then passed its old high, and the limit is a tested fact.
    #[test]
    fn the_high_test_does_not_find_a_counter_that_restarted_and_passed_its_old_high() {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let root = a_grant(
            1,
            None,
            &[ActionRight::SessionView, ActionRight::TerminalInput],
        );
        store.issue(&root, || Ok(())).expect("the root");
        let e = 7;
        let clock = SetClock::at(60_000);
        store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("the start that committed the high");

        // A start that reads 1,000 fails: the boot's flag is not stored.
        clock.set(1_000);
        let connection = Connection::open(&path).expect("the registry opens");
        connection
            .execute_batch(
                "CREATE TRIGGER a_fault BEFORE UPDATE ON boots
                 BEGIN SELECT RAISE(ABORT, 'a fault at the boot record'); END;",
            )
            .expect("the fault is set");
        assert!(
            store
                .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
                .is_err(),
            "the start fails"
        );
        connection
            .execute_batch("DROP TRIGGER a_fault")
            .expect("the fault is gone");
        assert_eq!(
            Boots::state(&connection, BootEpoch::new(e)).expect("the record"),
            BootState::Known(1),
            "the failed start stored no spoil"
        );

        // A later start reads 70,000: above the high, so nothing is found.
        clock.set(70_000);
        let observed = store
            .start_points_at_start(&boot_in(&clock, e), NOW_MS, &reached())
            .expect("the later start");
        assert!(
            observed.newly_spoiled.is_none(),
            "the high test finds nothing"
        );

        // A grant given a point at 71,000 is served the text stamped at 100,000.
        clock.set(71_000);
        let (share, preview) = a_share(root.grant.grant_id, 2, 0x91);
        store
            .issue_shared(
                &share,
                &preview,
                DeviceId::new(an_id(0xf0)),
                NOW_MS,
                &boot_in(&clock, e),
                None,
                || Ok(()),
            )
            .expect("the share is issued");
        let point = point_of(&path, share.grant.grant_id).expect("the point at 71,000");
        assert_eq!(point.boot_ms, 71_000);
        let stamp = Stamp {
            boot_epoch: BootEpoch::new(e),
            boot_ms: 100_000,
        };
        assert_eq!(
            admit(0, Some(&point), Some(&stamp), &Recorded(&connection)),
            Ok(()),
            "the text stamped at 100,000 is served: the limit of the high test"
        );
    }

    /// The marker that makes the case below run its own body: the first run starts this test
    /// program again with it set, to read what the body wrote to the host's log.
    const THE_BODY_RUNS: &str = "KR_TEST_HOST_THE_SPOIL_IS_REPORTED_AFTER_THE_COMMIT";

    /// A spoil is reported only once the transaction that stored its flag has committed. A boot
    /// that spoils in a transaction that commits is reported. A boot whose transaction fails at the
    /// commit, here by a deferred foreign key that the spoil's own update breaks, stores no flag and
    /// has no line in the log, though the update that would have stored it ran.
    #[test]
    fn a_spoil_is_reported_only_after_the_transaction_that_stored_it_has_committed() {
        let (healthy, failing) = (61_u64, 62_u64);
        if std::env::var_os(THE_BODY_RUNS).is_none() {
            let case = module_path!()
                .split_once("::")
                .map_or(String::new(), |(_, path)| path.to_owned())
                + "::a_spoil_is_reported_only_after_the_transaction_that_stored_it_has_committed";
            let output =
                std::process::Command::new(std::env::current_exe().expect("this test program"))
                    .args(["--exact", &case, "--nocapture", "--test-threads=1"])
                    .env(THE_BODY_RUNS, "1")
                    .output()
                    .expect("this test program runs again");
            let log = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{log}"
            );
            assert!(
                log.contains(&format!("boot {healthy}, from another boot")),
                "the spoil that committed is in the log: {log}"
            );
            assert!(
                !log.contains(&format!("boot {failing}, from another boot")),
                "a spoil whose transaction did not commit is in the log: {log}"
            );
            return;
        }
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        let store = GrantDirectory::open(&path).expect("the store");
        let clock = SetClock::at(1_000);
        store
            .observe_boot(&boot_in(&clock, healthy))
            .expect("the first boot is recorded");
        clock.set(500);
        let spoiled = store
            .observe_boot(&boot_in(&clock, healthy))
            .expect("a spoil in a transaction that commits");
        assert!(spoiled.newly_spoiled.is_some(), "the control spoils");

        store
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE a_parent (id INTEGER PRIMARY KEY);
                 CREATE TABLE a_child (
                     parent_id INTEGER REFERENCES a_parent (id) DEFERRABLE INITIALLY DEFERRED
                 );
                 CREATE TRIGGER the_spoil_breaks_the_commit AFTER UPDATE OF spoiled ON boots
                 WHEN NEW.spoiled = 1
                 BEGIN
                     INSERT INTO a_child (parent_id) VALUES (1);
                 END;",
            )
            .expect("the update of a flag is made to fail at the commit");
        clock.set(1_000);
        store
            .observe_boot(&boot_in(&clock, failing))
            .expect("the second boot is recorded");
        clock.set(400);
        let error = store
            .observe_boot(&boot_in(&clock, failing))
            .expect_err("the commit fails");
        assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
        let (high, flag): (i64, i64) = Connection::open(&path)
            .expect("the registry opens")
            .query_row(
                "SELECT high_ms, spoiled FROM boots WHERE boot_epoch = ?1",
                rusqlite::params![failing.to_be_bytes().as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the row");
        assert_eq!(
            (high, flag),
            (1_000, 0),
            "the failed transaction stored nothing"
        );
    }

    /// Whether a decision at the reading `at`, in a boot whose start read zero, takes a start
    /// point, and whether the text stamped at `stamped` in that boot is then served for it.
    fn a_decision_at(at: u64, stamped: u64) -> (bool, Result<(), Withheld>) {
        let temp = tempfile::tempdir().expect("a directory");
        let path = temp.path().join("registry.db");
        drop(GrantDirectory::open(&path).expect("the store"));
        let connection = Connection::open(&path).expect("the registry opens");
        let clock = SetClock::at(0);
        let boot = boot_in(&clock, 71);
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the start's transaction");
        Boots::observe(&connection, boot.clock(), boot.epoch()).expect("the start reads zero");
        connection.execute_batch("COMMIT").expect("committed");
        clock.set(at);
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the decision's transaction");
        StartPoint::take(NOW_MS, &connection, &boot, &[7; 16], true).expect("the decision");
        connection.execute_batch("COMMIT").expect("committed");
        let point = connection
            .query_row("SELECT boot_ms FROM grant_starts", [], |row| {
                Ok(StartPoint {
                    wall_ms: NOW_MS,
                    boot_epoch: BootEpoch::new(71),
                    boot_ms: row.get::<_, i64>(0)?.try_into().unwrap_or_default(),
                })
            })
            .ok();
        let stamp = Stamp {
            boot_epoch: BootEpoch::new(71),
            boot_ms: stamped,
        };
        (
            point.is_some(),
            admit(0, point.as_ref(), Some(&stamp), &Recorded(&connection)),
        )
    }

    /// A decision that reads the counter at zero takes no start point, and the text stamped before
    /// it is withheld. A daemon that records a grant is never in the first millisecond of its boot,
    /// so a zero is a reading that failed, and a point at zero would serve every text the boot made,
    /// the text made before the decision among it. A positive reading still gives its point.
    #[test]
    fn a_decision_whose_reading_is_zero_takes_no_start_point_and_a_positive_one_still_does() {
        // The start of the boot read zero too, so the boot's high is zero when the decision reads.
        assert_eq!(
            a_decision_at(0, 5_000),
            (false, Err(Withheld::NoStartPoint)),
            "no point at zero: the text stamped at 5,000 is withheld"
        );
        assert_eq!(
            a_decision_at(1_000, 5_000),
            (true, Ok(())),
            "a positive reading takes its point, and later text is served"
        );
        assert_eq!(
            a_decision_at(1_000, 500),
            (true, Err(Withheld::BeforeHistoryBound)),
            "and earlier text is not"
        );
    }
}
