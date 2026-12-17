//! One explicit Clear or review, tied to the opening and the account that saw the files.
use super::*;
use crate::state::AppState;
use crate::target::Subject;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::transfer::{DraftReadFile, DraftReadParams, DraftReadResult};

// This is the transfer journal's exact refusal. Other conflicts, including
// a changed file order or revision, do not establish a retained host record.
pub(super) const RECORDED: &str = "a prompt sent this draft to a session, so it is kept as the record of what the session was sent";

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
    #[serde(skip_serializing_if = "Option::is_none")]
    local_release: Option<ActionId>,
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
    release: Option<Release>,
}

#[derive(Clone)]
struct Release {
    action: ActionId,
    /// The list the host refused to clear with its recorded words: the phone's own list, or
    /// the host's list that the person reviewed while the phone's revision is unknown.
    shown: ShownDraft,
    stamp: [u8; 32],
    main: u64,
    worker: std::sync::Weak<crate::agent::Link>,
}

impl Release {
    // Whether the phone's copy is a plain record that stands for no prompt. Its revision is
    // known, or it is the draft that a verified refusal left apart from the host's list. The
    // press that offers a release says which list it may name.
    fn eligible(file: &DraftFile) -> bool {
        file.create.is_none()
            && file.discard.is_none()
            && file.submission.is_none()
            && file.last_unknown_discard.is_none()
            && (file.revision.is_some() || file.other_files)
            && !file.attachments.is_empty()
    }

    // This check also runs under the publication lock. Do not capture a new
    // connection there. Require both original links and the same opening.
    fn live(&self, visit: &Visit<'_>) -> bool {
        let links = visit.state.paired_links();
        visit.paired.link == self.main
            && visit.paired.session.can_write()
            && links.generation() == visit.generation
            && links
                .opened_link(visit.session, visit.opening, &visit.pairing)
                .is_ok_and(|held| {
                    held.session.can_write() && self.worker.ptr_eq(&Arc::downgrade(held.link()))
                })
    }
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

/// Why a read of the draft from the host gave no draft the phone can take.
pub(super) enum Unread {
    /// The host does not serve the read, by this phone's own check.
    NotServed,
    /// The phone keeps no draft id for the entry, or what came back is not the draft it holds.
    NotThisDraft,
    /// The host refused the read, or it was not answered.
    Host(ClientError),
}

async fn read_owner(
    paired: &Paired,
    file: &DraftFile,
    after_discard: Option<DraftReadCondition>,
) -> Result<DraftReadResult> {
    asked(paired, file, after_discard)
        .await
        .map_err(|unread| match unread {
            Unread::NotServed => CommandError::unsupported(UPDATE_THE_HOST),
            Unread::NotThisDraft => changed_draft(),
            Unread::Host(error) => error.into(),
        })
}

/// Reads the draft from the host and says why it could not, as the settle of a refusal needs it.
pub(super) async fn asked(
    paired: &Paired,
    file: &DraftFile,
    after_discard: Option<DraftReadCondition>,
) -> std::result::Result<DraftReadResult, Unread> {
    require_clear(paired).map_err(|_| Unread::NotServed)?;
    let draft_id = file.draft_id.ok_or(Unread::NotThisDraft)?;
    let params = match after_discard {
        Some(condition) => DraftReadParams {
            draft_id,
            after_discard: Some(condition),
        },
        None => DraftReadParams::plain(draft_id),
    };
    let answer: DraftReadResult = paired
        .session
        .read(Method::DraftRead, &params)
        .await
        .map_err(Unread::Host)?;
    if answer.draft_id != draft_id
        || answer.environment_id != paired.environment_id
        || answer.session_id.0 != Some(file.session_id)
        || answer.application_instance_id.is_present()
        || answer.state != DraftState::Open
        || answer.revision.get() == 0
        || file.revision.is_some_and(|rev| answer.revision < rev)
    {
        return Err(Unread::NotThisDraft);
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

    // Taking the offer consumes it even when a later owner read fails.
    fn take_release(
        &self,
        visit: &Visit<'_>,
        original: &ShownDraft,
        file: &DraftFile,
    ) -> Option<Release> {
        let mut map = self.reviews.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = map.get_mut(&key_of(&visit.paired, visit.session))?;
        let offer = saved.release.take()?;
        if let Some(review) = &mut saved.review {
            review.local_release = None;
        }
        if saved.generation != visit.generation
            || saved.opening != visit.opening
            || saved.original != *original
            || !Release::eligible(file)
            || Self::edit_stamp(file).ok() != Some(offer.stamp)
        {
            return None;
        }
        drop(map);
        offer.live(visit).then_some(offer)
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
        let (mut file, original) = self.checked_entry(visit, &expected, false)?;
        self.take_release(visit, &original, &file);
        if before != file {
            return Err(changed_draft());
        }
        let outcome = self
            .discard_once(paired, &mut file, Some((visit, &expected)))
            .await?;
        let live = visit.current().await?;
        match outcome {
            Step::Recorded(action) => {
                // The host keeps this draft as a record, so only the phone's copy can go. A
                // copy at an unknown revision cannot be named by its own list: the person's
                // press names the host's list that was read and shown to them. Every file the
                // phone holds is on that list (`check_files`), so the removal drops no file
                // that the host does not also keep.
                let own = expected == original && file.revision.is_some();
                let reviewed = if file.revision.is_none() {
                    self.reviewed(visit, &original)
                        .filter(|review| review.shown() == expected)
                } else {
                    None
                };
                if (own || reviewed.is_some()) && Release::eligible(&file) {
                    self.unchanged(paired, &file)?;
                    let release = Release {
                        action,
                        shown: expected,
                        stamp: Self::edit_stamp(&file)?,
                        main: paired.link,
                        worker: Arc::downgrade(live.link()),
                    };
                    self.reviews
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(
                            key_of(paired, visit.session),
                            Reviewed {
                                opening: visit.opening.to_owned(),
                                generation: visit.generation,
                                original,
                                review: reviewed,
                                release: Some(release),
                            },
                        );
                }
                Err(changed_draft())
            }
            Step::Ended => Ok(()),
            Step::Review => Err(changed_draft()),
            Step::Check(_) => Err(pending_discard()),
        }
    }

    // A separate press after an exact recorded refusal. Never send another
    // discard and never treat a failed read as permission to remove anything.
    pub(crate) async fn release_local(
        &self,
        visit: &Visit<'_>,
        expected: ShownDraft,
        action: ActionId,
    ) -> Result<()> {
        let paired = &visit.paired;
        let _turn = self.turn(paired, visit.session).await;
        visit.current().await?;
        let (file, original) = self.checked_entry(visit, &expected, false)?;
        let review = self.reviewed(visit, &original).ok_or_else(changed_draft)?;
        let release = self
            .take_release(visit, &original, &file)
            .ok_or_else(changed_draft)?;
        if expected != release.shown
            || review.shown() != expected
            || review.local_release != Some(action)
            || release.action != action
        {
            return Err(changed_draft());
        }
        let _screen = visit.check_link()?;
        let now = read_owner(paired, &file, None).await?;
        visit.current().await?;
        if now.revision != review.revision
            || !now
                .files
                .iter()
                .eq(review.attachments.iter().map(|r| &r.handle))
        {
            return Err(changed_draft());
        }
        self.remove_reviewed(paired, &file, || release.live(visit))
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
        let mut release = self.take_release(visit, &original, &file);
        let mut after_discard = None;
        if file.discard.is_some() {
            let outcome = self
                .discard_once(paired, &mut file, Some((visit, &expected)))
                .await?;
            visit.current().await?;
            match outcome {
                Step::Ended => return Ok(None),
                Step::Review | Step::Recorded(_) => {}
                Step::Check(condition) => after_discard = Some(condition),
            }
            self.unchanged(paired, &file)?;
        }
        let _screen = visit.check_link()?;
        let result = read_owner(paired, &file, after_discard).await;
        visit.current().await?;
        self.unchanged(paired, &file)?;
        let result = result?;
        let mut review = Review {
            local_release: None,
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
        release = release
            .filter(|offer| shown == offer.shown && expected == offer.shown && offer.live(visit));
        review.local_release = release.as_ref().map(|offer| offer.action);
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
                    release,
                },
            );
        Ok(Some(review))
    }
}
