//! The host's durable pairing records.
//!
//! Seven tables in the daemon's registry database, beside the device directory and written through
//! its connection, so one transaction can hold a device row and the records of how it was admitted:
//!
//! | Table | What it holds |
//! | --- | --- |
//! | `pairing_invitations` | Every invitation this host issued: kr-pairing's record, its mode and origin, the proposed grant, and who issued it |
//! | `pairing_commitments` | What each completed pairing committed, the owner's proof included |
//! | `pairing_events` | The retained security outbox: one immutable row per completed pairing |
//! | `host_owner` | Whether, and how, this host has an owner |
//! | `owner_confirmations` | The acceptance record: each owner confirmation answered, and the effect that consumed it |
//! | `pairing_actions` | Every pairing mutation this host answered: whose, under which action identifier, with the digest of which payload, and what it acted on |
//! | `presence_signers` | The security keys the owner enrolled as presence signers, those removed kept as ended rows (see [`super::signers`]) |
//!
//! # One action identity per answer
//!
//! Section 9 keys a mutation by its verified actor and its action identifier, answers an exact
//! repeat with the existing outcome and refuses the identifier reused with another payload as
//! `ID_CONFLICT`. `pairing_actions` is that key for the six pairing mutations, one table for all
//! six, so an identifier spent on one of them is spent on every one. A mutation's row is written in
//! the transaction that writes its effect, so no effect exists without it and no row exists for an
//! effect that did not happen; an answer that wrote nothing else, such as a repeat confirmation of
//! a pairing that already committed, writes its row on its own before it is given. A retained answer
//! is read back through the row and nowhere else: from the row's subject, and only for the payload
//! whose digest it holds.
//!
//! Section 10 is why the invitation records are durable even though a candidate's attempt is not.
//! A host restart cancels every unfinished invitation, because nothing can resume an attempt that
//! lived only in memory; the consumed state and the failed-confirmation count survive it, so a
//! restart can neither hand a spent guess back nor reopen an invitation somebody already consumed.
//!
//! # The security outbox
//!
//! Every completed pairing writes one row to `pairing_events` in the transaction that commits the
//! device, so no device exists without its event. The sequence is the outbox's stable cursor and a
//! row never changes after its transaction commits. A consumer reads forward from a cursor with
//! [`InvitationRows::events_after`] and keeps that cursor itself: no row is removed, and the outbox
//! registers no reader. The delivery journal reads it under a consumer of its own and tells the
//! owner's devices of each pairing.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kr_pairing::platform::{
    BootIdentity, InvitationRecord, InvitationState, InvitationStore, PairingCommitment,
    TransitionOutcome,
};
use kr_protocol::actor::ActorIngress;
use kr_protocol::confirmation::ConfirmationDisplay;
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::Grant;
use kr_protocol::ids::{
    ActionId, ActorId, AttemptId, ConfirmationId, DeviceId, InvitationId, PairingEventSequence,
};
use kr_protocol::invitation::{InviteGrantKind, InviteModeKind, PairingSecurityEvent};
use kr_protocol::method::Method;
use kr_protocol::pairing::{
    ClientBundle, ConfirmationChannel, DevicePublicKeys, KeyPurpose, Locator,
    OwnerConfirmationProof, OwnerConfirmationRequest, PairingConsumedReason, ProposedGrant,
    RendezvousOrigin, SensitiveAction,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, Uuid};
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use super::devices::{
    DeviceDirectory, DeviceRecord, claim_endpoint, insert_record, unreadable_row,
};
use super::lifetimes::GrantLifetimes;
use super::owner::Caller;
use crate::error::{ControllerError, Result};
use crate::service::footing::{Lapse, LeasedLapse};

/// Creates the pairing tables, and records an owner a host upgraded in place already had.
///
/// The owner record is written by the pairing that establishes a host's first owner. A host that
/// paired owner devices before that record existed has an owner all the same, so the migration
/// that creates the table looks once: a device row holding `host.manage`, live or revoked, means
/// this host already has an owner and never reopens the initial bootstrap. A row this host cannot
/// read counts as such a device, because an unreadable record is not evidence that there never was
/// one. It runs only when it creates the table; on every later start the table's own row answers.
///
/// # Errors
///
/// Returns a registry error when the tables cannot be created.
pub fn prepare(directory: &DeviceDirectory) -> Result<()> {
    directory.transaction(|transaction| {
        let had_owner_table = transaction
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'host_owner'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(ControllerError::registry)?
            > 0;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS pairing_invitations (
                     invitation_id BLOB PRIMARY KEY NOT NULL,
                     mode TEXT NOT NULL,
                     locator TEXT,
                     rendezvous_origin TEXT,
                     state TEXT NOT NULL,
                     locked_attempt BLOB,
                     consumed_reason TEXT,
                     failed_confirmations INTEGER NOT NULL,
                     deadline_monotonic_ms INTEGER NOT NULL,
                     boot_identity BLOB NOT NULL,
                     grant_kind TEXT NOT NULL,
                     proposed_grant BLOB NOT NULL,
                     issuing_actor TEXT NOT NULL,
                     issuing_ingress TEXT NOT NULL,
                     issued_at_ms INTEGER NOT NULL,
                     confirmation_id BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS pairing_commitments (
                     invitation_id BLOB PRIMARY KEY NOT NULL,
                     commitment BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS pairing_events (
                     sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                     invitation_id BLOB NOT NULL UNIQUE,
                     event BLOB NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS host_owner (
                     id INTEGER PRIMARY KEY NOT NULL CHECK (id = 0),
                     how TEXT NOT NULL,
                     device_id BLOB,
                     invitation_id BLOB,
                     established_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS pairing_actions (
                     actor TEXT NOT NULL,
                     action_id BLOB NOT NULL,
                     method TEXT NOT NULL,
                     mutation_digest BLOB NOT NULL,
                     subject BLOB NOT NULL,
                     challenge BLOB,
                     recorded_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (actor, action_id)
                 );
                 CREATE TABLE IF NOT EXISTS owner_confirmations (
                     confirmation_id BLOB PRIMARY KEY NOT NULL,
                     action TEXT NOT NULL,
                     action_digest BLOB NOT NULL,
                     request BLOB NOT NULL,
                     channel TEXT NOT NULL,
                     signer_key_id BLOB NOT NULL,
                     answered_at_ms INTEGER NOT NULL,
                     answered_by TEXT NOT NULL,
                     proof BLOB NOT NULL,
                     consumed_at_ms INTEGER,
                     consumed_by TEXT
                 );
                 CREATE TABLE IF NOT EXISTS presence_signers (
                     signer_id BLOB PRIMARY KEY NOT NULL,
                     key_id BLOB NOT NULL,
                     algorithm TEXT NOT NULL,
                     public_key BLOB NOT NULL,
                     application TEXT NOT NULL,
                     label TEXT NOT NULL,
                     enrolling_confirmation_id BLOB NOT NULL UNIQUE,
                     enrol_assertion BLOB NOT NULL,
                     enrolled_at_ms INTEGER NOT NULL,
                     removed_at_ms INTEGER,
                     removed_by TEXT
                 );
                 CREATE UNIQUE INDEX IF NOT EXISTS presence_signers_live_key ON presence_signers (key_id) WHERE removed_at_ms IS NULL;",
            )
            .map_err(ControllerError::registry)?;
        // Forward-only, and applied to tables that already exist: the device that answered a
        // confirmation, so that a spend stands only while that device's record does, the signer
        // row that answered it, and the device a refused invitation was refused for.
        add_column(transaction, "owner_confirmations", "signer_device_id BLOB")?;
        add_column(transaction, "owner_confirmations", "signer_row_id BLOB")?;
        add_column(
            transaction,
            "pairing_invitations",
            "refused_for_device BLOB",
        )?;
        if !had_owner_table && holds_owner_device(transaction)? {
            transaction
                .execute(
                    "INSERT INTO host_owner (id, how, device_id, invitation_id, established_at_ms)
                     VALUES (0, 'migrated', NULL, NULL, ?1)",
                    params![to_sql(kr_ipc::now_ms().get())],
                )
                .map_err(ControllerError::registry)?;
        }
        Ok(())
    })
}

/// Adds one column to a table, unless it is already there: a duplicate is the ordinary case on
/// every start after the first.
fn add_column(connection: &Connection, table: &str, definition: &str) -> Result<()> {
    match connection.execute(&format!("ALTER TABLE {table} ADD COLUMN {definition}"), []) {
        Ok(_) => Ok(()),
        Err(error) if error.to_string().contains("duplicate column name") => Ok(()),
        Err(error) => Err(ControllerError::registry(error)),
    }
}

/// Returns true when the device table holds a device with an owner grant, live or revoked.
fn holds_owner_device(connection: &Connection) -> Result<bool> {
    let mut statement = connection
        .prepare("SELECT grant FROM network_devices")
        .map_err(ControllerError::registry)?;
    let grants = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .map_err(ControllerError::registry)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(ControllerError::registry)?;
    Ok(grants.iter().any(|bytes| {
        kr_cbor::from_canonical_slice::<Grant>(bytes, &kr_cbor::Limits::DEFAULT)
            .map_or(true, |grant| grant.permits(ActionRight::HostManage))
    }))
}

/// How this host has an owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOwner {
    /// Its first owner was paired through the local bootstrap.
    FirstOwner {
        /// The owner device.
        device_id: DeviceId,
        /// The invitation it paired through.
        invitation_id: InvitationId,
    },
    /// It already had an owner device when this record was introduced.
    Migrated,
}

/// One owner confirmation as the acceptance record holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acceptance {
    /// When the host accepted the proof.
    pub answered_at_ms: TimestampMs,
    /// When an effect consumed it, once one has.
    pub consumed_at_ms: Option<TimestampMs>,
    /// The channel it arrived through, by its protocol name.
    pub channel: String,
    /// The key identifier of the signer that answered it.
    pub signer_key_id: kr_protocol::scalars::KeyId,
    /// The challenge it answered.
    pub request: OwnerConfirmationRequest,
    /// The caller that completed it, when a caller did. An effect that consumed a proof nobody
    /// completed through this host records none.
    pub answered_by: Option<ActorId>,
    /// The proof itself, exactly as it was accepted.
    pub proof: OwnerConfirmationProof,
}

/// What an invitation was issued as, which the store writes beside kr-pairing's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTerms {
    /// How the invitation is offered.
    pub mode: InviteModeKind,
    /// The rendezvous origin, for a code invitation.
    pub rendezvous_origin: Option<RendezvousOrigin>,
    /// Which rules the proposed grant was checked against.
    pub grant_kind: InviteGrantKind,
    /// The exact rights proposed.
    pub proposed_grant: ProposedGrant,
    /// The owner that issued it.
    pub issuing_actor: ActorId,
    /// How that owner reached the host.
    pub issuing_ingress: ActorIngress,
    /// When it was issued, in UTC milliseconds.
    pub issued_at_ms: TimestampMs,
}

/// One pairing mutation as `pairing_actions` holds it: whose it is, under which action identifier,
/// the digest of its whole payload, and what it acted on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingAction {
    /// The verified actor that submitted it.
    pub actor: ActorId,
    /// Its action identifier.
    pub action_id: ActionId,
    /// The digest of the whole mutation, as every retained action on this host is keyed.
    pub digest: Digest256,
    /// What it acted on.
    pub subject: ActionSubject,
}

/// What one pairing mutation acted on, which is what a repeat of it is answered from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionSubject {
    /// `owner.confirmation.request`: the challenge it was given.
    Requested(Box<OwnerConfirmationRequest>),
    /// `owner.confirmation.complete`: the challenge whose answer it recorded.
    Completed(ConfirmationId),
    /// `pair.invite`: the invitation it issued.
    Issued(InvitationId),
    /// `pair.confirm`: the invitation whose candidate it committed.
    Confirmed(InvitationId),
    /// `pair.cancel`: the invitation it ended.
    Ended(InvitationId),
    /// `host.clock.establish`: the confirmation it spent to establish the host's clock.
    ClockEstablished(ConfirmationId),
}

impl ActionSubject {
    /// Returns the name of the method a mutation with this subject is.
    #[must_use]
    pub const fn method(&self) -> Method {
        match self {
            Self::Requested(_) => Method::OwnerConfirmationRequest,
            Self::Completed(_) => Method::OwnerConfirmationComplete,
            Self::Issued(_) => Method::PairInvite,
            Self::Confirmed(_) => Method::PairConfirm,
            Self::Ended(_) => Method::PairCancel,
            Self::ClockEstablished(_) => Method::HostClockEstablish,
        }
    }

    /// Returns the identity of what it acted on: a challenge or an invitation.
    fn identity(&self) -> Uuid {
        match self {
            Self::Requested(request) => request.confirmation_id.get(),
            Self::Completed(confirmation_id) | Self::ClockEstablished(confirmation_id) => {
                confirmation_id.get()
            }
            Self::Issued(invitation_id)
            | Self::Confirmed(invitation_id)
            | Self::Ended(invitation_id) => invitation_id.get(),
        }
    }
}

/// The check an owner mutation makes immediately before its effect: its connection's registration
/// under the revision it was admitted at, and the deadline it was accepted with.
pub type Admission = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// The owner mutation an invitation's next write is made for: its admission, and its action.
///
/// Set for the length of one call into kr-pairing. The admission is asked inside the transaction
/// that call's write takes, after every lock and every wait before it: the owner's own
/// confirmation, the invitation's lock and the database's. The action is recorded by the one write
/// that is its effect, in that write's transaction: the commit a confirmation asked for, or the
/// ending a withdrawal or a denial asked for, and no other write the call happens to make. A
/// candidate's steps and the restart sweep write with the slot empty, because no owner mutation is
/// waiting on them.
#[derive(Clone, Default)]
pub struct WriteAdmission(Arc<Mutex<Option<OwnerWrite>>>);

/// What the slot holds while an owner mutation drives an invitation.
struct OwnerWrite {
    admission: Admission,
    action: Option<PairingAction>,
    /// Whether the write that is the action's effect committed, recording it.
    recorded: bool,
}

impl std::fmt::Debug for WriteAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("WriteAdmission")
            .field(&self.held().is_some())
            .finish()
    }
}

impl WriteAdmission {
    /// Runs `call` with `admission` asked inside every write it makes and `action` recorded by the
    /// write that is its effect, and clears both afterwards, however `call` ends.
    ///
    /// Returns what `call` returned, and whether that write committed and recorded the action.
    pub fn during<T>(
        &self,
        admission: &Admission,
        action: Option<PairingAction>,
        call: impl FnOnce() -> T,
    ) -> (T, bool) {
        struct Clear<'a>(&'a WriteAdmission);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                *self.0.held() = None;
            }
        }
        *self.held() = Some(OwnerWrite {
            admission: Arc::clone(admission),
            action,
            recorded: false,
        });
        let clear = Clear(self);
        let answer = call();
        let recorded = self.held().as_ref().is_some_and(|held| held.recorded);
        drop(clear);
        (answer, recorded)
    }

    /// Asks the admission a write is being made under, when one is.
    fn check(&self) -> Result<()> {
        let admission = self.held().as_ref().map(|held| Arc::clone(&held.admission));
        admission.map_or(Ok(()), |admission| admission())
    }

    /// Returns the action a write records, when the write is the effect `subject` names.
    fn action_for(&self, subject: &ActionSubject) -> Option<PairingAction> {
        self.held()
            .as_ref()
            .and_then(|held| held.action.clone())
            .filter(|action| &action.subject == subject)
    }

    /// Notes that the write that is the action's effect committed with its record.
    fn note_recorded(&self) {
        if let Some(held) = self.held().as_mut() {
            held.recorded = true;
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<OwnerWrite>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One invitation as this host recorded it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitationRow {
    /// kr-pairing's record: state, lock, failure count and deadline.
    pub record: InvitationRecord,
    /// What it was issued as.
    pub terms: IssueTerms,
    /// The owner confirmation it was issued under.
    pub confirmation_id: ConfirmationId,
}

/// kr-pairing's commitment as this host stores it.
///
/// Every member is a protocol type already, so the stored form is the canonical encoding of the
/// commitment itself and nothing is reinterpreted on the way back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredCommitment {
    invitation_id: InvitationId,
    attempt_id: AttemptId,
    device_id: DeviceId,
    grant: Grant,
    client_keys: DevicePublicKeys,
    client_bundle: Nullable<ClientBundle>,
    proposed_grant: ProposedGrant,
    verification_value: String,
    owner_confirmation: OwnerConfirmationProof,
    committed_at_ms: TimestampMs,
}

impl StoredCommitment {
    fn of(commitment: &PairingCommitment) -> Self {
        Self {
            invitation_id: commitment.invitation_id,
            attempt_id: commitment.attempt_id,
            device_id: commitment.device_id,
            grant: commitment.grant.clone(),
            client_keys: commitment.client_keys,
            client_bundle: commitment
                .client_bundle
                .clone()
                .map_or_else(Nullable::null, Nullable::some),
            proposed_grant: commitment.proposed_grant.clone(),
            verification_value: commitment.verification_value.clone(),
            owner_confirmation: commitment.owner_confirmation.clone(),
            committed_at_ms: commitment.committed_at_ms,
        }
    }

    fn into_commitment(self) -> PairingCommitment {
        PairingCommitment {
            invitation_id: self.invitation_id,
            attempt_id: self.attempt_id,
            device_id: self.device_id,
            grant: self.grant,
            client_keys: self.client_keys,
            client_bundle: self.client_bundle.0,
            proposed_grant: self.proposed_grant,
            verification_value: self.verification_value,
            owner_confirmation: self.owner_confirmation,
            committed_at_ms: self.committed_at_ms,
        }
    }
}

/// The pairing records, as kr-pairing's [`InvitationStore`].
///
/// A handle carries the terms of the invitation it is about to issue, when it is about to issue
/// one, and the action that issues it: kr-pairing's `create` hands over its own record and the
/// proof, and the host's own terms and the action travel here so the invitation and its action's
/// record are written in one transaction.
///
/// A handle that issues an invitation also carries that invitation's [`WriteAdmission`]: the
/// admission of the owner mutation its next write is made for, asked inside that write's
/// transaction.
#[derive(Clone, Debug)]
pub struct InvitationRows {
    directory: Arc<DeviceDirectory>,
    lifetimes: Arc<GrantLifetimes>,
    /// The refusals the authority feed puts on remote grants, which an owner device's confirmation
    /// is not spent under.
    refusal: Arc<crate::grants::RemoteRefusal>,
    issue: Option<Arc<Issuing>>,
    admission: WriteAdmission,
}

/// What a handle that issues an invitation writes with it.
#[derive(Debug)]
struct Issuing {
    terms: IssueTerms,
    /// The action that issues it and the digest of that whole mutation, recorded with the
    /// invitation so a retry is recognised after a restart without anything secret being written.
    action: (ActionId, Digest256),
    /// The moment the issued invitation advertises that it stays open until. It is read from the
    /// clock once the invitation exists, which is later than the stamp of the issue in `terms`, so
    /// it is carried here and not rebuilt from that stamp.
    advertised: std::sync::OnceLock<TimestampMs>,
}

impl InvitationRows {
    /// Opens the records in `directory`'s database, whose devices' grants run out as `lifetimes`
    /// decides, and in which an owner device's confirmation is spent only while `refusal` says no
    /// refusal of the authority feed stands. [`prepare`] must have run.
    #[must_use]
    pub fn new(
        directory: Arc<DeviceDirectory>,
        lifetimes: Arc<GrantLifetimes>,
        refusal: Arc<crate::grants::RemoteRefusal>,
    ) -> Self {
        Self {
            directory,
            lifetimes,
            refusal,
            issue: None,
            admission: WriteAdmission::default(),
        }
    }

    /// Returns a handle that issues one invitation under these terms, for the action given, with an
    /// admission slot of its own.
    #[must_use]
    pub fn issuing(&self, terms: IssueTerms, action: (ActionId, Digest256)) -> Self {
        Self {
            directory: Arc::clone(&self.directory),
            lifetimes: Arc::clone(&self.lifetimes),
            refusal: Arc::clone(&self.refusal),
            issue: Some(Arc::new(Issuing {
                terms,
                action,
                advertised: std::sync::OnceLock::new(),
            })),
            admission: WriteAdmission::default(),
        }
    }

    /// Records the moment the invitation this handle issued advertises that it stays open until,
    /// once, for the words a refused pairing gives the person who issued it. A handle that issues
    /// nothing, and a second call, record nothing.
    pub fn advertise(&self, expires_at_ms: TimestampMs) {
        if let Some(issuing) = self.issue.as_deref() {
            let _ = issuing.advertised.set(expires_at_ms);
        }
    }

    /// Returns the device directory these records commit into.
    #[must_use]
    pub const fn directory(&self) -> &Arc<DeviceDirectory> {
        &self.directory
    }

    /// Returns the grant lifetimes the owner devices behind these records are checked against.
    #[must_use]
    pub const fn lifetimes(&self) -> &Arc<GrantLifetimes> {
        &self.lifetimes
    }

    /// Returns the refusals of the authority feed that an owner device's confirmation is checked
    /// against where it is spent.
    #[must_use]
    pub const fn refusal(&self) -> &Arc<crate::grants::RemoteRefusal> {
        &self.refusal
    }

    /// Returns the admission slot of the invitation this handle issues.
    #[must_use]
    pub const fn write_admission(&self) -> &WriteAdmission {
        &self.admission
    }

    /// Returns how this host has an owner, when it has one.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read.
    pub fn host_owner(&self) -> Result<Option<HostOwner>> {
        self.directory
            .with(|connection| {
                connection
                    .query_row(
                        "SELECT how, device_id, invitation_id FROM host_owner WHERE id = 0",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, Option<Vec<u8>>>(1)?,
                                row.get::<_, Option<Vec<u8>>>(2)?,
                            ))
                        },
                    )
                    .optional()
            })?
            .map(|(how, device, invitation)| match how.as_str() {
                "migrated" => Ok(HostOwner::Migrated),
                "first_owner" => Ok(HostOwner::FirstOwner {
                    device_id: DeviceId::new(uuid(device.as_deref())?),
                    invitation_id: InvitationId::new(uuid(invitation.as_deref())?),
                }),
                other => Err(ControllerError::registry(format!(
                    "the host owner record names an unknown kind {other:?}"
                ))),
            })
            .transpose()
    }

    /// Returns one invitation as this host recorded it.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read.
    pub fn row(&self, invitation_id: InvitationId) -> Result<Option<InvitationRow>> {
        self.directory
            .with(|connection| read_row(connection, invitation_id))?
            .map(decode_row)
            .transpose()
    }

    /// Returns the record of one actor's pairing action, when it has one.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read or decoded.
    pub fn action(&self, actor: &ActorId, action_id: ActionId) -> Result<Option<PairingAction>> {
        self.directory
            .with(|connection| read_action_row(connection, actor, action_id))?
            .map(|raw| decode_action(actor, action_id, raw))
            .transpose()
    }

    /// Returns what one actor's action acted on, when that action already has an outcome and this
    /// is the same payload.
    ///
    /// This is the only place a pairing mutation's payload is compared with its record, so every
    /// retained pairing answer is given for the same action identity and the same payload digest,
    /// and for nothing else.
    ///
    /// # Errors
    ///
    /// The inner result is `ID_CONFLICT` when the identifier was used with another payload, for
    /// this method or for any other pairing method, and an unknown outcome when the record cannot
    /// be read.
    #[must_use]
    pub fn answered(
        &self,
        actor: &ActorId,
        action_id: ActionId,
        digest: Digest256,
    ) -> Option<Result<ActionSubject>> {
        match self.action(actor, action_id) {
            Ok(Some(recorded)) if recorded.digest == digest => Some(Ok(recorded.subject)),
            Ok(Some(_)) => Some(Err(id_conflict(action_id))),
            Ok(None) => None,
            // A record that cannot be read is not one that is absent: the action may have been
            // carried out, and a repeat is not told a transient word that says it was not.
            Err(error) => Some(Err(error.found_unreadable("pairing actions"))),
        }
    }

    /// Records the action of an answer that wrote nothing else, in a transaction of its own.
    ///
    /// Some answers change nothing: a repeat confirmation of a pairing that already committed, a
    /// withdrawal of an invitation that already ended. They are answers all the same, and the
    /// identifier they were given under is spent on them, so its record is written before the
    /// answer is given. The record of the same action and payload that is already there is this
    /// one.
    ///
    /// # Errors
    ///
    /// Returns `ID_CONFLICT` when the identifier is recorded with another payload or subject, and
    /// a registry error when the row cannot be written.
    pub fn record_action(&self, action: &PairingAction) -> Result<()> {
        self.directory
            .transaction(|transaction| match claim_action(transaction, action)? {
                None => Ok(()),
                Some(recorded) if recorded == *action => Ok(()),
                Some(_) => Err(id_conflict(action.action_id)),
            })
    }

    /// Returns the security event one completed pairing wrote.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read or decoded.
    pub fn event_for(&self, invitation_id: InvitationId) -> Result<Option<PairingSecurityEvent>> {
        self.directory
            .with(|connection| {
                connection
                    .query_row(
                        "SELECT event FROM pairing_events WHERE invitation_id = ?1",
                        params![invitation_id.get().as_bytes().as_slice()],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()
            })?
            .map(|bytes| decode::<PairingSecurityEvent>(&bytes))
            .transpose()
    }

    /// Returns up to `limit` security events after `cursor`, in order.
    ///
    /// This is the outbox's read for a consumer. It removes nothing.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the rows cannot be read or decoded.
    pub fn events_after(
        &self,
        cursor: Option<PairingEventSequence>,
        limit: usize,
    ) -> Result<Vec<PairingSecurityEvent>> {
        let after = cursor.map_or(0, |cursor| to_sql(cursor.get()));
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self.directory.with(|connection| {
            let mut statement = connection.prepare(
                "SELECT event FROM pairing_events WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            )?;
            statement
                .query_map(params![after, limit], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        rows.iter().map(|bytes| decode(bytes)).collect()
    }

    /// Records the challenge one owner's `owner.confirmation.request` is given, with its action,
    /// under that action's admission, before the challenge is issued.
    ///
    /// Returns the challenge already on record when the same action and payload recorded one
    /// first: that is the challenge this action is owed, and the one just made is not issued.
    ///
    /// The record is written in one transaction, in this order: the lookup of the action; the
    /// authority feed's refusal, asked where it takes its locks; the caller's own owner check,
    /// read after that ask; the copy of the bound of the local owner's lease that `caller` was
    /// decided under; the footing's question, with the copied bound; where that bound ended or
    /// moved, the subject decided again under the scope a caller is limited to once no lease
    /// serves it; the feed's refusal asked again with no lock; the write; and the last ask,
    /// immediately before the commit, which asks the caller's own owner check again first, then
    /// takes a new copy of the bound and makes the question and the feed's ask again, so that a
    /// refusal there rolls the transaction back and nothing is recorded. The question reads atomics
    /// and clocks alone, and the write follows it with nothing allocated or awaited between them:
    /// what the write needs is prepared before the transaction.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a caller no door landed, of the feed, of the footing and of the
    /// scope, `ID_CONFLICT` for an identifier recorded with another payload, and a registry error
    /// when the row cannot be written.
    pub fn record_requested(
        &self,
        action: &PairingAction,
        caller: &Caller,
        display: &ConfirmationDisplay,
    ) -> Result<Option<OwnerConfirmationRequest>> {
        let landing = caller.landing()?;
        let scope = caller.scope();
        let challenge = challenge_of(action)?;
        #[cfg(feature = "testing")]
        landing.waits_before_the_record_begins();
        self.directory.transaction(|transaction| {
            match lookup_action(transaction, action)? {
                None => {}
                Some(PairingAction {
                    subject: ActionSubject::Requested(request),
                    ..
                }) => return Ok(Some(*request)),
                Some(_) => return Err(another_subject()),
            }
            let kept = landing.asks_the_feed()?;
            let is_the_owner = || {
                if caller.is_owner_now(&self.lifetimes) {
                    Ok(())
                } else {
                    Err(ControllerError::PermissionDenied {
                        detail: "only this host's owner asks for an owner confirmation".to_owned(),
                    })
                }
            };
            is_the_owner()?;
            let copied = landing.copies_the_bound();
            match landing.asks(&copied) {
                Ok(()) => {}
                // The lease ended in the waits before the question, or ended and was established
                // again: what the caller asked is decided again under the scope that no lease
                // serves.
                Err(LeasedLapse::BoundMoved | LeasedLapse::Lapse(Lapse::LeaseEnded)) => {
                    let closed = scope.closed();
                    if !closed.may_confirm_display(display) {
                        return Err(closed.refusal());
                    }
                }
                Err(LeasedLapse::Lapse(lapse)) => return Err(lapse.refusal()),
            }
            landing.feed_still_clear(&kept)?;
            insert_action(transaction, action, challenge.as_deref())?;
            #[cfg(feature = "testing")]
            landing.waits_after_the_first_write();
            landing.asks_before_the_commit(&kept, scope, display, is_the_owner)?;
            Ok(None)
        })
    }

    /// Records that an owner confirmation was answered, before anything spends it, with the
    /// action that answered it, under that action's admission.
    ///
    /// Section 10 makes user-presence verification part of the host's acceptance record, so the
    /// answer is on record from the moment the host accepts the proof, whatever happens next. The
    /// caller that completed it and the proof itself are kept. A proof is accepted once: a second
    /// completion of the same proof, under another action, records that action and leaves the
    /// acceptance as it was.
    ///
    /// Returns when the proof was accepted, as the acceptance record holds it.
    ///
    /// The record is written in one transaction, in this order: the lookup of the action; the
    /// authority feed's refusal, asked where it takes its locks; the signer's standing, read from
    /// the rows of this transaction (`terminal` is what the terminal is accepted under, and the
    /// host's exclusive flag is read from the stored policy on the transaction's connection), and
    /// `verified`, which verifies the confirmation again; the copy of the bound of the local
    /// owner's lease that `caller` was decided under; the footing's question, with the copied
    /// bound; where that bound ended or moved, the challenge's `display` decided again under the
    /// scope that no lease serves; the feed's refusal asked again with no lock; the writes; and the
    /// last ask, immediately before the commit, which asks the signer's standing and the
    /// verification again first (the challenge's end among them), then takes a new copy of the
    /// bound and makes the question and the feed's ask again, so that a refusal there rolls the
    /// transaction back and nothing is recorded. The question reads atomics and clocks alone, and
    /// the first write follows it with nothing allocated or awaited between them: what the writes
    /// need is prepared before the transaction.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a caller no door landed, of the signer's standing, of the
    /// verification, of the feed, of the footing and of the scope, `ID_CONFLICT` for an identifier
    /// recorded with another payload, and a registry error when a row cannot be written.
    #[allow(clippy::too_many_arguments)]
    pub fn record_answered(
        &self,
        proof: &OwnerConfirmationProof,
        action: &PairingAction,
        now: TimestampMs,
        signer_device: Option<DeviceId>,
        caller: &Caller,
        display: &ConfirmationDisplay,
        terminal: TerminalStanding,
        verified: &dyn Fn() -> Result<()>,
    ) -> Result<TimestampMs> {
        let landing = caller.landing()?;
        let scope = caller.scope();
        let request = encode(&proof.request)?;
        let kind = text_of(&proof.request.action)?;
        let channel = proof.channel.as_str();
        let stored_proof = encode(proof)?;
        let confirmation_id = proof.request.confirmation_id;
        let challenge = challenge_of(action)?;
        #[cfg(feature = "testing")]
        landing.waits_before_the_record_begins();
        self.directory.transaction(|transaction| {
            let recorded = lookup_action(transaction, action)?;
            if recorded.as_ref().is_some_and(|recorded| recorded != action) {
                return Err(another_subject());
            }
            let kept = landing.asks_the_feed()?;
            let signer_stands = || {
                signer_still_authorised(
                    transaction,
                    &self.lifetimes,
                    &self.refusal,
                    proof,
                    terminal.clone(),
                    signer_device,
                )?;
                verified()
            };
            signer_stands()?;
            let copied = landing.copies_the_bound();
            match landing.asks(&copied) {
                Ok(()) => {}
                // The lease ended in the waits before the question, or ended and was established
                // again: what the caller answered is decided again under the scope that no lease
                // serves.
                Err(LeasedLapse::BoundMoved | LeasedLapse::Lapse(Lapse::LeaseEnded)) => {
                    let closed = scope.closed();
                    if !closed.may_confirm_display(display) {
                        return Err(closed.refusal());
                    }
                }
                Err(LeasedLapse::Lapse(lapse)) => return Err(lapse.refusal()),
            }
            landing.feed_still_clear(&kept)?;
            if recorded.is_none() {
                insert_action(transaction, action, challenge.as_deref())?;
            }
            #[cfg(feature = "testing")]
            landing.waits_after_the_first_write();
            transaction
                .execute(
                    "INSERT INTO owner_confirmations (
                         confirmation_id, action, action_digest, request, channel, signer_key_id,
                         answered_at_ms, answered_by, proof, consumed_at_ms, consumed_by,
                         signer_device_id
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10)
                     ON CONFLICT (confirmation_id) DO NOTHING",
                    params![
                        confirmation_id.get().as_bytes().as_slice(),
                        kind,
                        proof.request.action_digest.as_bytes().as_slice(),
                        request,
                        channel,
                        proof.signer_key_id.as_bytes().as_slice(),
                        to_sql(now.get()),
                        action.actor.as_str(),
                        stored_proof,
                        signer_device.map(|device| device.get().as_bytes().to_vec()),
                    ],
                )
                .map_err(ControllerError::registry)?;
            let answered_at_ms = transaction
                .query_row(
                    "SELECT answered_at_ms FROM owner_confirmations WHERE confirmation_id = ?1",
                    params![confirmation_id.get().as_bytes().as_slice()],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(ControllerError::registry)?;
            landing.asks_before_the_commit(&kept, scope, display, signer_stands)?;
            Ok(TimestampMs::new(from_sql(answered_at_ms)))
        })
    }

    /// Records that an owner confirmation was consumed by `effect`, immediately before the effect.
    ///
    /// For an effect outside these tables. A crash between this and the effect wastes the
    /// confirmation and never leaves an effect without its record.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be written, and refuses a confirmation that an
    /// effect already consumed.
    pub fn record_consumed(
        &self,
        proof: &OwnerConfirmationProof,
        effect: &str,
        now: TimestampMs,
    ) -> Result<()> {
        self.record_consumed_under(proof, effect, now, TerminalStanding::Bootstrap)
    }

    /// Records that an owner confirmation was consumed by `effect`, as [`Self::record_consumed`]
    /// does, with the standing the controlling terminal's proof is consumed under.
    ///
    /// # Errors
    ///
    /// As [`Self::record_consumed`], and a terminal proof the standing does not cover.
    pub fn record_consumed_under(
        &self,
        proof: &OwnerConfirmationProof,
        effect: &str,
        now: TimestampMs,
        terminal: TerminalStanding,
    ) -> Result<()> {
        let consumed = self.directory.transaction(|transaction| {
            consume(
                transaction,
                &self.lifetimes,
                &self.refusal,
                proof,
                effect,
                now,
                Standing {
                    terminal,
                    acceptance: AcceptanceRow::Optional,
                },
            )
        });
        self.lifetimes.settle();
        consumed
    }

    /// Returns when a confirmation was answered and when it was consumed, as recorded.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read.
    pub fn acceptance(&self, confirmation_id: ConfirmationId) -> Result<Option<Acceptance>> {
        let row = self.directory.with(|connection| {
            connection
                .query_row(
                    "SELECT answered_at_ms, consumed_at_ms, channel, signer_key_id, request,
                            answered_by, proof
                     FROM owner_confirmations WHERE confirmation_id = ?1",
                    params![confirmation_id.get().as_bytes().as_slice()],
                    |row| {
                        Ok((
                            TimestampMs::new(from_sql(row.get::<_, i64>(0)?)),
                            row.get::<_, Option<i64>>(1)?
                                .map(|at| TimestampMs::new(from_sql(at))),
                            row.get::<_, String>(2)?,
                            row.get::<_, Vec<u8>>(3)?,
                            row.get::<_, Vec<u8>>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, Vec<u8>>(6)?,
                        ))
                    },
                )
                .optional()
        })?;
        row.map(
            |(answered_at_ms, consumed_at_ms, channel, signer, request, answered_by, proof)| {
                Ok(Acceptance {
                    answered_at_ms,
                    consumed_at_ms,
                    channel,
                    signer_key_id: kr_protocol::scalars::KeyId::from_bytes(
                        <[u8; 32]>::try_from(signer.as_slice()).map_err(|_| {
                            ControllerError::registry("a key identifier is 32 bytes")
                        })?,
                    ),
                    request: decode(&request)?,
                    answered_by: if answered_by.is_empty() {
                        None
                    } else {
                        Some(ActorId::new(answered_by).map_err(ControllerError::registry)?)
                    },
                    proof: decode(&proof)?,
                })
            },
        )
        .transpose()
    }
}

impl InvitationStore for InvitationRows {
    fn create(
        &self,
        record: &InvitationRecord,
        issued_under: &OwnerConfirmationProof,
    ) -> kr_pairing::Result<()> {
        let issuing = self
            .issue
            .as_deref()
            .ok_or_else(|| kr_pairing::PairingError::Store {
                reason: "an invitation is issued through a handle that carries its terms"
                    .to_owned(),
            })?;
        let terms = &issuing.terms;
        let (action_id, digest) = issuing.action;
        let action = PairingAction {
            actor: terms.issuing_actor.clone(),
            action_id,
            digest,
            subject: ActionSubject::Issued(record.invitation_id),
        };
        let effect = format!("pair.invite {}", record.invitation_id);
        let created = self.directory.transaction(|transaction| {
            self.admission.check()?;
            // The invitation is the action's effect, so the two are one write or neither.
            claim_effect(transaction, &action)?;
            insert_invitation(transaction, record, terms, issued_under)?;
            consume(
                transaction,
                &self.lifetimes,
                &self.refusal,
                issued_under,
                &effect,
                terms.issued_at_ms,
                Standing {
                    terminal: TerminalStanding::Bootstrap,
                    acceptance: AcceptanceRow::Optional,
                },
            )
        });
        self.lifetimes.settle();
        created.map_err(store_error)
    }

    fn load(&self, invitation_id: InvitationId) -> kr_pairing::Result<Option<InvitationRecord>> {
        self.row(invitation_id)
            .map(|row| row.map(|row| row.record))
            .map_err(store_error)
    }

    fn transition(
        &self,
        expected: &InvitationRecord,
        next: &InvitationRecord,
    ) -> kr_pairing::Result<TransitionOutcome> {
        // Only the owner's own ending of an invitation is the effect of a withdrawal or a denial.
        // A write the same call makes on the way, such as an expiry, records no action.
        let action = match next.state {
            InvitationState::Consumed {
                reason: PairingConsumedReason::Cancelled | PairingConsumedReason::Denied,
            } => self
                .admission
                .action_for(&ActionSubject::Ended(next.invitation_id)),
            _ => None,
        };
        let written = self.directory.transaction(|transaction| {
            self.admission.check()?;
            let current = read_record(transaction, expected.invitation_id)?
                .ok_or_else(|| ControllerError::registry("that invitation has no record"))?;
            if &current != expected {
                return Ok(TransitionOutcome::Stale(current));
            }
            if let Some(action) = &action {
                claim_effect(transaction, action)?;
            }
            write_record(transaction, next)?;
            Ok(TransitionOutcome::Written)
        });
        if action.is_some() && matches!(written, Ok(TransitionOutcome::Written)) {
            self.admission.note_recorded();
        }
        written.or_else(unwritten)
    }

    fn commit(
        &self,
        expected: &InvitationRecord,
        next: &InvitationRecord,
        commitment: &PairingCommitment,
    ) -> kr_pairing::Result<TransitionOutcome> {
        let action = self
            .admission
            .action_for(&ActionSubject::Confirmed(commitment.invitation_id));
        let advertised = self
            .issue
            .as_deref()
            .and_then(|issuing| issuing.advertised.get().copied());
        // Before the transaction, with the directory's connection not held: the end of a grant
        // that ran out is written through the lifetimes' own path, so whoever waits on it is told
        // once, and the transaction then finds the record's mark on record.
        let standing = self
            .directory
            .rows_for_endpoint(&commitment.client_keys.transport)
            .and_then(|rows| {
                rows.iter()
                    .filter(|row| row.is_paired())
                    .try_for_each(|row| self.lifetimes.paired_standing(row).map(|_| ()))
            });
        let observed = std::cell::Cell::new(None);
        let committed = standing.and_then(|()| {
            self.directory.transaction(|transaction| {
                self.admission.check()?;
                let outcome = commit_pairing(
                    transaction,
                    &self.lifetimes,
                    &self.refusal,
                    expected,
                    next,
                    commitment,
                    advertised,
                )?;
                // The pairing is the confirmation's effect: recorded with it, and only when it is
                // written.
                if outcome == TransitionOutcome::Written
                    && let Some(action) = &action
                {
                    claim_effect(transaction, action)?;
                }
                // Where the device's access begins: this commit. The last statement of the
                // transaction, so that what can still fail after the reading is the write and the
                // commit.
                if outcome == TransitionOutcome::Written {
                    observed.set(Some(crate::attention::order::StartPoint::take(
                        commitment.committed_at_ms.get(),
                        transaction,
                        &self.lifetimes.boot_clock()?,
                        commitment.grant.grant_id.get().as_bytes().as_slice(),
                        true,
                    )?));
                }
                Ok(outcome)
            })
        });
        if matches!(committed, Ok(TransitionOutcome::Written))
            && let Some(observed) = observed.take()
        {
            observed.report();
        }
        self.lifetimes.settle();
        if action.is_some() && matches!(committed, Ok(TransitionOutcome::Written)) {
            self.admission.note_recorded();
        }
        if matches!(committed, Ok(TransitionOutcome::Written)) {
            self.directory.note_change();
        }
        committed.or_else(unwritten)
    }

    fn commitment(
        &self,
        invitation_id: InvitationId,
    ) -> kr_pairing::Result<Option<PairingCommitment>> {
        self.directory
            .with(|connection| {
                connection
                    .query_row(
                        "SELECT commitment FROM pairing_commitments WHERE invitation_id = ?1",
                        params![invitation_id.get().as_bytes().as_slice()],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()
            })
            .and_then(|bytes| {
                bytes
                    .map(|bytes| {
                        decode::<StoredCommitment>(&bytes)
                            .map(StoredCommitment::into_commitment)
                            .map_err(|error| {
                                unreadable_row(
                                    format_args!(
                                        "pairing_commitments row of invitation {invitation_id}"
                                    ),
                                    error,
                                )
                            })
                    })
                    .transpose()
            })
            .map_err(store_error)
    }

    fn unfinished(&self) -> kr_pairing::Result<Vec<InvitationRecord>> {
        let ids = self
            .directory
            .with(|connection| {
                let mut statement = connection.prepare(
                    "SELECT invitation_id FROM pairing_invitations
                     WHERE state IN ('open', 'locked') ORDER BY issued_at_ms",
                )?;
                statement
                    .query_map([], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(store_error)?;
        let mut records = Vec::with_capacity(ids.len());
        for bytes in ids {
            let invitation_id = InvitationId::new(uuid(Some(&bytes)).map_err(store_error)?);
            if let Some(record) = self.load(invitation_id)? {
                records.push(record);
            }
        }
        Ok(records)
    }
}

/// Commits one pairing: everything section 10 writes together, or nothing.
///
/// `advertised` is the moment the invitation advertised that it stays open until, which the words
/// of a refusal give to the person who issued it.
fn commit_pairing(
    transaction: &Connection,
    lifetimes: &GrantLifetimes,
    refusal: &crate::grants::RemoteRefusal,
    expected: &InvitationRecord,
    next: &InvitationRecord,
    commitment: &PairingCommitment,
    advertised: Option<TimestampMs>,
) -> Result<TransitionOutcome> {
    let current = read_record(transaction, expected.invitation_id)?
        .ok_or_else(|| ControllerError::registry("that invitation has no record"))?;
    if &current != expected {
        return Ok(TransitionOutcome::Stale(current));
    }
    let row = read_row(transaction, expected.invitation_id)
        .map_err(ControllerError::registry)?
        .map(decode_row)
        .transpose()?
        .ok_or_else(|| ControllerError::registry("that invitation has no record"))?;
    // A host with no owner commits exactly one kind of pairing: the one that establishes its first
    // owner, a device holding host management. That is what the initial bootstrap is for and all
    // it is for, and the owner record is written with the device, so the host is never paired to
    // its first owner device without the record that ends the bootstrap.
    let first_owner = transaction
        .query_row("SELECT COUNT(*) FROM host_owner WHERE id = 0", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(ControllerError::registry)?
        == 0;
    if first_owner && !commitment.grant.permits(ActionRight::HostManage) {
        return Err(ControllerError::PermissionDenied {
            detail:
                "a host with no owner commits only the pairing that establishes its first owner"
                    .to_owned(),
        });
    }

    // Every refusal stands before the spend, so no transaction that wrote the spend returns one:
    // the endpoint identity's rows decide whether the device can be added at all, and a
    // replacement waits for the withdrawal that ended the earlier record to finish its barrier.
    // Nothing is written but the end of a grant that ran out, which is a fact that stays.
    let record = device_record(commitment).map_err(ControllerError::registry)?;
    let claim =
        claim_endpoint(transaction, Some(lifetimes), &record.endpoint_id)?.map_err(|claimed| {
            claimed.into_error_until(
                advertised
                    .map(|expires_at_ms| utc_moment(expires_at_ms.get()))
                    .as_deref(),
            )
        })?;
    // The confirmation is spent, and its signer's authority read, before the candidate's own row
    // exists: a candidate presenting the signer's key must not be what makes that signer look like
    // an owner device. It is spent only while the record that answered it stands.
    consume(
        transaction,
        lifetimes,
        refusal,
        &commitment.owner_confirmation,
        &format!("pair.confirm {}", commitment.invitation_id),
        commitment.committed_at_ms,
        Standing {
            terminal: TerminalStanding::Bootstrap,
            acceptance: AcceptanceRow::Required,
        },
    )?;
    insert_record(transaction, &record, &claim)?;
    transaction
        .execute(
            "INSERT INTO pairing_commitments (invitation_id, commitment) VALUES (?1, ?2)",
            params![
                commitment.invitation_id.get().as_bytes().as_slice(),
                encode(&StoredCommitment::of(commitment))?,
            ],
        )
        .map_err(ControllerError::registry)?;
    if first_owner {
        transaction
            .execute(
                "INSERT INTO host_owner (id, how, device_id, invitation_id, established_at_ms)
                 VALUES (0, 'first_owner', ?1, ?2, ?3)",
                params![
                    commitment.device_id.get().as_bytes().as_slice(),
                    commitment.invitation_id.get().as_bytes().as_slice(),
                    to_sql(commitment.committed_at_ms.get()),
                ],
            )
            .map_err(ControllerError::registry)?;
    }

    // The event row takes its sequence from the table, and the event carries it, so the row is
    // inserted and then completed inside this same transaction. Nothing reads it before the
    // transaction commits, and nothing changes it afterwards.
    transaction
        .execute(
            "INSERT INTO pairing_events (invitation_id, event, recorded_at_ms) VALUES (?1, x'', ?2)",
            params![
                commitment.invitation_id.get().as_bytes().as_slice(),
                to_sql(commitment.committed_at_ms.get()),
            ],
        )
        .map_err(ControllerError::registry)?;
    let sequence = PairingEventSequence::new(from_sql(transaction.last_insert_rowid()));
    let bundle = commitment.client_bundle.as_ref().ok_or_else(|| {
        ControllerError::registry("a committed pairing carries the candidate's declaration")
    })?;
    let event = PairingSecurityEvent {
        sequence,
        invitation_id: commitment.invitation_id,
        mode: row.terms.mode,
        device_id: commitment.device_id,
        grant_id: commitment.grant.grant_id,
        grant_kind: row.terms.grant_kind,
        device_name: bundle.device_name.clone(),
        platform: bundle.platform,
        verification_value: commitment.verification_value.clone(),
        confirmation_id: commitment.owner_confirmation.request.confirmation_id,
        channel: commitment.owner_confirmation.channel,
        signer_key_id: commitment.owner_confirmation.signer_key_id,
        first_owner,
        committed_at_ms: commitment.committed_at_ms,
    };
    transaction
        .execute(
            "UPDATE pairing_events SET event = ?1 WHERE sequence = ?2",
            params![encode(&event)?, to_sql(sequence.get())],
        )
        .map_err(ControllerError::registry)?;
    write_record(transaction, next)?;
    Ok(TransitionOutcome::Written)
}

/// A moment in UTC milliseconds as a person reads it, `YYYY-MM-DD HH:MM:SS UTC`: the form the
/// command line shows every moment in.
fn utc_moment(milliseconds: u64) -> String {
    i64::try_from(milliseconds)
        .ok()
        .and_then(|milliseconds| jiff::Timestamp::from_millisecond(milliseconds).ok())
        .map_or_else(
            || "a time that cannot be shown".to_owned(),
            |moment| {
                moment
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .strftime("%Y-%m-%d %H:%M:%S UTC")
                    .to_string()
            },
        )
}

/// Records `action` inside the caller's transaction, unless its identifier already has a record.
///
/// Returns the record already there, when it is for the same payload. An identifier recorded with
/// another payload, for this pairing method or any other, is refused as `ID_CONFLICT`, which rolls
/// the caller's transaction back with everything else it wrote.
fn claim_action(transaction: &Connection, action: &PairingAction) -> Result<Option<PairingAction>> {
    if let Some(recorded) = lookup_action(transaction, action)? {
        return Ok(Some(recorded));
    }
    insert_action(transaction, action, challenge_of(action)?.as_deref())?;
    Ok(None)
}

/// Reads the record of `action`'s identifier inside the caller's transaction.
///
/// Returns the record already there, when it is for the same payload. An identifier recorded with
/// another payload, for this pairing method or any other, is refused as `ID_CONFLICT`.
fn lookup_action(
    transaction: &Connection,
    action: &PairingAction,
) -> Result<Option<PairingAction>> {
    let Some(raw) = read_action_row(transaction, &action.actor, action.action_id)
        .map_err(ControllerError::registry)?
    else {
        return Ok(None);
    };
    let recorded = decode_action(&action.actor, action.action_id, raw)?;
    if recorded.digest != action.digest {
        return Err(id_conflict(action.action_id));
    }
    Ok(Some(recorded))
}

/// The challenge a request's record keeps, encoded: prepared before the transaction that writes
/// it, so that nothing is encoded between the question that guards the write and the write.
fn challenge_of(action: &PairingAction) -> Result<Option<Vec<u8>>> {
    match &action.subject {
        ActionSubject::Requested(request) => encode(request.as_ref()).map(Some),
        _ => Ok(None),
    }
}

/// Writes the record of `action` inside the caller's transaction, with the challenge
/// [`challenge_of`] prepared for it.
fn insert_action(
    transaction: &Connection,
    action: &PairingAction,
    challenge: Option<&[u8]>,
) -> Result<()> {
    transaction
        .execute(
            "INSERT INTO pairing_actions
                 (actor, action_id, method, mutation_digest, subject, challenge, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                action.actor.as_str(),
                action.action_id.get().as_bytes().as_slice(),
                action.subject.method().as_str(),
                action.digest.as_bytes().as_slice(),
                action.subject.identity().as_bytes().as_slice(),
                challenge,
                to_sql(kr_ipc::now_ms().get()),
            ],
        )
        .map_err(ControllerError::registry)?;
    Ok(())
}

/// Records the action a write is the effect of, inside that write's transaction.
///
/// The action is recorded with its effect or not at all, so any record already there refuses the
/// write: another payload under the identifier is `ID_CONFLICT`, and the same one means the action
/// already has its outcome, which is what a repeat of it is answered from. Neither can reach here
/// from one caller's own repeat, which finds the record before it acts.
pub(super) fn claim_effect(transaction: &Connection, action: &PairingAction) -> Result<()> {
    match claim_action(transaction, action)? {
        None => Ok(()),
        Some(_) => Err(ControllerError::Refused {
            code: ErrorCode::IdConflict,
            detail: format!(
                "action {} already has an outcome, and a repeat of it is answered from that",
                action.action_id
            ),
        }),
    }
}

/// One row of `pairing_actions`, as the columns hold it.
struct RawAction {
    method: String,
    digest: Vec<u8>,
    subject: Vec<u8>,
    challenge: Option<Vec<u8>>,
}

/// Whether the registry at `path` holds a record of this actor's pairing action, whatever the
/// action did.
///
/// It is asked through a connection of its own and takes nothing the directory holds, so it waits
/// for no work the directory is doing. A registry that is not there holds none.
///
/// # Errors
///
/// Returns an error when the registry cannot be read.
pub fn holds_pairing_action(
    path: &std::path::Path,
    actor: &ActorId,
    action_id: ActionId,
) -> Result<bool> {
    kr_flush::release::holds_a_row(
        path,
        "SELECT 1 FROM pairing_actions WHERE actor = ?1 AND action_id = ?2",
        params![actor.as_str(), action_id.get().as_bytes().as_slice()],
    )
    .map_err(ControllerError::registry)
}

/// Reads the row of one actor's pairing action.
fn read_action_row(
    connection: &Connection,
    actor: &ActorId,
    action_id: ActionId,
) -> rusqlite::Result<Option<RawAction>> {
    connection
        .query_row(
            "SELECT method, mutation_digest, subject, challenge FROM pairing_actions
             WHERE actor = ?1 AND action_id = ?2",
            params![actor.as_str(), action_id.get().as_bytes().as_slice()],
            |row| {
                Ok(RawAction {
                    method: row.get(0)?,
                    digest: row.get(1)?,
                    subject: row.get(2)?,
                    challenge: row.get(3)?,
                })
            },
        )
        .optional()
}

/// The methods a recorded pairing action can name, each stored by its wire name.
///
/// The reader of a row matches only these, so a method added here is one a release that does not
/// have it refuses a row of, and the stored-format lock reads the names from here. A method an
/// [`ActionSubject`] gives that is not listed is one whose first row this release refuses to read
/// back, which every method's replay test finds.
pub const RECORDED_METHODS: [Method; 6] = [
    Method::OwnerConfirmationRequest,
    Method::OwnerConfirmationComplete,
    Method::HostClockEstablish,
    Method::PairInvite,
    Method::PairConfirm,
    Method::PairCancel,
];

/// Decodes the row of one actor's pairing action.
fn decode_action(actor: &ActorId, action_id: ActionId, raw: RawAction) -> Result<PairingAction> {
    let identity = uuid(Some(&raw.subject))?;
    let method = RECORDED_METHODS
        .into_iter()
        .find(|method| method.as_str() == raw.method);
    let subject = match (method, raw.challenge) {
        (Some(Method::OwnerConfirmationRequest), Some(challenge)) => {
            let request: OwnerConfirmationRequest = decode(&challenge)?;
            if request.confirmation_id.get() != identity {
                return Err(ControllerError::registry(
                    "a recorded confirmation request names another challenge than its own",
                ));
            }
            ActionSubject::Requested(Box::new(request))
        }
        (Some(Method::OwnerConfirmationComplete), None) => {
            ActionSubject::Completed(ConfirmationId::new(identity))
        }
        (Some(Method::HostClockEstablish), None) => {
            ActionSubject::ClockEstablished(ConfirmationId::new(identity))
        }
        (Some(Method::PairInvite), None) => ActionSubject::Issued(InvitationId::new(identity)),
        (Some(Method::PairConfirm), None) => ActionSubject::Confirmed(InvitationId::new(identity)),
        (Some(Method::PairCancel), None) => ActionSubject::Ended(InvitationId::new(identity)),
        _ => {
            return Err(ControllerError::registry(format!(
                "a recorded pairing action names {:?}, which this host does not record",
                raw.method
            )));
        }
    };
    Ok(PairingAction {
        actor: actor.clone(),
        action_id,
        digest: Digest256::from_bytes(
            <[u8; 32]>::try_from(raw.digest.as_slice())
                .map_err(|_| ControllerError::registry("a mutation digest is 32 bytes"))?,
        ),
        subject,
    })
}

/// Returns the refusal of an action identifier reused with another payload.
#[must_use]
pub fn id_conflict(action_id: ActionId) -> ControllerError {
    ControllerError::Refused {
        code: ErrorCode::IdConflict,
        detail: format!("action {action_id} was already used with a different request"),
    }
}

/// Notes in `copied` that `answer`, found by a lookup of the action's record before the action is
/// considered, is a copy of what the action's first submission recorded, and returns it.
///
/// A reused identifier is not a copy: the refusal is this host's word about the identifier and
/// names no result, so it is told as it is, to a caller that may not read the record as well, as a
/// create's is.
pub fn noted_as_a_copy<T>(answer: Result<T>, copied: &std::sync::atomic::AtomicBool) -> Result<T> {
    let reused = matches!(
        &answer,
        Err(ControllerError::Refused {
            code: ErrorCode::IdConflict,
            ..
        } | ControllerError::IdConflict { .. })
    );
    if !reused {
        copied.store(true, std::sync::atomic::Ordering::Release);
    }
    answer
}

/// Returns the failure of a record whose payload matches but whose subject is another's.
///
/// The digest covers the method and every parameter, so the same payload names the same subject;
/// a record that does not is a record this host cannot account for.
#[must_use]
pub fn another_subject() -> ControllerError {
    ControllerError::registry("the record of this action names another subject than its payload")
}

/// What the interactive controlling terminal's proof is consumed under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStanding {
    /// Only while the host has no owner yet.
    Bootstrap,
    /// And also, for the end of exclusive organisation management, while the host has an owner but
    /// no device that can confirm for it and the host is exclusive, which the spend's transaction
    /// reads from the stored policy.
    Recovery {
        /// The environment the host serves.
        environment_id: kr_protocol::ids::EnvironmentId,
        /// The rights ceiling in force, which narrows what a device's grant can do.
        ceiling: Option<kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>>,
    },
}

/// What a consumption spends a confirmation under: what the terminal's proof is accepted as, and
/// whether the confirmation must already have an acceptance row.
#[derive(Clone, Debug)]
pub(super) struct Standing {
    /// What the controlling terminal's proof is spent under.
    pub(super) terminal: TerminalStanding,
    /// Whether the confirmation must already have an acceptance row.
    pub(super) acceptance: AcceptanceRow,
}

/// Whether the confirmation a consumption spends must already have an acceptance row.
///
/// An acceptance row that exists is always read and held to: a confirmation that an owner device's
/// record answered is spent only while that record stands, whatever consumes it. The two
/// variants differ only in what a missing row means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AcceptanceRow {
    /// A pairing's commit: the confirmation was answered through this host, so its row exists, and
    /// a missing row is refused.
    Required,
    /// Every other consumption: a proof nobody completed through this host is written whole, so a
    /// missing row is not a refusal.
    Optional,
}

/// The device whose record answered a confirmation, read from its acceptance row.
///
/// A row of one of the two device channels names the device that answered, and a pairing's commit
/// refuses a row that names none; the terminal's row names none by design, because its signer is
/// the bootstrap key. A confirmation with no row is refused when the consumption requires one, and
/// has no answering record to be bound to otherwise.
fn answering_device(
    transaction: &Connection,
    proof: &OwnerConfirmationProof,
    acceptance: AcceptanceRow,
) -> Result<Option<DeviceId>> {
    let lapsed = |detail: &str| ControllerError::Refused {
        code: ErrorCode::OwnerConfirmationRequired,
        detail: detail.to_owned(),
    };
    let Some(row) = transaction
        .query_row(
            "SELECT signer_device_id FROM owner_confirmations WHERE confirmation_id = ?1",
            params![proof.request.confirmation_id.get().as_bytes().as_slice()],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()
        .map_err(ControllerError::registry)?
    else {
        return match acceptance {
            AcceptanceRow::Required => Err(lapsed(
                "no owner confirmation was answered for this pairing",
            )),
            AcceptanceRow::Optional => Ok(None),
        };
    };
    match proof.channel {
        ConfirmationChannel::OwnerDevicePresence | ConfirmationChannel::PairedOwnerDevice => {
            match (row, acceptance) {
                (Some(bytes), _) => Ok(Some(DeviceId::new(uuid(Some(&bytes))?))),
                (None, AcceptanceRow::Required) => Err(lapsed(
                    "the device that answered this confirmation is not recorded",
                )),
                // A row that names no device binds nothing.
                (None, AcceptanceRow::Optional) => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

/// Records a confirmation's consumption inside the caller's transaction.
///
/// The row is written whole when `complete` never recorded the answer, so the acceptance record
/// holds every confirmation an effect consumed. A confirmation some effect already consumed is
/// refused: one ceremony authorises one action. The record that answered the confirmation, when
/// its row exists, is the only record whose standing counts, so a record that merely holds the same
/// key does not spend its answer. The signer's authority and the keys of the device the
/// confirmation names are read in this transaction, so the record and the standing it rests on are
/// one step.
pub(super) fn consume(
    transaction: &Connection,
    lifetimes: &GrantLifetimes,
    refusal: &crate::grants::RemoteRefusal,
    proof: &OwnerConfirmationProof,
    effect: &str,
    now: TimestampMs,
    standing: Standing,
) -> Result<()> {
    let bound_to = answering_device(transaction, proof, standing.acceptance)?;
    signer_still_authorised(
        transaction,
        lifetimes,
        refusal,
        proof,
        standing.terminal,
        bound_to,
    )?;
    destination_still_held(transaction, proof)?;
    let request = encode(&proof.request)?;
    let action = text_of(&proof.request.action)?;
    let changed = transaction
        .execute(
            "INSERT INTO owner_confirmations (
                 confirmation_id, action, action_digest, request, channel, signer_key_id,
                 answered_at_ms, answered_by, proof, consumed_at_ms, consumed_by
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, ?7, ?9)
             ON CONFLICT (confirmation_id) DO UPDATE
                 SET consumed_at_ms = excluded.consumed_at_ms,
                     consumed_by = excluded.consumed_by
                 WHERE consumed_at_ms IS NULL",
            params![
                proof.request.confirmation_id.get().as_bytes().as_slice(),
                action,
                proof.request.action_digest.as_bytes().as_slice(),
                request,
                proof.channel.as_str(),
                proof.signer_key_id.as_bytes().as_slice(),
                to_sql(now.get()),
                encode(proof)?,
                effect,
            ],
        )
        .map_err(ControllerError::registry)?;
    if changed == 0 {
        return Err(ControllerError::PermissionDenied {
            detail: "that owner confirmation has already been spent".to_owned(),
        });
    }
    Ok(())
}

/// Checks, inside the consuming transaction, that the confirmation's signer still has the authority
/// it answered with.
///
/// An answer is accepted when it arrives and spent later, and authority can change in between: the
/// owner device that answered can be revoked, or its grant can run out, and the first owner can be
/// established by another pairing. Revocation, expiry tombstones and the owner record are written
/// to this same database, so reading them here, in the transaction that records the effect, is the
/// boundary they share: an effect commits only under the authority standing at that moment. A grant
/// that expires is judged on both clocks: by the deadline the host time contract anchored for it,
/// against the continuous clock read now, after every wait before this transaction, and by its
/// expiry against this host's reading of UTC through the floor, which touches no connection.
fn signer_still_authorised(
    transaction: &Connection,
    lifetimes: &GrantLifetimes,
    refusal: &crate::grants::RemoteRefusal,
    proof: &OwnerConfirmationProof,
    terminal: TerminalStanding,
    bound_to: Option<DeviceId>,
) -> Result<()> {
    let lapsed = |detail: &str| ControllerError::Refused {
        code: ErrorCode::OwnerConfirmationRequired,
        detail: detail.to_owned(),
    };
    match proof.channel {
        ConfirmationChannel::LocalBootstrapTerminal => {
            let owned = transaction
                .query_row("SELECT COUNT(*) FROM host_owner WHERE id = 0", [], |row| {
                    row.get::<_, i64>(0)
                })
                .map_err(ControllerError::registry)?
                > 0;
            if !owned {
                return Ok(());
            }
            // An owner exists. The terminal still confirms the end of exclusive management, and
            // only while the host is exclusive and no device that can confirm for it is left,
            // which is read here, in the transaction that records the spend.
            match terminal {
                TerminalStanding::Recovery {
                    environment_id,
                    ceiling,
                } if proof.request.action == SensitiveAction::ChangeHostAuthority
                    && crate::grants::the_host_is_exclusive(transaction)?
                    && !crate::grants::an_owner_device_can_recover(
                        transaction,
                        environment_id,
                        ceiling.as_ref(),
                    )? =>
                {
                    Ok(())
                }
                TerminalStanding::Recovery { .. } => Err(lapsed(
                    "the terminal confirms only the end of exclusive organisation management, and \
                     only while the host is exclusive and no device that can confirm for it is left",
                )),
                TerminalStanding::Bootstrap => Err(lapsed(
                    "this host has an owner, so the terminal bootstrap no longer confirms anything",
                )),
            }
        }
        ConfirmationChannel::OwnerDevicePresence | ConfirmationChannel::PairedOwnerDevice => {
            // A refusal the authority feed puts on every remote grant takes an owner device's
            // standing away whole, and what that device signed is spent under the standing the
            // refusal leaves it. The feed's removal of this host does the same to a device whose
            // grant rests on the feed (below), and leaves one whose grant does not alone. This is
            // read inside the spend's transaction, which holds the pairing records' write lock, and
            // a refusal on every grant that is raised waits for it
            // ([`Controller::wait_for_the_confirmations_being_spent`]): a confirmation is spent
            // wholly before such a refusal rose or wholly refused by it. The removal does not wait:
            // a spend that read the word clear before it rose commits after it.
            if let Some(standing) = refusal.standing() {
                return Err(ControllerError::PermissionDenied {
                    detail: standing.detail(),
                });
            }
            let mut statement = transaction
                .prepare(
                    "SELECT device_id, authorisation_key, grant FROM network_devices
                     WHERE revoked_at_ms IS NULL AND expired_at_ms IS NULL",
                )
                .map_err(ControllerError::registry)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(ControllerError::registry)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(ControllerError::registry)?;
            // A key can be held by more than one live row, so the removal is asked of each row that
            // would stand, and its words are used only when none stands but for it.
            let mut removed = None;
            let standing = rows.iter().any(|(device_id, key, grant)| {
                let signed = <[u8; 32]>::try_from(key.as_slice()).is_ok_and(|key| {
                    kr_crypto::keys::key_id(KeyPurpose::Authorisation, &key) == proof.signer_key_id
                });
                signed
                    && uuid(Some(device_id)).is_ok_and(|device_id| {
                        bound_to.is_none_or(|bound| bound == DeviceId::new(device_id))
                            && decode::<Grant>(grant).is_ok_and(|grant| {
                                if !(grant.permits(ActionRight::HostManage)
                                    && lifetimes.in_force_now(DeviceId::new(device_id), &grant))
                                {
                                    return false;
                                }
                                match refusal.standing_of(Some(&grant)) {
                                    Some(refused) => {
                                        removed.get_or_insert(refused);
                                        false
                                    }
                                    None => true,
                                }
                            })
                    })
            });
            if !standing {
                if let Some(refused) = removed {
                    return Err(ControllerError::PermissionDenied {
                        detail: refused.detail(),
                    });
                }
                return Err(lapsed(
                    "the device that answered this confirmation is no longer an owner device of \
                     this host",
                ));
            }
            Ok(())
        }
        ConfirmationChannel::EnrolledPresenceSigner
        | ConfirmationChannel::Session
        | ConfirmationChannel::Plugin
        | ConfirmationChannel::ContactTool => Err(lapsed(
            "that channel carries no owner confirmation on this host",
        )),
    }
}

/// Checks, inside the consuming transaction, that the device a confirmation names is still paired
/// and still holds the keys it names.
///
/// A confirmation that sends authority to a device names that device's four public keys, and the
/// owner confirmed it for those keys. A device can replace its notification-preview key at a new
/// revision at any time, and it can be revoked, and its record is written to this same database:
/// so the record is read here, in the transaction that records the spend, and authority is never
/// recorded for keys the device has since replaced. The device is found by its transport key,
/// which a device keeps for its identity.
///
/// A confirmation of a device's pairing names the candidate, whose record the same transaction
/// writes afterwards, so it is not read here. A confirmation that names no device has nothing to
/// check.
fn destination_still_held(transaction: &Connection, proof: &OwnerConfirmationProof) -> Result<()> {
    let Some(named) = proof.request.destination_keys.0 else {
        return Ok(());
    };
    if proof.request.action == SensitiveAction::ConfirmDevice {
        return Ok(());
    }
    let held = transaction
        .query_row(
            "SELECT authorisation_key, stored_envelope_key, notification_preview
               FROM network_devices
              WHERE endpoint_id = ?1 AND revoked_at_ms IS NULL AND expired_at_ms IS NULL",
            params![named.transport.as_bytes().as_slice()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Option<Vec<u8>>>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(ControllerError::registry)?;
    let unchanged = held.is_some_and(|(authorisation, stored_envelope, notification_preview)| {
        authorisation == named.authorisation.as_bytes().as_slice()
            && stored_envelope.as_deref() == Some(named.stored_envelope.as_bytes().as_slice())
            && notification_preview.as_deref()
                == Some(named.notification_preview.as_bytes().as_slice())
    });
    if unchanged {
        Ok(())
    } else {
        Err(ControllerError::Refused {
            code: ErrorCode::OwnerConfirmationRequired,
            detail: "the device this confirmation names is no longer paired with the keys it \
                     names, so the confirmation authorises nothing; confirm again"
                .to_owned(),
        })
    }
}

/// Returns the device record one completed pairing writes.
///
/// Every field comes from the commitment: the endpoint identity the candidate proved, the four keys
/// its transcript bound, the grant the host issued and the display members it declared. Nothing
/// here is taken from what the candidate asked for.
///
/// # Errors
///
/// Returns a reason when the commitment carries no candidate declaration.
pub fn device_record(commitment: &PairingCommitment) -> std::result::Result<DeviceRecord, String> {
    let bundle = commitment
        .client_bundle
        .as_ref()
        .ok_or_else(|| "a committed pairing carries the candidate's declaration".to_owned())?;
    Ok(DeviceRecord {
        device_id: commitment.device_id,
        endpoint_id: commitment.client_keys.transport,
        device_key_revision: bundle.device_key_revision,
        authorisation: commitment.client_keys.authorisation,
        // All four keys the owner-approved exchange bound, so another device can seal to this one
        // through this host's report of it rather than through anything the device says later.
        stored_envelope: Some(commitment.client_keys.stored_envelope),
        notification_preview: Some(commitment.client_keys.notification_preview),
        device_name: bundle.device_name.clone(),
        platform: bundle.platform,
        grant: commitment.grant.clone(),
        paired_at_ms: commitment.committed_at_ms,
        revoked_at_ms: None,
        expired_at_ms: None,
        committed_invitation_id: Some(commitment.invitation_id),
    })
}

/// The raw row, as the columns hold it.
struct RawRow {
    invitation_id: Vec<u8>,
    mode: String,
    locator: Option<String>,
    rendezvous_origin: Option<String>,
    state: String,
    locked_attempt: Option<Vec<u8>>,
    consumed_reason: Option<String>,
    failed_confirmations: i64,
    deadline_monotonic_ms: i64,
    boot_identity: Vec<u8>,
    grant_kind: String,
    proposed_grant: Vec<u8>,
    issuing_actor: String,
    issuing_ingress: String,
    issued_at_ms: i64,
    confirmation_id: Vec<u8>,
    refused_for_device: Option<Vec<u8>>,
}

fn read_row(
    connection: &Connection,
    invitation_id: InvitationId,
) -> rusqlite::Result<Option<RawRow>> {
    connection
        .query_row(
            "SELECT invitation_id, mode, locator, rendezvous_origin, state, locked_attempt,
                    consumed_reason, failed_confirmations, deadline_monotonic_ms, boot_identity,
                    grant_kind, proposed_grant, issuing_actor, issuing_ingress, issued_at_ms,
                    confirmation_id, refused_for_device
             FROM pairing_invitations WHERE invitation_id = ?1",
            params![invitation_id.get().as_bytes().as_slice()],
            |row| {
                Ok(RawRow {
                    invitation_id: row.get(0)?,
                    mode: row.get(1)?,
                    locator: row.get(2)?,
                    rendezvous_origin: row.get(3)?,
                    state: row.get(4)?,
                    locked_attempt: row.get(5)?,
                    consumed_reason: row.get(6)?,
                    failed_confirmations: row.get(7)?,
                    deadline_monotonic_ms: row.get(8)?,
                    boot_identity: row.get(9)?,
                    grant_kind: row.get(10)?,
                    proposed_grant: row.get(11)?,
                    issuing_actor: row.get(12)?,
                    issuing_ingress: row.get(13)?,
                    issued_at_ms: row.get(14)?,
                    confirmation_id: row.get(15)?,
                    refused_for_device: row.get(16)?,
                })
            },
        )
        .optional()
}

fn read_record(
    connection: &Connection,
    invitation_id: InvitationId,
) -> Result<Option<InvitationRecord>> {
    read_row(connection, invitation_id)
        .map_err(ControllerError::registry)?
        .map(|raw| decode_record(&raw))
        .transpose()
}

fn decode_record(raw: &RawRow) -> Result<InvitationRecord> {
    let state = match raw.state.as_str() {
        "open" => InvitationState::Open,
        "locked" => InvitationState::Locked {
            attempt_id: AttemptId::new(uuid(raw.locked_attempt.as_deref())?),
        },
        "committed" => InvitationState::Committed,
        "consumed" => InvitationState::Consumed {
            reason: reason_from(raw.consumed_reason.as_deref())?,
        },
        other => {
            return Err(ControllerError::registry(format!(
                "an invitation record names an unknown state {other:?}"
            )));
        }
    };
    Ok(InvitationRecord {
        invitation_id: InvitationId::new(uuid(Some(&raw.invitation_id))?),
        locator: raw
            .locator
            .as_deref()
            .map(Locator::new)
            .transpose()
            .map_err(ControllerError::registry)?,
        state,
        failed_confirmations: u32::try_from(raw.failed_confirmations)
            .map_err(ControllerError::registry)?,
        deadline_monotonic_ms: from_sql(raw.deadline_monotonic_ms),
        boot_identity: BootIdentity(
            <[u8; 32]>::try_from(raw.boot_identity.as_slice())
                .map_err(|_| ControllerError::registry("a boot identity is 32 bytes"))?,
        ),
        refused_for: raw
            .refused_for_device
            .as_deref()
            .map(|bytes| uuid(Some(bytes)).map(DeviceId::new))
            .transpose()?,
    })
}

/// Reads one invitation row. A row this build cannot read is refused with its table and the
/// invitation its key column names, so the row can be found and removed.
fn decode_row(raw: RawRow) -> Result<InvitationRow> {
    let named = uuid(Some(raw.invitation_id.as_slice()))?;
    decode_terms(raw).map_err(|error| {
        unreadable_row(
            format_args!("pairing_invitations row of invitation {named}"),
            error,
        )
    })
}

fn decode_terms(raw: RawRow) -> Result<InvitationRow> {
    let record = decode_record(&raw)?;
    Ok(InvitationRow {
        record,
        terms: IssueTerms {
            mode: from_text(&raw.mode)?,
            rendezvous_origin: raw
                .rendezvous_origin
                .as_deref()
                .map(RendezvousOrigin::new)
                .transpose()
                .map_err(ControllerError::registry)?,
            grant_kind: from_text(&raw.grant_kind)?,
            proposed_grant: decode(&raw.proposed_grant)?,
            issuing_actor: ActorId::new(raw.issuing_actor).map_err(ControllerError::registry)?,
            issuing_ingress: from_text(&raw.issuing_ingress)?,
            issued_at_ms: TimestampMs::new(from_sql(raw.issued_at_ms)),
        },
        confirmation_id: ConfirmationId::new(uuid(Some(&raw.confirmation_id))?),
    })
}

fn insert_invitation(
    connection: &Connection,
    record: &InvitationRecord,
    terms: &IssueTerms,
    issued_under: &OwnerConfirmationProof,
) -> Result<()> {
    let StateColumns {
        state,
        locked,
        reason,
    } = state_columns(record.state)?;
    connection
        .execute(
            "INSERT INTO pairing_invitations (
                 invitation_id, mode, locator, rendezvous_origin, state, locked_attempt,
                 consumed_reason, failed_confirmations, deadline_monotonic_ms, boot_identity,
                 grant_kind, proposed_grant, issuing_actor, issuing_ingress, issued_at_ms,
                 confirmation_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                record.invitation_id.get().as_bytes().as_slice(),
                text_of(&terms.mode)?,
                record.locator.as_ref().map(Locator::as_str),
                terms
                    .rendezvous_origin
                    .as_ref()
                    .map(RendezvousOrigin::as_str),
                state,
                locked,
                reason,
                i64::from(record.failed_confirmations),
                to_sql(record.deadline_monotonic_ms),
                record.boot_identity.0.as_slice(),
                text_of(&terms.grant_kind)?,
                encode(&terms.proposed_grant)?,
                terms.issuing_actor.as_str(),
                text_of(&terms.issuing_ingress)?,
                to_sql(terms.issued_at_ms.get()),
                issued_under
                    .request
                    .confirmation_id
                    .get()
                    .as_bytes()
                    .as_slice(),
            ],
        )
        .map(|_| ())
        .map_err(|error| match error {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                ControllerError::registry("that invitation already exists")
            }
            other => ControllerError::registry(other),
        })
}

fn write_record(connection: &Connection, record: &InvitationRecord) -> Result<()> {
    let StateColumns {
        state,
        locked,
        reason,
    } = state_columns(record.state)?;
    let changed = connection
        .execute(
            "UPDATE pairing_invitations
             SET locator = ?2, state = ?3, locked_attempt = ?4, consumed_reason = ?5,
                 failed_confirmations = ?6, deadline_monotonic_ms = ?7, boot_identity = ?8,
                 refused_for_device = ?9
             WHERE invitation_id = ?1",
            params![
                record.invitation_id.get().as_bytes().as_slice(),
                record.locator.as_ref().map(Locator::as_str),
                state,
                locked,
                reason,
                i64::from(record.failed_confirmations),
                to_sql(record.deadline_monotonic_ms),
                record.boot_identity.0.as_slice(),
                record
                    .refused_for
                    .map(|device| device.get().as_bytes().to_vec()),
            ],
        )
        .map_err(ControllerError::registry)?;
    if changed != 1 {
        return Err(ControllerError::registry("that invitation has no record"));
    }
    Ok(())
}

/// An invitation state as its three columns hold it.
struct StateColumns {
    state: &'static str,
    locked: Option<Vec<u8>>,
    reason: Option<String>,
}

fn state_columns(state: InvitationState) -> Result<StateColumns> {
    let (state, locked, reason) = match state {
        InvitationState::Open => ("open", None, None),
        InvitationState::Locked { attempt_id } => {
            ("locked", Some(attempt_id.get().as_bytes().to_vec()), None)
        }
        InvitationState::Committed => ("committed", None, None),
        InvitationState::Consumed { reason } => ("consumed", None, Some(text_of(&reason)?)),
    };
    Ok(StateColumns {
        state,
        locked,
        reason,
    })
}

fn reason_from(text: Option<&str>) -> Result<PairingConsumedReason> {
    let text =
        text.ok_or_else(|| ControllerError::registry("a consumed invitation has a reason"))?;
    from_text(text)
}

/// Returns the snake-case name serde gives a unit variant, which is how the enums are stored.
fn text_of<T: Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value).map_err(ControllerError::registry)? {
        serde_json::Value::String(text) => Ok(text),
        other => Err(ControllerError::registry(format!(
            "{other} is not stored as a name"
        ))),
    }
}

fn from_text<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .map_err(|_| ControllerError::registry(format!("{text:?} is not a name this host stores")))
}

pub(super) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    kr_cbor::to_canonical_vec(value).map_err(ControllerError::registry)
}

fn decode<T: Serialize + serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    kr_cbor::from_canonical_slice(bytes, &kr_cbor::Limits::DEFAULT)
        .map_err(ControllerError::registry)
}

fn uuid(bytes: Option<&[u8]>) -> Result<Uuid> {
    let bytes = bytes.ok_or_else(|| ControllerError::registry("an identifier is missing"))?;
    Ok(Uuid::from_bytes(<[u8; 16]>::try_from(bytes).map_err(
        |_| ControllerError::registry("an identifier is 16 bytes"),
    )?))
}

/// SQLite integers are signed. Every value stored here is a millisecond count or a counter well
/// below `i64::MAX`, and saturating keeps an impossible one impossible rather than negative.
pub(super) fn to_sql(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(super) fn from_sql(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// Returns true when a store error is the store's own decision not to write, rather than a
/// failure.
///
/// Every error raised inside a transaction rolls it back, so nothing was written either way. What
/// differs is what kr-pairing may conclude: a refusal (the mutation's admission lapsed, the
/// confirmation's signer is no longer an owner device, a host with no owner refusing anything but
/// its first owner, a confirmation already spent) is a decision, and the invitation serves its
/// next step; a failure is a write whose outcome nobody knows, and kr-pairing fences the invitation
/// for it.
const fn is_refusal(error: &ControllerError) -> bool {
    matches!(
        error,
        ControllerError::PermissionDenied { .. }
            | ControllerError::WindowExpired { .. }
            | ControllerError::Refused { .. }
    )
}

/// Returns kr-pairing's view of a store error, under the code the host reports it with.
///
/// A confirmation whose authority lapsed before its effect committed is refused as what it is,
/// so the caller is told to confirm again rather than that storage failed.
fn store_error(error: ControllerError) -> kr_pairing::PairingError {
    if !is_refusal(&error) {
        return kr_pairing::PairingError::Store {
            reason: error.to_string(),
        };
    }
    if error.code() == ErrorCode::OwnerConfirmationRequired {
        return kr_pairing::PairingError::OwnerConfirmationRequired;
    }
    kr_pairing::PairingError::Refused {
        code: error.code(),
        reason: error.to_string(),
    }
}

/// Returns what a conditional write that wrote nothing reports: a refusal, or a failure.
fn unwritten(error: ControllerError) -> kr_pairing::Result<TransitionOutcome> {
    if is_refusal(&error) {
        Ok(TransitionOutcome::Refused(store_error(error)))
    } else {
        Err(store_error(error))
    }
}

/// Converts kr-pairing's own store failure back into the daemon's.
#[must_use]
pub fn from_store_failure(error: &kr_pairing::PairingError) -> ControllerError {
    ControllerError::registry(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_is_shown_as_the_command_line_shows_it() {
        assert_eq!(utc_moment(1_767_225_600_000), "2026-01-01 00:00:00 UTC");
        assert_eq!(
            utc_moment(1_767_312_000_000 + 3_723_000),
            "2026-01-02 01:02:03 UTC"
        );
        // A leap day, and the last second of a year.
        assert_eq!(utc_moment(1_709_251_199_000), "2024-02-29 23:59:59 UTC");
        assert_eq!(utc_moment(1_798_761_599_000), "2026-12-31 23:59:59 UTC");
    }

    #[test]
    fn a_consumed_reason_is_stored_under_its_protocol_name() {
        assert_eq!(
            text_of(&PairingConsumedReason::HostRestarted).expect("a name"),
            "host_restarted"
        );
        assert_eq!(
            from_text::<PairingConsumedReason>("attempts_exhausted").expect("a reason"),
            PairingConsumedReason::AttemptsExhausted
        );
        assert_eq!(
            text_of(&PairingConsumedReason::EndpointPaired).expect("a name"),
            "endpoint_paired"
        );
        assert!(from_text::<PairingConsumedReason>("forgotten").is_err());
        assert_eq!(
            text_of(&ActorIngress::LocalIpc).expect("a name"),
            "local_ipc"
        );
        assert_eq!(text_of(&InviteModeKind::Code).expect("a name"), "code");
        assert_eq!(
            text_of(&ConfirmationChannel::LocalBootstrapTerminal).expect("a name"),
            ConfirmationChannel::LocalBootstrapTerminal.as_str()
        );
    }
}
