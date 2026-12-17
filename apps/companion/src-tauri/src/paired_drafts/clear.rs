//! One explicit Clear or review, tied to the opening and the account that saw the files.
use super::*;
use crate::state::AppState;
use crate::target::Subject;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::transfer::{DraftReadFile, DraftReadParams, DraftReadResult};

/// The caller's current opening and the main connection serving this device's own drafts.
pub struct Visit<'a> {
    state: &'a AppState,
    paired: Paired,
    pairing: PairingId,
    target: ActionTarget,
    session: SessionId,
    opening: &'a str,
    mark: Option<&'a str>,
    generation: u64,
}

impl<'a> Visit<'a> {
    /// Pin the account and opening before waiting for the draft turn.
    ///
    /// # Errors
    ///
    /// Refuse a replaced screen, account, target or host.
    pub async fn enter(
        state: &'a AppState,
        subject: &Subject,
        session: SessionId,
        opening: &'a str,
        mark: Option<&'a str>,
    ) -> Result<Self> {
        let generation = state.paired_links().generation();
        let paired = state.paired_for(mark).await?;
        let pairing = PairingId::of(
            &state
                .paired_context()?
                .ok_or_else(CommandError::not_connected)?
                .host,
        );
        let target = subject.target(paired.environment_id)?;
        let visit = Self {
            state,
            paired,
            pairing,
            target,
            session,
            opening,
            mark,
            generation,
        };
        visit.check_link()?;
        Ok(visit)
    }

    pub(super) fn check_link(&self) -> Result<crate::standing::Leased> {
        let (device, environment, current, link) = self.state.paired_snapshot()?;
        if device != self.pairing.device_id
            || device != self.paired.device_id
            || environment != self.paired.environment_id
            || link != self.paired.link
            || !Arc::ptr_eq(&current, &self.paired.session)
            || self.state.paired_links().generation() != self.generation
            || self
                .state
                .paired_context()?
                .is_none_or(|c| PairingId::of(&c.host) != self.pairing)
        {
            return Err(changed_draft());
        }
        let screen =
            self.state
                .paired_links()
                .opened_link(self.session, self.opening, &self.pairing)?;
        if screen.grant_id.is_some()
            || screen.target(None, None) != self.target
            || !screen.session.can_write()
        {
            return Err(changed_draft());
        }
        require_clear(&self.paired)?;
        Ok(screen)
    }

    pub(super) async fn current(&self) -> Result<crate::standing::Leased> {
        let now = self.state.paired_for(self.mark).await?;
        if now.account != self.paired.account || now.link != self.paired.link {
            return Err(changed_draft());
        }
        self.check_link()
    }

    fn check_files(&self, file: &DraftFile, review: &Review) -> Result<()> {
        let mut known: HashMap<_, _> = file
            .attachments
            .iter()
            .map(|a| (a.handle.transfer_id, &a.handle))
            .collect();
        let open = self
            .state
            .transfers()
            .review_handles(&self.paired, self.session);
        for row in &review.attachments {
            let item = &row.handle;
            let handle = known
                .remove(&item.transfer_id)
                .or_else(|| open.get(&item.transfer_id))
                .ok_or_else(changed_draft)?;
            if handle.original_file_name != item.original_file_name
                || handle.byte_len != item.byte_len
            {
                return Err(changed_draft());
            }
        }
        // A binding can move to the end. No confirmed file can vanish from a live draft.
        if !known.is_empty() {
            return Err(changed_draft());
        }
        Ok(())
    }
}

pub(super) fn require_clear(paired: &Paired) -> Result<()> {
    if !paired.session.transport().supports_draft_clear() {
        return Err(CommandError::unsupported(UPDATE_THE_HOST));
    }
    Ok(())
}

#[derive(Clone, Serialize)]
struct Row {
    handle: DraftReadFile,
}

/// Only the ordered file metadata needed for another Clear decision.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    draft_id: DraftId,
    revision: DraftRevision,
    attachments: Vec<Row>,
}

impl Review {
    fn shown(&self) -> ShownDraft {
        ShownDraft {
            draft_id: self.draft_id,
            revision: Nullable::some(self.revision),
            transfer_ids: self
                .attachments
                .iter()
                .map(|r| r.handle.transfer_id)
                .collect(),
        }
    }
}

/// A read cannot authorise a prompt or manufacture saved attachments.
#[derive(Clone)]
pub(super) struct Reviewed {
    opening: String,
    generation: u64,
    original: ShownDraft,
    review: Option<Review>,
}

impl ShownDraft {
    pub(super) fn params(&self) -> Result<DraftDiscardParams> {
        if self.revision.as_ref().is_some_and(|v| v.get() == 0) {
            return Err(changed_draft());
        }
        let params = DraftDiscardParams {
            draft_id: self.draft_id,
            expected_transfer_ids: Some(self.transfer_ids.clone()),
            expected_revision: self.revision.0,
        };
        params.validate().map_err(|_| changed_draft())?;
        Ok(params)
    }
}

pub(super) async fn authoritative(paired: &Paired, file: &DraftFile) -> Result<DraftReadResult> {
    read_owner(paired, file, None).await
}

// A read for the person's own Clear or the start of a bind. It never settles a prompt.
async fn read_owner(
    paired: &Paired,
    file: &DraftFile,
    after_discard: Option<DraftReadCondition>,
) -> Result<DraftReadResult> {
    require_clear(paired)?;
    let draft_id = file.draft_id.ok_or_else(changed_draft)?;
    let params = match after_discard {
        Some(condition) => DraftReadParams {
            draft_id,
            after_discard: Some(condition),
        },
        None => DraftReadParams::plain(draft_id),
    };
    let answer: DraftReadResult = paired.session.read(Method::DraftRead, &params).await?;
    if answer.draft_id != draft_id
        || answer.environment_id != paired.environment_id
        || answer.session_id.0 != Some(file.session_id)
        || answer.application_instance_id.is_present()
        || answer.state != DraftState::Open
        || answer.revision.get() == 0
        || file.revision.is_some_and(|rev| answer.revision < rev)
    {
        return Err(changed_draft());
    }
    Ok(answer)
}

impl Drafts {
    fn reviewed(&self, visit: &Visit<'_>, original: &ShownDraft) -> Option<Review> {
        self.reviews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key_of(&visit.paired, visit.session))
            .filter(|v| {
                v.opening == visit.opening
                    && v.generation == visit.generation
                    && v.original == *original
            })
            .and_then(|v| v.review.clone())
    }

    pub(super) fn checked_entry(
        &self,
        visit: &Visit<'_>,
        expected: &ShownDraft,
        reading: bool,
    ) -> Result<(DraftFile, ShownDraft)> {
        let file = self
            .entry(&visit.paired, visit.session)?
            .ok_or_else(changed_draft)?;
        if file.target != visit.target
            || file.create.is_some()
            || file.draft_id != Some(expected.draft_id)
        {
            return Err(changed_draft());
        }
        let mut local = file.clone();
        local.keep_latest();
        let original = ShownDraft {
            draft_id: expected.draft_id,
            revision: Nullable(local.revision),
            transfer_ids: local
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect(),
        };
        if let Some(review) = self.reviewed(visit, &original) {
            if *expected == review.shown() {
                visit.check_files(&local, &review)?;
            } else if !reading || *expected != original {
                return Err(changed_draft());
            }
        } else if *expected != original
            || (!reading
                && file.discard.is_none()
                && file.last_unknown_discard.is_some()
                && file.revision.is_none())
        {
            return Err(changed_draft());
        }
        expected.params()?;
        Ok((file, original))
    }

    /// Compare exactly the reviewed draft, then ask the controller once.
    ///
    /// # Errors
    ///
    /// Preserve the entry on conflict, missing authority or a lost answer.
    pub async fn end(&self, visit: &Visit<'_>, expected: ShownDraft) -> Result<()> {
        let paired = &visit.paired;
        // A press queued while an old request was pending is not a new decision.
        let before = self
            .entry(paired, visit.session)?
            .ok_or_else(changed_draft)?;
        let _turn = self.turn(paired, visit.session).await;
        visit.current().await?;
        let (mut file, _) = self.checked_entry(visit, &expected, false)?;
        if before != file {
            return Err(changed_draft());
        }
        let outcome = self
            .discard_once(paired, &mut file, Some((visit, &expected)))
            .await?;
        visit.current().await?;
        // A refusal says only that the host keeps the draft. The person leaves the draft by
        // Remove from phone, which is a separate press and never waits for this answer.
        match outcome {
            Step::Ended => Ok(()),
            Step::Review => Err(changed_draft()),
            Step::Check(_) => Err(pending_discard()),
        }
    }

    /// Read the owner's current list without replacing the saved bindings.
    ///
    /// # Errors
    ///
    /// Refuse a stale press or any file that this account cannot identify.
    pub async fn review(&self, visit: &Visit<'_>, expected: ShownDraft) -> Result<Option<Review>> {
        let paired = &visit.paired;
        let _turn = self.turn(paired, visit.session).await;
        visit.current().await?;
        let (mut file, mut original) = self.checked_entry(visit, &expected, true)?;
        let mut after_discard = None;
        if file.discard.is_some() {
            let outcome = self
                .discard_once(paired, &mut file, Some((visit, &expected)))
                .await?;
            visit.current().await?;
            match outcome {
                Step::Ended => return Ok(None),
                Step::Review => {}
                Step::Check(condition) => after_discard = Some(condition),
            }
            self.unchanged(paired, &file)?;
        }
        let _screen = visit.check_link()?;
        let result = read_owner(paired, &file, after_discard).await;
        visit.current().await?;
        self.unchanged(paired, &file)?;
        let result = result?;
        let review = Review {
            draft_id: result.draft_id,
            revision: result.revision,
            attachments: result
                .files
                .into_iter()
                .map(|handle| Row { handle })
                .collect(),
        };
        let shown = review.shown();
        shown.params()?;
        if shown.revision == original.revision && shown.transfer_ids != original.transfer_ids {
            return Err(changed_draft());
        }
        visit.check_files(&file, &review)?;
        visit.check_link()?;
        if let Some(condition) = after_discard {
            let before = file.clone();
            // Keep the saved bindings. A read cannot confirm changed text or recover a grant.
            if original.revision.0.is_none() || shown != original {
                file.detach_submission();
                file.revision = None;
                original.revision = Nullable::null();
            }
            file.discard = None;
            file.last_unknown_discard = Some(condition);
            self.write_main(paired, Some(&before), &file)?;
            self.disarm(condition.action_id);
        }
        self.reviews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                key_of(paired, visit.session),
                Reviewed {
                    opening: visit.opening.to_owned(),
                    generation: visit.generation,
                    original,
                    review: Some(review.clone()),
                },
            );
        Ok(Some(review))
    }
}
