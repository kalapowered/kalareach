//! The host's enrolled presence signers.
//!
//! One table in the daemon's registry database, `presence_signers`, made beside the pairing tables
//! by [`super::invitations::prepare`]. A row is a security key the owner enrolled: the key as it was
//! declared, the confirmation that enrolled it, the key's assertion that it was present at the
//! enrolment, and when that was. The registry's version stands for the table, its index and the
//! column that binds an owner confirmation's answer to the signer row that gave it.
//!
//! # One live row for a key, and a tombstone for every other
//!
//! A key has at most one row that has not ended, and the table holds that itself: a unique index
//! over the key's identifier, for the rows whose `removed_at_ms` is empty. Removing a signer sets
//! `removed_at_ms` and `removed_by` and keeps the row. Enrolling the same key again makes a new row
//! under a new signer identifier and leaves the ended one as it is, so an ended row's identifier
//! never stands again, whoever enrols that key afterwards. The column that will name a signer row
//! on an owner confirmation exists, and nothing writes or reads it yet.

use std::sync::Arc;

use kr_protocol::confirmation::PresenceSignerView;
use kr_protocol::ids::{ActorId, ConfirmationId, PresenceSignerId};
use kr_protocol::pairing::{
    PresenceApplication, PresenceAssertion, PresenceSignerDeclaration, PresenceSignerLabel,
    SecurityKeyAlgorithm,
};
use kr_protocol::scalars::{AuthorisationKey, KeyId, TimestampMs, Uuid};
use rusqlite::{Connection, OptionalExtension as _, params};

use super::devices::{DeviceDirectory, unreadable_row};
use super::invitations::{encode, from_sql, to_sql};
use crate::error::{ControllerError, Result};

/// A signer to enrol.
#[derive(Clone, Copy, Debug)]
pub struct NewSigner<'a> {
    /// The identifier the new signer is given.
    pub signer_id: PresenceSignerId,
    /// The key, as the owner declared it.
    pub declaration: &'a PresenceSignerDeclaration,
    /// The confirmation that enrolled it. One confirmation enrols one signer.
    pub enrolling_confirmation_id: ConfirmationId,
    /// The key's proof that it was present at the enrolment.
    pub assertion: &'a PresenceAssertion,
    /// When it was enrolled.
    pub enrolled_at: TimestampMs,
}

/// What an enrolment did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enrolled {
    /// The key was enrolled as the signer given.
    New,
    /// The key already has a signer that stands, which is this one, and nothing was written.
    AlreadyLive(PresenceSignerId),
}

/// What a removal did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The signer stood and no longer does.
    Removed,
    /// No signer of that identifier stands: it never did, or it was removed before.
    NotLive,
}

/// The host's presence signers, read and written through the registry database's one connection.
#[derive(Clone, Debug)]
pub struct SignerRows {
    directory: Arc<DeviceDirectory>,
}

impl SignerRows {
    /// Opens the signers in `directory`'s database. [`super::invitations::prepare`] must have run.
    #[must_use]
    pub fn new(directory: Arc<DeviceDirectory>) -> Self {
        Self { directory }
    }

    /// Enrols a signer in a transaction of its own.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be written, including when `signer` reuses a
    /// signer identifier or the confirmation of an earlier enrolment.
    pub fn enrol(&self, signer: &NewSigner<'_>) -> Result<Enrolled> {
        self.directory
            .transaction(|transaction| enrol_in(transaction, signer))
    }

    /// Removes the signer `signer_id` in a transaction of its own. The row stays, ended.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be written.
    pub fn remove(
        &self,
        signer_id: PresenceSignerId,
        by: &ActorId,
        at: TimestampMs,
    ) -> Result<Removal> {
        self.directory
            .transaction(|transaction| remove_in(transaction, signer_id, by, at))
    }

    /// Returns the signers that stand, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a registry error when a row cannot be read.
    pub fn list(&self) -> Result<Vec<PresenceSignerView>> {
        self.directory
            .with(|connection| live_rows(connection, None))?
            .iter()
            .map(decode)
            .collect()
    }

    /// Returns the signer `signer_id` while it stands.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the row cannot be read.
    pub fn live(&self, signer_id: PresenceSignerId) -> Result<Option<PresenceSignerView>> {
        self.directory
            .with(|connection| live_rows(connection, Some(signer_id)))?
            .first()
            .map(decode)
            .transpose()
    }
}

/// Enrols `signer` on `connection`, which the caller holds inside its transaction.
///
/// A key that already has a live row is not written again, and the answer names that row.
pub(crate) fn enrol_in(connection: &Connection, signer: &NewSigner<'_>) -> Result<Enrolled> {
    let key_id = signer.declaration.key_id();
    let standing: Option<Vec<u8>> = connection
        .query_row(
            "SELECT signer_id FROM presence_signers WHERE key_id = ?1 AND removed_at_ms IS NULL",
            params![key_id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(ControllerError::registry)?;
    if let Some(standing) = standing {
        return Ok(Enrolled::AlreadyLive(PresenceSignerId::new(
            Uuid::from_bytes(array(&standing, "a signer identifier is 16 bytes")?),
        )));
    }
    connection
        .execute(
            "INSERT INTO presence_signers
                 (signer_id, key_id, algorithm, public_key, application, label,
                  enrolling_confirmation_id, enrol_assertion, enrolled_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                signer.signer_id.get().as_bytes().as_slice(),
                key_id.as_bytes().as_slice(),
                signer.declaration.algorithm.as_str(),
                signer.declaration.public_key.as_bytes().as_slice(),
                signer.declaration.application.as_str(),
                signer.declaration.label.as_str(),
                signer.enrolling_confirmation_id.get().as_bytes().as_slice(),
                encode(signer.assertion)?,
                to_sql(signer.enrolled_at.get()),
            ],
        )
        .map_err(ControllerError::registry)?;
    Ok(Enrolled::New)
}

/// Ends the signer `signer_id` on `connection`, which the caller holds inside its transaction.
pub(crate) fn remove_in(
    connection: &Connection,
    signer_id: PresenceSignerId,
    by: &ActorId,
    at: TimestampMs,
) -> Result<Removal> {
    let ended = connection
        .execute(
            "UPDATE presence_signers SET removed_at_ms = ?2, removed_by = ?3
             WHERE signer_id = ?1 AND removed_at_ms IS NULL",
            params![
                signer_id.get().as_bytes().as_slice(),
                to_sql(at.get()),
                by.as_str(),
            ],
        )
        .map_err(ControllerError::registry)?;
    Ok(if ended == 0 {
        Removal::NotLive
    } else {
        Removal::Removed
    })
}

/// One row as the table holds it, before it is read as a signer.
struct RawRow {
    signer_id: Vec<u8>,
    key_id: Vec<u8>,
    algorithm: String,
    public_key: Vec<u8>,
    application: String,
    label: String,
    enrolled_at_ms: i64,
}

/// The rows that stand, oldest first: every one, or the one named.
fn live_rows(
    connection: &Connection,
    only: Option<PresenceSignerId>,
) -> rusqlite::Result<Vec<RawRow>> {
    let mut statement = connection.prepare(
        "SELECT signer_id, key_id, algorithm, public_key, application, label, enrolled_at_ms
         FROM presence_signers
         WHERE removed_at_ms IS NULL AND (?1 IS NULL OR signer_id = ?1)
         ORDER BY enrolled_at_ms, rowid",
    )?;
    let only = only.map(|signer_id| signer_id.get().as_bytes().to_vec());
    statement
        .query_map(params![only], |row| {
            Ok(RawRow {
                signer_id: row.get(0)?,
                key_id: row.get(1)?,
                algorithm: row.get(2)?,
                public_key: row.get(3)?,
                application: row.get(4)?,
                label: row.get(5)?,
                enrolled_at_ms: row.get(6)?,
            })
        })?
        .collect()
}

fn array<const N: usize>(bytes: &[u8], what: &'static str) -> Result<[u8; N]> {
    <[u8; N]>::try_from(bytes).map_err(|_| ControllerError::registry(what))
}

/// Reads a row as the signer it holds. A row whose key identifier is not the one its declaration
/// derives is refused: the index over that identifier is only as good as it.
fn decode(raw: &RawRow) -> Result<PresenceSignerView> {
    let signer_id = Uuid::from_bytes(array(&raw.signer_id, "a signer identifier is 16 bytes")?);
    read(raw, signer_id).map_err(|error| {
        unreadable_row(
            format_args!("presence_signers row of signer {signer_id}"),
            error,
        )
    })
}

fn read(raw: &RawRow, signer_id: Uuid) -> Result<PresenceSignerView> {
    if raw.algorithm != SecurityKeyAlgorithm::SkSshEd25519.as_str() {
        return Err(ControllerError::registry(format!(
            "{:?} is not a key algorithm this host stores",
            raw.algorithm
        )));
    }
    let declaration = PresenceSignerDeclaration {
        algorithm: SecurityKeyAlgorithm::SkSshEd25519,
        public_key: AuthorisationKey::from_bytes(array(
            &raw.public_key,
            "a signer's public key is 32 bytes",
        )?),
        application: PresenceApplication::new(raw.application.clone())
            .map_err(ControllerError::registry)?,
        label: PresenceSignerLabel::new(raw.label.clone()).map_err(ControllerError::registry)?,
    };
    let key_id = KeyId::from_bytes(array(&raw.key_id, "a key identifier is 32 bytes")?);
    if declaration.key_id() != key_id {
        return Err(ControllerError::registry(
            "the key identifier is not the one the key derives",
        ));
    }
    Ok(PresenceSignerView {
        signer_id: PresenceSignerId::new(signer_id),
        key_id,
        declaration,
        enrolled_at_ms: TimestampMs::new(from_sql(raw.enrolled_at_ms)),
    })
}
