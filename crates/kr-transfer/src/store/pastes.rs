//! The journal's record of pastes: the claim of one binding for a paste of its file's path into a
//! terminal, and what the paste came to.
//!
//! A claim is one transaction: the record of the paste, the binding that becomes `inserting`, the
//! read grant over the one file and the draft's revision. A settlement is one transaction too, and
//! it keeps the record: a binding that a paste removed leaves nothing else to answer a repeat of its
//! report from.

use kr_protocol::ids::{ActorId, DraftId, DraftRevision, GrantId, SessionId, TransferId};
use kr_protocol::insertion::PasteSettlement;
use kr_protocol::paste::{
    InputPasteReadParams, InputPasteReadResult, PasteAction, PasteFile, PasteProof,
};
use kr_protocol::scalars::{Digest256, TimestampMs, Uuid};
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::transfer::{DraftState, InsertionMethod, InsertionState, UploadState};
use rusqlite::{OptionalExtension as _, Transaction, params};

use super::{
    BindingRow, GrantRow, Store, as_i64, digest_column, from_i64, record_event,
    refuse_ended_session, timestamp, uuid_column, uuid_sql,
};
use crate::error::{Result, TransferError};

/// What the journal knows of a paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteRecord {
    /// The claim was made and nothing says how the paste ended.
    Claimed,
    /// The terminal took the whole batch.
    Pasted,
    /// Nothing was dispatched: the worker gave up before the write.
    Restored,
    /// The write was refused inside the boundary, and the refusal proves that nothing was written.
    Refused,
    /// The batch was cut after its first byte, or nothing says what became of it.
    Unknown,
    /// The paste was settled under privacy mode: that it was settled, and nothing of how.
    Withheld,
}

impl PasteRecord {
    /// The stable stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Pasted => "pasted",
            Self::Restored => "restored",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
            Self::Withheld => "withheld",
        }
    }

    /// Parses a stored word.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "claimed" => Some(Self::Claimed),
            "pasted" => Some(Self::Pasted),
            "restored" => Some(Self::Restored),
            "refused" => Some(Self::Refused),
            "unknown" => Some(Self::Unknown),
            "withheld" => Some(Self::Withheld),
            _ => None,
        }
    }
}

/// One paste's record, kept under the actor and the action it was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteRow {
    /// The actor the action is for.
    pub actor_id: ActorId,
    /// The action.
    pub action_id: Uuid,
    /// The session whose worker claimed it.
    pub session_id: SessionId,
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// The binding's attempt the claim was made for.
    pub attempt: i64,
    /// The guards carried from the tap. A legacy row has neither.
    pub shown_revision: Option<DraftRevision>,
    /// The immutable revision at which the selected transfer was bound.
    pub binding_occurrence: Option<DraftRevision>,
    /// Present only for an unredacted successful paste that recorded the warning.
    pub open_request: Option<bool>,
    /// The digest of the action's payload.
    pub payload_digest: Digest256,
    /// The product of the program in front when the claim was made, or nothing for a record that
    /// was settled under privacy mode.
    pub product: String,
    /// The foreground process group when the claim was made, or nought for a record that was
    /// settled under privacy mode.
    pub foreground_group: u64,
    /// What became of it.
    pub record: PasteRecord,
    /// The draft's revision once the settlement was committed, for a record that is settled with a
    /// result.
    pub draft_revision: Option<DraftRevision>,
    /// When the record was last written.
    pub recorded_at_ms: TimestampMs,
}

impl Store {
    /// Reads the record of the paste that `actor_id` made under `action_id`.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn paste(&self, actor_id: &ActorId, action_id: Uuid) -> Result<Option<PasteRow>> {
        self.connection
            .query_row(
                "SELECT session_id, draft_id, transfer_id, attempt, payload_digest, product,
                        foreground_group, outcome, draft_revision, recorded_at_ms,
                        shown_revision, binding_occurrence, open_request
                   FROM paste_settlements WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), uuid_sql(action_id)],
                |row| {
                    let outcome: String = row.get(7)?;
                    let record = PasteRecord::parse(&outcome).ok_or_else(|| {
                        rusqlite::Error::FromSqlConversionFailure(
                            7,
                            rusqlite::types::Type::Text,
                            format!("{outcome} is not a record of a paste").into(),
                        )
                    })?;
                    Ok(PasteRow {
                        actor_id: actor_id.clone(),
                        action_id,
                        session_id: SessionId::new(uuid_column(row, 0)?),
                        draft_id: DraftId::new(uuid_column(row, 1)?),
                        transfer_id: TransferId::new(uuid_column(row, 2)?),
                        attempt: row.get(3)?,
                        payload_digest: digest_column(row, 4)?,
                        product: row.get(5)?,
                        foreground_group: from_i64(row.get(6)?),
                        record,
                        draft_revision: row
                            .get::<_, Option<i64>>(8)?
                            .map(|revision| DraftRevision::new(from_i64(revision))),
                        recorded_at_ms: timestamp(row.get(9)?),
                        shown_revision: super::occurrence(row.get(10)?),
                        binding_occurrence: super::occurrence(row.get(11)?),
                        open_request: match row.get::<_, Option<i64>>(12)? {
                            Some(0) => Some(false),
                            Some(1) => Some(true),
                            _ => None,
                        },
                    })
                },
            )
            .optional()
            .map_err(TransferError::store)
    }

    /// Claims one binding for a paste: writes the record of `row`, `binding` as it becomes, the
    /// read `grant` over the file and the draft's next revision, in one transaction. Returns the
    /// draft's revision after the claim, or `None` when the draft is no longer at `expected`.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] when the action holds a record already,
    /// [`TransferError::SessionEnded`] when the session of the draft has ended, and
    /// [`TransferError::StoreUnavailable`] when the write fails. Nothing is written then.
    pub fn claim_paste(
        &mut self,
        row: &PasteRow,
        binding: &BindingRow,
        expected: DraftRevision,
        grant: &GrantRow,
    ) -> Result<Option<DraftRevision>> {
        let environment = self.environment_id;
        let transaction = self.begin()?;
        // A fact read before this transaction cannot authorise a later occurrence.
        let view = snapshot(
            &transaction,
            environment,
            &row.actor_id,
            row.session_id,
            row.draft_id,
            row.recorded_at_ms,
        )?;
        if row.shown_revision != Some(expected)
            || view.revision != expected
            || row.binding_occurrence.is_none()
            || binding.binding_occurrence != row.binding_occurrence
            || row.draft_id != binding.draft_id
            || row.transfer_id != binding.transfer_id
            || row.attempt != binding.ordinal
            || !view.files.iter().any(|file| {
                file.transfer_id == row.transfer_id
                    && file.eligible
                    && file.binding_occurrence.0 == row.binding_occurrence
            })
        {
            return Err(TransferError::DraftConflict {
                detail: "the selected binding or draft changed before the claim".to_owned(),
            });
        }
        let written = transaction
            .execute(
                "INSERT INTO paste_settlements
                     (actor_id, action_id, session_id, draft_id, transfer_id, attempt,
                      payload_digest, product, foreground_group, outcome, draft_revision,
                      recorded_at_ms, shown_revision, binding_occurrence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12, ?13)
                 ON CONFLICT (actor_id, action_id) DO NOTHING",
                params![
                    row.actor_id.as_str(),
                    uuid_sql(row.action_id),
                    uuid_sql(row.session_id.get()),
                    uuid_sql(row.draft_id.get()),
                    uuid_sql(row.transfer_id.get()),
                    row.attempt,
                    row.payload_digest.as_bytes().as_slice(),
                    row.product,
                    as_i64(row.foreground_group),
                    PasteRecord::Claimed.as_str(),
                    as_i64(row.recorded_at_ms.get()),
                    as_i64(expected.get()),
                    row.binding_occurrence.map(|v| as_i64(v.get())),
                ],
            )
            .map_err(TransferError::store)?;
        if written == 0 {
            return Err(TransferError::DraftConflict {
                detail: "this action holds a claim already".to_owned(),
            });
        }
        let Some(revision) = Self::bind_in(
            &transaction,
            binding,
            expected,
            Some(grant),
            None,
            None,
            None,
        )?
        else {
            return Ok(None);
        };
        transaction.commit().map_err(TransferError::store)?;
        Ok(Some(revision))
    }

    /// Settles a claimed paste as `record` (`Pasted`, `Restored`, `Refused` or `Unknown`), in one
    /// transaction with what it does to the binding. `binding` is the binding as the claim left it.
    /// Returns the draft's revision after the settlement, or `None` when the draft is no longer at
    /// `expected`.
    ///
    /// A paste that was made removes the binding, revokes both grants of the file and keeps the
    /// record. One that was not made puts the binding back as `recorded`, with the claim cleared and
    /// its grant revoked, and one that may have been made leaves the binding `unknown`. Under
    /// `withheld` the record keeps that it was settled and nothing of how: no outcome, no product and
    /// no group.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] when the record is not a claimed one,
    /// [`TransferError::SessionEnded`] when the session of the draft has ended, and
    /// [`TransferError::StoreUnavailable`] when the write fails. Nothing is written then.
    pub fn settle_paste(
        &mut self,
        row: &PasteRow,
        binding: &BindingRow,
        outcome: PasteSettlement,
        expected: DraftRevision,
        at_ms: TimestampMs,
        withheld: bool,
    ) -> Result<Option<DraftRevision>> {
        let record = PasteRecord::from(outcome);
        let open_request = (!withheld && record == PasteRecord::Pasted)
            .then_some(outcome == PasteSettlement::PastedWithOpenRequest);
        let revision = super::next_revision(expected)?;
        if row.binding_occurrence.is_none() || row.binding_occurrence != binding.binding_occurrence
        {
            return Err(TransferError::DraftConflict {
                detail: "the paste binding is unproven".to_owned(),
            });
        }
        let transaction = self.begin()?;
        refuse_ended_session(&transaction, row.draft_id, Some(row.transfer_id), None)?;
        let changed = transaction
            .execute(
                "UPDATE drafts SET revision = revision + 1, updated_at_ms = ?3
                 WHERE draft_id = ?1 AND revision = ?2",
                params![
                    uuid_sql(row.draft_id.get()),
                    as_i64(expected.get()),
                    as_i64(at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(None);
        }

        let matches = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM draft_attachments
               WHERE draft_id = ?1 AND transfer_id = ?2 AND binding_occurrence = ?3
                 AND ordinal = ?4 AND claimed_by = ?5 AND state = ?6 AND claim_grant = ?7)",
                params![
                    uuid_sql(row.draft_id.get()),
                    uuid_sql(row.transfer_id.get()),
                    row.binding_occurrence.map(|v| as_i64(v.get())),
                    row.attempt,
                    binding.claimed_by,
                    InsertionState::Inserting.as_str(),
                    binding.claim_grant.map(|value| uuid_sql(value.get()))
                ],
                |record| record.get::<_, bool>(0),
            )
            .map_err(TransferError::store)?;
        if !matches {
            return Err(TransferError::DraftConflict {
                detail: "the claimed binding no longer stands".to_owned(),
            });
        }
        // The claim's grant never outlives the claim.
        revoke(&transaction, binding.claim_grant)?;
        match record {
            PasteRecord::Pasted => {
                // The file's own grant, which the draft showed, goes with its binding.
                revoke(&transaction, binding.grant_id)?;
                transaction
                    .execute(
                        "DELETE FROM draft_attachments WHERE draft_id = ?1 AND transfer_id = ?2",
                        params![
                            uuid_sql(row.draft_id.get()),
                            uuid_sql(row.transfer_id.get())
                        ],
                    )
                    .map_err(TransferError::store)?;
            }
            _ => {
                let state = if record == PasteRecord::Unknown {
                    InsertionState::Unknown
                } else {
                    InsertionState::Recorded
                };
                transaction
                    .execute(
                        "UPDATE draft_attachments
                            SET state = ?3, upstream_evidence = NULL, failure_detail = NULL,
                                claimed_by = NULL, claim_grant = NULL, bound_at_ms = ?4
                          WHERE draft_id = ?1 AND transfer_id = ?2",
                        params![
                            uuid_sql(row.draft_id.get()),
                            uuid_sql(row.transfer_id.get()),
                            state.as_str(),
                            as_i64(at_ms.get()),
                        ],
                    )
                    .map_err(TransferError::store)?;
            }
        }
        let (kept, product, group) = if withheld {
            (PasteRecord::Withheld, "", 0)
        } else {
            (record, row.product.as_str(), as_i64(row.foreground_group))
        };
        let settled = transaction
            .execute(
                "UPDATE paste_settlements
                    SET outcome = ?3, product = ?4, foreground_group = ?5, draft_revision = ?6,
                        recorded_at_ms = ?7, open_request = ?9
                  WHERE actor_id = ?1 AND action_id = ?2 AND outcome = ?8
                    AND draft_id = ?10 AND transfer_id = ?11 AND binding_occurrence = ?12
                    AND payload_digest = ?13 AND shown_revision = ?14 AND attempt = ?15 AND session_id = ?16",
                params![
                    row.actor_id.as_str(),
                    uuid_sql(row.action_id),
                    kept.as_str(),
                    product,
                    group,
                    as_i64(revision.get()),
                    as_i64(at_ms.get()),
                    PasteRecord::Claimed.as_str(),
                    open_request,uuid_sql(row.draft_id.get()),uuid_sql(row.transfer_id.get()),
                    row.binding_occurrence.map(|v|as_i64(v.get())),row.payload_digest.as_bytes().as_slice(),
                    row.shown_revision.map(|v|as_i64(v.get())),row.attempt,uuid_sql(row.session_id.get()),
                ],
            )
            .map_err(TransferError::store)?;
        if settled != 1 {
            return Err(TransferError::DraftConflict {
                detail: "this paste was settled already".to_owned(),
            });
        }
        record_event(
            &transaction,
            &format!(
                "draft.attachment.{}",
                match record {
                    PasteRecord::Pasted => "pasted",
                    PasteRecord::Unknown => "unknown",
                    _ => "recorded",
                }
            ),
            &row.draft_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(Some(revision))
    }
}

/// Revokes the read grant `grant`, when there is one.
fn revoke(transaction: &Transaction<'_>, grant: Option<GrantId>) -> Result<()> {
    if let Some(grant) = grant {
        transaction
            .execute(
                "UPDATE grants SET revoked = 1 WHERE grant_id = ?1",
                params![uuid_sql(grant.get())],
            )
            .map_err(TransferError::store)?;
    }
    Ok(())
}

impl From<PasteSettlement> for PasteRecord {
    fn from(outcome: PasteSettlement) -> Self {
        match outcome {
            PasteSettlement::Pasted | PasteSettlement::PastedWithOpenRequest => Self::Pasted,
            PasteSettlement::Restored => Self::Restored,
            PasteSettlement::Refused => Self::Refused,
            PasteSettlement::Unknown => Self::Unknown,
        }
    }
}

fn snapshot(
    tx: &Transaction<'_>,
    environment: kr_protocol::ids::EnvironmentId,
    actor: &ActorId,
    session_id: SessionId,
    draft_id: DraftId,
    now: TimestampMs,
) -> Result<InputPasteReadResult> {
    let key = uuid_sql(draft_id.get());
    let (application,state,revision,sent)=tx.query_row(
        "SELECT application_instance_id, state, revision,
                EXISTS(SELECT 1 FROM draft_prompts WHERE draft_id = ?1)
           FROM drafts WHERE draft_id = ?1 AND environment_id = ?2 AND actor_id = ?3 AND session_id = ?4",
        params![key,uuid_sql(environment.get()),actor.as_str(),uuid_sql(session_id.get())],
        |row|Ok((super::optional_uuid(row,0)?.map(kr_protocol::ids::ApplicationInstanceId::new),
            super::text_column(row,1,DraftState::parse)?,DraftRevision::new(from_i64(row.get(2)?)),row.get::<_,bool>(3)?)),
    ).optional().map_err(TransferError::store)?.ok_or_else(||TransferError::UnknownDraft{draft:draft_id.to_string()})?;
    let open = state == DraftState::Open
        && !sent
        && revision.get() < i64::MAX as u64 - 1
        && !super::session_has_ended(tx, draft_id, None, Some(session_id))?;
    // A missing upload cannot silently remove a file from the list. Read only review metadata.
    let mut files = tx
        .prepare(
            "SELECT b.transfer_id, u.original_file_name, u.declared_byte_len, b.binding_occurrence,
                b.state, b.insertion_method = ?2 AND b.ordinal >= 0 AND b.claimed_by IS NULL
                AND b.claim_grant IS NULL AND u.state = ?3 AND u.session_id = ?4
                AND (u.submitted_at_ms IS NOT NULL OR u.expires_at_ms > ?5)
           FROM draft_attachments AS b LEFT JOIN uploads AS u ON u.transfer_id = b.transfer_id
                AND u.actor_id = ?6 AND u.environment_id = ?7
          WHERE b.draft_id = ?1 ORDER BY b.ordinal",
        )
        .map_err(TransferError::store)?;
    let rows = files
        .query_map(
            params![
                key,
                InsertionMethod::ManualTerminalWorkflow.as_str(),
                UploadState::Published.as_str(),
                uuid_sql(session_id.get()),
                as_i64(now.get()),
                actor.as_str(),
                uuid_sql(environment.get())
            ],
            |row| {
                let occurrence = super::occurrence(row.get(3)?).filter(|value| *value <= revision);
                let state = super::text_column(row, 4, InsertionState::parse)?;
                Ok(PasteFile {
                    transfer_id: TransferId::new(uuid_column(row, 0)?),
                    original_file_name: row.get(1)?,
                    byte_len: U64::new(from_i64(row.get(2)?)),
                    binding_occurrence: Nullable(occurrence),
                    state,
                    eligible: open
                        && occurrence.is_some()
                        && state == InsertionState::Recorded
                        && row.get::<_, bool>(5)?,
                })
            },
        )
        .map_err(TransferError::store)?;
    let files = rows
        .collect::<std::result::Result<_, _>>()
        .map_err(TransferError::store)?;
    Ok(InputPasteReadResult {
        session_id,
        draft_id,
        environment_id: environment,
        application_instance_id: Nullable(application),
        state,
        revision,
        files,
        settlement: Nullable::null(),
    })
}

impl PasteRow {
    // A historical or withheld row cannot establish an outcome, even if the ID matches.
    fn proof(&self, action: &PasteAction, view: &InputPasteReadResult) -> Option<PasteProof> {
        if self.action_id != action.action_id.get()
            || self.session_id != view.session_id
            || self.draft_id != view.draft_id
            || self.transfer_id != action.transfer_id
            || self.payload_digest != action.payload_digest
            || self.shown_revision != Some(action.shown_revision)
            || self.binding_occurrence != Some(action.binding_occurrence)
            || action.binding_occurrence > action.shown_revision
        {
            return None;
        }
        let revision = self.draft_revision?;
        if revision > view.revision
            || revision.get() < action.shown_revision.get().checked_add(2)?
        {
            return None;
        }
        let settlement = match (self.record, self.open_request) {
            (PasteRecord::Pasted, Some(open)) => {
                if view.files.iter().any(|file| {
                    file.transfer_id == action.transfer_id
                        && file.binding_occurrence.0 == self.binding_occurrence
                }) {
                    return None;
                }
                if open {
                    PasteSettlement::PastedWithOpenRequest
                } else {
                    PasteSettlement::Pasted
                }
            }
            (PasteRecord::Restored, None) => PasteSettlement::Restored,
            (PasteRecord::Refused, None) => PasteSettlement::Refused,
            (PasteRecord::Unknown, None) => PasteSettlement::Unknown,
            _ => return None,
        };
        Some(PasteProof {
            action: action.clone(),
            settlement,
            draft_revision: revision,
        })
    }
}

impl Store {
    pub(crate) fn paste_read(
        &self,
        actor: &ActorId,
        params: &InputPasteReadParams,
        now: TimestampMs,
    ) -> Result<InputPasteReadResult> {
        // All reads on this connection see the snapshot that supplied the draft revision.
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(TransferError::store)?;
        let mut view = snapshot(
            &tx,
            self.environment_id,
            actor,
            params.session_id,
            params.draft_id,
            now,
        )?;
        if self.noting()? != super::Noting::Done {
            for file in &mut view.files {
                file.eligible = false;
            }
        }
        if let Some(action) = params.action.as_ref() {
            let kept = self.paste(actor, action.action_id.get())?;
            view.settlement = Nullable(kept.and_then(|row| row.proof(action, &view)));
        }
        tx.commit().map_err(TransferError::store)?;
        Ok(view)
    }
}
