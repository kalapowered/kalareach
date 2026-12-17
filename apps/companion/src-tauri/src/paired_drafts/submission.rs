//! Correlate a paired draft with one dispatch. A marker can prove delivery, never replay it.

use super::*;
use crate::agent::Link;
use crate::state::AppState;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::agent::{AgentMutationResult, AgentPromptParams};
use kr_protocol::method::{MethodName, MethodVersion};
use kr_protocol::receipt::{Receipt, ReceiptState};
use kr_protocol::scalars::Digest256;
use kr_transport::listener::device_principal;
use std::sync::Weak;

pub(super) const MARKED_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Submission {
    pub(super) action_id: ActionId,
    method: MethodName,
    method_version: MethodVersion,
    // Delivery survives a later edit. Only a current copy can be retired.
    pub(super) delivery: Digest256,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "local_id"
    )]
    local_id: Option<String>,
    proof: Nullable<Digest256>,
}

fn local_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn identifies_press(id: &str, session: SessionId) -> bool {
    let Some(key) = id.strip_prefix(&format!("local:{session}:")) else {
        return false;
    };
    let alphanumeric = |word: &str| {
        word.bytes()
            .all(|v| v.is_ascii_digit() || v.is_ascii_lowercase())
    };
    let uuid = key.len() == 36
        && key.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    uuid || key.split_once('-').is_some_and(|(count, suffix)| {
        !count.is_empty()
            && count.len() <= 11
            && suffix.len() <= 10
            && alphanumeric(count)
            && alphanumeric(suffix)
    })
}

// Absence is the v1 representation. An explicit null is not a marker.
pub(super) fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Submission>, D::Error> {
    Submission::deserialize(deserializer).map(Some)
}

impl DraftFile {
    pub(super) fn submission_valid(&self) -> bool {
        match &self.submission {
            None => self.version == DRAFT_VERSION,
            Some(sent) => {
                self.version == MARKED_VERSION
                    && sent
                        .local_id
                        .as_deref()
                        .is_none_or(|id| identifies_press(id, self.session_id))
                    && self.draft_id.is_some()
                    && self.revision.is_none_or(|r| r.get() > 0)
                    && (!sent.proof.is_present() || self.revision.is_some())
                    && self.create.is_none()
                    && self.discard.as_ref().is_none_or(|pending| {
                        pending.action_id != sent.action_id
                            && if sent.proof.is_present() {
                                pending.checked_for_submission(self)
                            } else {
                                pending.for_discard(self).is_ok()
                            }
                    })
                    && matches!(
                        sent.method.method(),
                        Some(Method::AgentPromptSubmit | Method::AgentPromptQueue)
                    )
                    && sent.method_version == MethodVersion::V1
            }
        }
    }

    pub(super) fn set_submission(&mut self, submission: Option<Submission>) {
        self.version = if submission.is_some() {
            MARKED_VERSION
        } else {
            DRAFT_VERSION
        };
        self.submission = submission;
    }

    pub(super) fn submitted_action(&self) -> Option<ActionId> {
        self.submission
            .as_ref()
            .filter(|sent| sent.proof.is_present())
            .map(|sent| sent.action_id)
    }

    pub(super) fn submitted_local_id(&self) -> Option<String> {
        self.submitted_action()?;
        self.submission.as_ref()?.local_id.clone()
    }

    pub(super) fn detach_submission(&mut self) {
        if let Some(sent) = &mut self.submission {
            sent.proof = Nullable::null();
            sent.local_id = None;
        }
    }

    // Only the stable scope and the original request identify a later receipt.
    // The request digest already covers the binding, grant, window and preconditions.
    fn delivery_proof(
        &self,
        pairing: &PairingId,
        action: ActionId,
        method: &MethodName,
        version: MethodVersion,
        payload: Digest256,
    ) -> Result<Digest256> {
        if version != MethodVersion::V1
            || self.device_id != pairing.device_id
            || self.target.environment_id != self.environment_id
            || self.target.session_id.0 != Some(self.session_id)
        {
            return Err(mismatch());
        }
        retired::delivery_proof(
            pairing,
            &self.target,
            &self.account,
            self.draft_id.ok_or_else(changed_draft)?,
            action,
            method,
            payload,
        )
    }

    // Hash only the ordered projection the owner confirmed. Keep every binding on disk.
    fn proof(
        &self,
        pairing: &PairingId,
        action: ActionId,
        method: &MethodName,
        version: MethodVersion,
        payload: Digest256,
    ) -> Result<Digest256> {
        let mut shown = self.clone();
        shown.keep_latest();
        let order: Vec<_> = shown
            .attachments
            .iter()
            .map(|row| row.handle.transfer_id)
            .collect();
        let bytes = kr_cbor::to_canonical_vec(&(
            "kr-paired-draft-submission/1",
            (
                pairing.host_device_id,
                pairing.host_endpoint_id,
                pairing.device_id,
            ),
            (
                self.environment_id,
                self.device_id,
                &self.account,
                self.session_id,
                &self.target,
            ),
            (self.draft_id, self.revision, order),
            (action, method, version, payload),
        ))
        .map_err(|_| mismatch())?;
        Ok(Digest256::from_bytes(kr_cbor::sha256(&bytes)))
    }

    fn marked(&self, pairing: &PairingId, composed: &ComposedMutation) -> Result<Self> {
        let request = composed.request();
        let params: AgentPromptParams = request.params.to_typed().map_err(|_| mismatch())?;
        let expected = kr_protocol::action::expected_draft_revision(&request.expected)
            .map_err(|_| mismatch())?;
        if pairing.device_id != self.device_id
            || request.target.environment_id != self.environment_id
            || request.target.session_id.0 != Some(self.session_id)
            || request.target.session_epoch != self.target.session_epoch
            || request.target.application_instance_id.0
                != Some(params.target.subject.application_instance_id)
            || request.target.agent_binding_revision.0 != Some(params.target.binding_revision)
            || params.target.subject.session_id != self.session_id
            || params.draft_id.0 != self.draft_id
            || params.text.is_present()
            || expected != self.revision
            || expected.is_none()
        {
            return Err(changed_draft());
        }
        let actor = device_principal(&self.device_id);
        let payload =
            kr_protocol::digest::mutation_digest(request, &actor).map_err(|_| mismatch())?;
        let proof = self.proof(
            pairing,
            request.action_id,
            &request.method,
            request.method_version,
            payload,
        )?;
        let mut next = self.clone();
        next.set_submission(Some(Submission {
            action_id: request.action_id,
            method: request.method.clone(),
            method_version: request.method_version,
            local_id: None,
            delivery: self.delivery_proof(
                pairing,
                request.action_id,
                &request.method,
                request.method_version,
                payload,
            )?,
            proof: Nullable::some(proof),
        }));
        if !next.consistent() {
            return Err(changed_draft());
        }
        Ok(next)
    }

    fn decision(&self, pairing: &PairingId, asked: ActionId, reply: &Receipt) -> Option<Decision> {
        if !self.matches_receipt(pairing, asked, reply) {
            return None;
        }
        match reply.state {
            ReceiptState::Applied => Some(Decision::Applied),
            ReceiptState::Refused | ReceiptState::Rejected => Some(Decision::Refused),
            _ => Some(Decision::Pending),
        }
    }

    // A later bind keeps the delivery association but withdraws permission to
    // retire the draft. Only a verified refusal can then end the association.
    // A bind clears the revision until its answer arrives. Check the revision
    // only after the writer has released the draft turn.
    fn tracks_decision(&self, decision: Decision) -> bool {
        self.discard.is_none()
            && (self.submitted_action().is_some()
                || (decision == Decision::Refused
                    && self.submission.is_some()
                    && self.last_unknown_discard.is_none()))
    }

    fn matches_receipt(&self, pairing: &PairingId, asked: ActionId, receipt: &Receipt) -> bool {
        let Some(sent) = &self.submission else {
            return false;
        };
        self.device_id == pairing.device_id
            && sent.action_id == asked
            && receipt.action_id == asked
            && receipt.actor_id == device_principal(&self.device_id)
            && receipt.method == sent.method
            && receipt.method_version == sent.method_version
            && self
                .delivery_proof(
                    pairing,
                    asked,
                    &receipt.method,
                    receipt.method_version,
                    receipt.payload_digest,
                )
                .ok()
                == Some(sent.delivery)
            && sent.proof.0.is_none_or(|proof| {
                self.proof(
                    pairing,
                    asked,
                    &receipt.method,
                    receipt.method_version,
                    receipt.payload_digest,
                )
                .ok()
                    == Some(proof)
            })
    }
}

// A worker opening can outlive the main connection. Never obtain a new permission
// from a later opening or from the account that happens to be signed in on return.
pub(crate) struct Delivery<'a> {
    state: &'a AppState,
    pairing: PairingId,
    generation: u64,
    opening: Option<&'a str>,
    who: Who,
    session: SessionId,
    permit: Weak<()>,
    observed: Read,
}

impl<'a> Delivery<'a> {
    pub(crate) fn new(
        state: &'a AppState,
        pairing: PairingId,
        generation: u64,
        opening: Option<&'a str>,
        who: Who,
        session: SessionId,
    ) -> Result<Self> {
        if pairing.device_id != who.device_id || state.paired_links().generation() != generation {
            return Err(changed_draft());
        }
        let permit = state.paired_drafts().pending_send(who.device_id)?;
        Ok(Self {
            state,
            pairing,
            generation,
            opening,
            who,
            session,
            permit,
            observed: Read::Absent,
        })
    }

    pub(crate) async fn for_read(
        state: &'a AppState,
        session: SessionId,
        opening: Option<&'a str>,
    ) -> Option<Self> {
        let generation = state.paired_links().generation();
        let host = state.paired_context().ok()??.host;
        let who = state.paired_who().await.ok()?;
        if host.proposed_grant.organisation.is_present() != who.account.is_some() {
            return None;
        }
        Self::new(
            state,
            PairingId::of(&host),
            generation,
            opening,
            who,
            session,
        )
        .ok()
    }

    // Called inside the publication mutex. Neither check takes another lock.
    fn permitted(&self) -> bool {
        self.permit.strong_count() != 0 && self.state.paired_links().generation() == self.generation
    }

    async fn owner(&self, link: &Arc<Link>) -> bool {
        if !self.permitted()
            || link.ids.session_id != self.session
            || self
                .who
                .environment_id
                .is_some_and(|e| e != link.ids.environment_id)
        {
            return false;
        }
        let Ok(now) = self.state.paired_who().await else {
            return false;
        };
        let Ok(Some(context)) = self.state.paired_context() else {
            return false;
        };
        if now.device_id != self.who.device_id
            || now.account != self.who.account
            || now
                .environment_id
                .is_some_and(|e| e != link.ids.environment_id)
            || context.host.proposed_grant.organisation.is_present() != now.account.is_some()
            || PairingId::of(&context.host) != self.pairing
        {
            return false;
        }
        self.permitted()
    }

    fn current_link(&self, link: &Arc<Link>) -> bool {
        if !link.session.can_write() {
            return false;
        }
        let links = self.state.paired_links();
        let same = match self.opening {
            Some(token) => links
                .opened_link(self.session, token, &self.pairing)
                .is_ok_and(|now| Arc::ptr_eq(now.link(), link)),
            None => links
                .held_for(self.session)
                .iter()
                .any(|now| Arc::ptr_eq(now, link)),
        };
        same && self.permitted()
    }

    // An edit during the read must not turn a bad receipt into a valid one.
    // Capture only the requested action. Other actions need no draft turn.
    pub(crate) fn observe(&mut self, link: &Link, asked: ActionId) -> Result<bool> {
        self.observed = Read::Absent;
        let mut who = self.who.clone();
        if who
            .environment_id
            .is_some_and(|id| id != link.ids.environment_id)
            || self.session != link.ids.session_id
        {
            return Err(Self::unverified());
        }
        who.environment_id = Some(link.ids.environment_id);
        let key = key_from(
            link.ids.environment_id,
            who.device_id,
            self.session,
            &who.account.map(AccountMark::to_hex).unwrap_or_default(),
        );
        let path = self
            .state
            .paired_drafts()
            .path(key)
            .map_err(|_| Self::unverified())?;
        let observed = Drafts::read_file(&path);
        let target = link.target(None, None);
        let matches = match &observed {
            Read::Absent => false,
            Read::Entry(file)
                if file.session_id == self.session
                    && file.belongs_to(&who)
                    && file.target == target =>
            {
                file.submission
                    .as_ref()
                    .is_some_and(|sent| sent.action_id == asked)
            }
            Read::Retired(proof)
                if proof.belongs_to(&who, self.session) && proof.target == target =>
            {
                proof.retired == asked
            }
            _ => return Err(Self::unverified()),
        };
        if matches {
            self.observed = observed;
        }
        Ok(matches)
    }

    // A missing local association may justify a status-only read. A failed
    // read, stale opening or wrong principal cannot establish absence.
    pub(crate) async fn missing(&self, link: &Arc<Link>) -> CommandError {
        let mut error = Self::unverified();
        if self.opening.is_some() && self.owner(link).await && self.current_link(link) {
            error.no_paired_proof = Some(true);
        }
        error
    }

    pub(crate) fn unverified() -> CommandError {
        CommandError::new(
            ErrorCode::OutcomeUnknown,
            "The receipt does not match the request.",
        )
    }

    pub(crate) fn verifies(&self, asked: ActionId, receipt: &Receipt) -> bool {
        self.permitted()
            && match &self.observed {
                Read::Entry(file) => file.matches_receipt(&self.pairing, asked, receipt),
                Read::Retired(proof) => proof.matches(&self.pairing, asked, receipt),
                _ => false,
            }
    }

    // A lookup can start before or during a bind. Compare known revisions
    // when both exist. The delivery and all earlier files must still match.
    fn bound_during_read(
        &self,
        previous: &DraftFile,
        asked: ActionId,
        receipt: &Receipt,
    ) -> Option<Box<DraftFile>> {
        let path = self
            .state
            .paired_drafts()
            .path(key_of_file(previous))
            .ok()?;
        let Read::Entry(current) = Drafts::read_file(&path) else {
            return None;
        };
        if previous
            .revision
            .zip(current.revision)
            .is_some_and(|(old, new)| new <= old)
            || current.submitted_action().is_some()
            || current.submission.as_ref()?.delivery != previous.submission.as_ref()?.delivery
            || !current.matches_receipt(&self.pairing, asked, receipt)
        {
            return None;
        }
        let mut earlier = previous.clone();
        earlier.keep_latest();
        earlier.detach_submission();
        if earlier.submission != current.submission
            || !earlier.attachments.iter().all(|old| {
                current
                    .attachments
                    .iter()
                    .any(|new| same_file(&old.handle, &new.handle))
            })
        {
            return None;
        }
        Some(current)
    }

    pub(crate) async fn retire(
        &self,
        link: &Arc<Link>,
        asked: ActionId,
        receipt: &Receipt,
    ) -> Result<()> {
        let file = match &self.observed {
            Read::Entry(file) => file.as_ref(),
            Read::Retired(proof) => {
                if self.opening.is_none()
                    || !self.verifies(asked, receipt)
                    || !self.owner(link).await
                    || !self.current_link(link)
                {
                    return Err(Self::unverified());
                }
                let path = self
                    .state
                    .paired_drafts()
                    .path(proof.key().ok_or_else(Self::unverified)?)?;
                if !matches!(Drafts::read_file(&path),Read::Retired(now) if &now==proof) {
                    return Err(Self::unverified());
                }
                return Ok(());
            }
            _ => return Err(Self::unverified()),
        };
        let decision = file
            .decision(&self.pairing, asked, receipt)
            .ok_or_else(Self::unverified)?;
        if !receipt.state.is_terminal()
            || !file.tracks_decision(decision)
            || (file.submitted_action().is_none() && self.opening.is_none())
            || !self.permitted()
        {
            return Ok(());
        }
        let drafts = self.state.paired_drafts();
        let _turn = drafts.turn_by_key(key_of_file(file)).await;
        if self.owner(link).await {
            let bound = if decision == Decision::Refused && self.opening.is_some() {
                self.bound_during_read(file, asked, receipt)
            } else {
                None
            };
            let current = bound.as_deref().unwrap_or(file);
            // A stopped bind or a lost edit answer leaves no confirmed revision. Only the
            // host can confirm it, so the refusal is settled after a read of the draft.
            if decision == Decision::Refused
                && (current.revision.is_none() || drafts.edit_unconfirmed(current))
            {
                return self.settle_unconfirmed(link, current).await;
            }
            // The store re-reads this exact entry under the common lock.
            drafts.resolve_submission(
                current,
                decision,
                || self.current_link(link),
                || self.permitted(),
            );
        }
        Ok(())
    }

    // The refusal is verified and the check of the draft is what waits. The mark tells the
    // screen that the host is not processing the prompt.
    fn held() -> CommandError {
        let mut error = Self::unverified();
        error.message =
            "The host refused the prompt. The check of its draft is still waiting.".to_owned();
        error.held_refusal = Some(true);
        error
    }

    // A verified refusal leaves the draft at an unknown revision after a stopped bind
    // or a lost edit answer. Read the draft from the host, under the draft turn, and
    // take its revision only when the host lists exactly the files this phone saved.
    // A list that differs holds a binding that this phone cannot account for: the record
    // takes no revision and drops no file. It is marked, and only the person's own Clear
    // or removal from the phone can end it. Either way the refusal ends the association
    // with the prompt. A read that fails without a final answer ends nothing, and neither
    // does a write that is not made; a final answer to the read ends the refusal
    // (`after_unread`).
    async fn settle_unconfirmed(&self, link: &Arc<Link>, current: &DraftFile) -> Result<()> {
        let mark = self.who.account.map(AccountMark::to_hex);
        let paired = self
            .state
            .paired_for(mark.as_deref())
            .await
            .map_err(|_| Self::held())?;
        if paired.device_id != self.who.device_id
            || paired.account != self.who.account
            || self
                .who
                .environment_id
                .is_some_and(|id| id != paired.environment_id)
            || !self.owner(link).await
        {
            return Err(Self::held());
        }
        let answer = match clear::asked(&paired, current, None).await {
            Ok(answer) => answer,
            Err(unread) => return self.after_unread(link, &paired, current, unread).await,
        };
        if !self.owner(link).await {
            return Err(Self::held());
        }
        let mut saved = current.clone();
        saved.keep_latest();
        // The order counts: a bind of a file the draft already holds moves it to the end on the
        // host, and a later check of the draft compares its list in order.
        let listed = answer.files.len() == saved.attachments.len()
            && answer
                .files
                .iter()
                .zip(&saved.attachments)
                .all(|(file, item)| {
                    item.handle.transfer_id == file.transfer_id
                        && item.handle.original_file_name == file.original_file_name
                        && item.handle.byte_len == file.byte_len
                });
        let mut next = current.clone();
        next.set_submission(None);
        if listed {
            next.revision = Some(answer.revision);
        } else {
            next.revision = None;
            next.other_files = true;
        }
        if !next.consistent() {
            return Err(Self::held());
        }
        // The store compares the whole record under its lock. An edit that came between
        // the read and this write, or a link that is no longer current, leaves the record as
        // it is. The refusal then stays held, so that the next read settles it.
        self.state
            .paired_drafts()
            .replace_exact(current, &next, || {
                self.permitted() && self.current_link(link)
            })
            .map_err(|_| Self::held())
    }

    // A read that gave no draft ends the refusal when its answer is final, because another read
    // would say the same: the host does not serve the read, it holds another draft than this
    // phone's, or it holds no such draft or session. Where it holds none, its word is final for the
    // phone's copy too, and the copy goes, as it does for a bind or an edit that the host refuses.
    // Any other failure holds the refusal until a read is answered.
    async fn after_unread(
        &self,
        link: &Arc<Link>,
        paired: &Paired,
        current: &DraftFile,
        unread: clear::Unread,
    ) -> Result<()> {
        let gone = match unread {
            clear::Unread::NotServed | clear::Unread::NotThisDraft => false,
            clear::Unread::Host(error) => match discard_outcome(&error) {
                Ended::Failed => return Err(Self::held()),
                Ended::Gone => true,
                Ended::Conflict | Ended::OlderHost => false,
            },
        };
        if gone {
            if !self.owner(link).await {
                return Err(Self::held());
            }
            self.state.paired_drafts().remove_gone(paired, current);
        }
        Ok(())
    }
}

pub(crate) struct Claim<'a> {
    drafts: &'a Drafts,
    _turn: tokio::sync::OwnedMutexGuard<()>,
    file: Box<DraftFile>,
}

impl Drafts {
    fn for_prompt(&self, who: &Who, session_id: SessionId) -> Result<(Uuid, Box<DraftFile>)> {
        let environment = who.environment_id.ok_or_else(changed_draft)?;
        let key = key_from(
            environment,
            who.device_id,
            session_id,
            &who.account.map(AccountMark::to_hex).unwrap_or_default(),
        );
        match Self::read_file(&self.path(key)?) {
            Read::Entry(file) if file.session_id == session_id && file.belongs_to(who) => {
                Ok((key, file))
            }
            Read::Other => Err(CommandError::refused(NEWER_DRAFT)),
            _ => Err(changed_draft()),
        }
    }

    pub(crate) async fn claim_shown(
        &self,
        who: &Who,
        session: SessionId,
        shown: &ShownDraft,
    ) -> Result<Claim<'_>> {
        let (key, before) = self.for_prompt(who, session)?;
        let turn = self.turn_by_key(key).await;
        let (_, file) = self.for_prompt(who, session)?;
        if file != before || self.edit_unconfirmed(&file) || !shown.confirmed(&mut (*file).clone())
        {
            return Err(changed_draft());
        }
        Ok(Claim {
            drafts: self,
            _turn: turn,
            file,
        })
    }
}

// A definitive negative answer invalidates the association alone. Deleting the
// draft also requires a live link to the worker that supplied the positive proof.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Pending,
    Applied,
    Refused,
    Conflict,
}

impl Drafts {
    fn resolve_submission(
        &self,
        marked: &DraftFile,
        decision: Decision,
        live: impl Fn() -> bool,
        permitted: impl Fn() -> bool,
    ) {
        if marked.revision.is_none() || !marked.tracks_decision(decision) {
            return;
        }
        match decision {
            Decision::Pending => {}
            Decision::Applied => {
                let _ = self.retire_exact(marked, || permitted() && live());
            }
            Decision::Refused | Decision::Conflict => {
                let mut next = marked.clone();
                next.set_submission(None);
                if decision == Decision::Conflict {
                    next.revision = None;
                }
                // A detached record belongs to a later edit. Recheck its opening
                // under the same lock that compares the full record.
                let _ = self.replace_exact(marked, &next, || {
                    permitted() && (marked.submitted_action().is_some() || live())
                });
            }
        }
    }
}

impl Claim<'_> {
    // Staging can report an error after rename. If our marker reached disk but
    // the request never started, put back just the record this claim replaced.
    fn prepare(
        &self,
        marked: &DraftFile,
        permitted: impl Fn() -> bool,
        before_publish: impl Fn() -> bool,
        current: impl FnOnce() -> bool,
    ) -> Result<()> {
        let prepared = self
            .drafts
            .replace_exact(&self.file, marked, || permitted() && before_publish())
            .and_then(|()| {
                let path = self.drafts.path(key_of_file(marked))?;
                if !matches!(Drafts::read_file(&path),Read::Entry(file) if file.as_ref()==marked)
                    || !current()
                {
                    return Err(changed_draft());
                }
                Ok(())
            });
        if prepared.is_err() {
            let _ = self.drafts.replace_exact(marked, &self.file, permitted);
        }
        prepared
    }

    pub(crate) async fn submit(
        self,
        delivery: &Delivery<'_>,
        link: &Arc<Link>,
        composed: &ComposedMutation,
        local_id: Option<String>,
    ) -> Result<Option<kr_client::Result<Answered>>> {
        let mut marked = self.file.marked(&delivery.pairing, composed)?;
        if local_id
            .as_deref()
            .is_some_and(|id| !identifies_press(id, marked.session_id))
        {
            return Err(changed_draft());
        }
        marked
            .submission
            .as_mut()
            .ok_or_else(changed_draft)?
            .local_id = local_id;
        if !marked.belongs_to(&delivery.who)
            || !delivery.owner(link).await
            || !delivery.current_link(link)
        {
            return Err(changed_draft());
        }
        // Start polling immediately after the final check. The client can still
        // wait for its own lock and the write, so a cancelled call keeps the marker.
        self.prepare(
            &marked,
            || delivery.permitted(),
            || delivery.current_link(link),
            || delivery.current_link(link),
        )?;
        let answer = link.session.send_once(composed).await;
        let owner = delivery.owner(link).await;
        let verified = self.finish(
            &marked,
            &delivery.pairing,
            composed,
            &answer,
            || delivery.current_link(link),
            || owner && delivery.permitted(),
        );
        Ok(verified.then_some(answer))
    }

    // Report whether the answer can reach the caller. Losing local authority or
    // failing to remove the file cannot undo an authoritative answer.
    fn finish(
        &self,
        marked: &DraftFile,
        pairing: &PairingId,
        composed: &ComposedMutation,
        answer: &kr_client::Result<Answered>,
        live: impl Fn() -> bool,
        permitted: impl Fn() -> bool,
    ) -> bool {
        let decision = match answer {
            Ok(Answered::Receipt(reply)) => {
                let Some(decision) = marked.decision(pairing, composed.action_id(), reply) else {
                    return false;
                };
                decision
            }
            Ok(Answered::Result(value)) => {
                let Ok(applied) = value.to_typed::<AgentMutationResult>() else {
                    return false;
                };
                if !applied.provenance.is_authoritative()
                    || Some(applied.binding_revision)
                        != composed.request().target.agent_binding_revision.0
                {
                    return false;
                }
                Decision::Applied
            }
            Err(ClientError::Host(error)) if error.code == ErrorCode::DraftConflict => {
                Decision::Conflict
            }
            Err(ClientError::Host(error))
                if error.code.retry_category()
                    != kr_protocol::error::RetryCategory::OutcomeUnknown =>
            {
                Decision::Refused
            }
            // send_once reports a failed write as SubmissionUncertain. These failures
            // occur before dispatch and leave the previous action, if any, in force.
            Err(
                ClientError::ConnectionEnded
                | ClientError::Withheld
                | ClientError::Misdirected { .. }
                | ClientError::StillAccounting
                | ClientError::TooManyOutstandingMutations { .. }
                | ClientError::TooManyUnresolvedActions { .. }
                | ClientError::Cbor(_),
            ) => {
                if permitted() {
                    let _ = self.drafts.replace_exact(marked, &self.file, permitted);
                }
                return true;
            }
            Err(_) => return true,
        };
        if permitted() {
            self.drafts
                .resolve_submission(marked, decision, live, permitted);
        }
        true
    }
}

#[cfg(all(test, feature = "testing", target_os = "linux"))]
mod held_reply;

// The original caller fixtures supply a synthetic answer without composing a wire request.
// They drive the same turn and exact removal, and cannot retire a marked submission.
#[cfg(feature = "testing")]
impl Drafts {
    /// Exercise a synthetic unmarked submission in the keeper tests.
    ///
    /// # Errors
    ///
    /// Reject a changed draft or a withdrawn pairing.
    pub async fn send_shown(
        &self,
        who: &Who,
        session_id: SessionId,
        shown: &ShownDraft,
        submit: impl std::future::Future<Output = Result<crate::commands::Settled>>,
    ) -> Result<crate::commands::Settled> {
        let pending = self.pending_send(who.device_id)?;
        let claim = self.claim_shown(who, session_id, shown).await?;
        if claim.file.submission.is_some() {
            return Err(changed_draft());
        }
        let answer = submit.await?;
        if !answer.answer_lost
            && answer.receipt.as_ref().map_or_else(
                || answer.value.is_some(),
                |receipt| receipt.state == ReceiptState::Applied,
            )
        {
            let _ = self.remove_exact(&claim.file, || pending.strong_count() != 0);
        }
        Ok(answer)
    }
}

#[cfg(all(test, feature = "testing", target_os = "linux"))]
mod tests {
    use super::super::stored_environments::example;
    use super::*;
    use kr_protocol::agent::{AgentMutationTarget, AgentSubject};
    use kr_protocol::ids::{ActorId, AgentBindingRevision, ApplicationInstanceId};
    use kr_protocol::scalars::{EndpointKey, TimestampMs, U64};
    use serde_json::{Value, json};
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    fn pairing(file: &DraftFile) -> PairingId {
        PairingId {
            device_id: file.device_id,
            host_device_id: DeviceId::new(Uuid::from_bytes([13; 16])),
            host_endpoint_id: EndpointKey::from_bytes([14; 32]),
        }
    }

    async fn prompt(
        paired: &Paired,
        file: &DraftFile,
        method: Method,
    ) -> (ComposedMutation, Receipt) {
        let application_instance_id = ApplicationInstanceId::new(kr_ipc::new_uuid());
        let binding_revision = AgentBindingRevision::new(13);
        let params = AgentPromptParams {
            target: AgentMutationTarget {
                subject: AgentSubject {
                    session_id: file.session_id,
                    application_instance_id,
                },
                binding_revision,
            },
            draft_id: Nullable(file.draft_id),
            text: Nullable::null(),
        };
        let mut target = file.target.clone();
        target.application_instance_id = Nullable::some(application_instance_id);
        target.agent_binding_revision = Nullable::some(binding_revision);
        let expected = std::collections::BTreeMap::from([(
            kr_protocol::action::DRAFT_REVISION_KEY,
            file.revision.unwrap(),
        )]);
        let composed = paired
            .session
            .compose(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                None,
                &expected,
                &params,
                MUTATION_TTL,
            )
            .await
            .unwrap();
        let actor_id = device_principal(&file.device_id);
        let receipt = Receipt {
            action_id: composed.action_id(),
            payload_digest: kr_protocol::digest::mutation_digest(composed.request(), &actor_id)
                .unwrap(),
            actor_id,
            method: method.into(),
            method_version: method.entry().version,
            state: ReceiptState::Applied,
            revision: U64::new(3),
            reason: Nullable::null(),
            accepted_deadline_ms: Nullable::null(),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: TimestampMs::new(9),
        };
        (composed, receipt)
    }

    fn storage(paired: &Paired, file: &DraftFile) -> (tempfile::TempDir, Drafts) {
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(crate::open_transfers::kept_in(root.path()));
        drafts.admit_fixture(paired);
        drafts.write(paired, file).unwrap();
        (root, drafts)
    }

    fn shown(file: &DraftFile) -> ShownDraft {
        let mut projected = file.clone();
        projected.keep_latest();
        ShownDraft {
            draft_id: projected.draft_id.unwrap(),
            revision: Nullable(projected.revision),
            transfer_ids: projected
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect(),
        }
    }

    #[tokio::test]
    async fn one_closed_marker_preserves_every_legacy_binding_and_unmarked_byte() {
        let (paired, file) = example(true);
        let original = serde_json::to_vec(&file).unwrap();
        assert!(json!(file).get("submission").is_none());
        let (composed, receipt) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let identity = pairing(&file);
        let marked = file.marked(&identity, &composed).unwrap();
        let (_root, drafts) = storage(&paired, &marked);
        let path = drafts.path(key_of_file(&file)).unwrap();
        let raw = std::fs::read(&path).unwrap();
        let kept = drafts.kept(&paired, file.session_id).unwrap();
        assert_eq!(kept.submitted_action_id, Some(receipt.action_id));
        assert_eq!(kept.attachments, file.attachments[1..]);
        assert_eq!(marked.attachments, file.attachments);
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        let mut projected = marked.clone();
        projected.keep_latest();
        assert!(projected.matches_receipt(&identity, receipt.action_id, &receipt));
        let mut unmarked = marked.clone();
        unmarked.set_submission(None);
        assert_eq!(serde_json::to_vec(&unmarked).unwrap(), original);
        let m = json!(marked);
        assert_eq!(m["submission"].as_object().unwrap().len(), 5);
        let delivery: Digest256 =
            serde_json::from_value(m["submission"]["delivery"].clone()).unwrap();
        let proof: Digest256 = serde_json::from_value(m["submission"]["proof"].clone()).unwrap();
        assert_ne!(delivery, proof);
        assert_eq!(m["version"], 2);
        for field in ["actionId", "delivery", "proof", "method", "methodVersion"] {
            assert!(m["submission"].get(field).is_some());
        }
        for case in 0..14 {
            let mut bad = m.clone();
            match case {
                0 => bad["version"] = json!(1),
                1 => bad["version"] = json!(3),
                2 => {
                    bad.as_object_mut().unwrap().remove("submission");
                }
                3 => bad["submission"] = Value::Null,
                4 => bad["submission"]["method"] = json!("draft.discard"),
                5 => bad["submission"]["methodVersion"] = json!(2),
                6 => bad["submission"]["body"] = json!("unexpected"),
                7 => bad["revision"] = Value::Null,
                8 => bad["submission"]["proof"] = json!("broken"),
                9 => bad["submission"]["delivery"] = json!("broken"),
                10 => bad["submission"]["delivery"] = Value::Null,
                11 => {
                    bad["submission"]
                        .as_object_mut()
                        .unwrap()
                        .remove("delivery");
                }
                12 => {
                    bad["submission"].as_object_mut().unwrap().remove("proof");
                }
                _ => {
                    bad["version"] = json!(1);
                    bad["submission"] = Value::Null;
                }
            }
            let bytes = serde_json::to_vec(&bad).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(
                drafts.kept(&paired, file.session_id).unwrap_err().message,
                NEWER_DRAFT
            );
            assert!(drafts.remove_exact(&marked, || true).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn the_proof_names_the_device_pairing_actor_scope_order_and_exact_call() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        for method in [Method::AgentPromptSubmit, Method::AgentPromptQueue] {
            let (composed, receipt) = prompt(&paired, &file, method).await;
            let marked = file.marked(&identity, &composed).unwrap();
            let action = receipt.action_id;
            assert!(marked.matches_receipt(&identity, action, &receipt));
            for case in 0..14 {
                let mut host = identity;
                let mut current = marked.clone();
                let mut reply = receipt.clone();
                let mut asked = action;
                match case {
                    0 => host.host_device_id = DeviceId::new(kr_ipc::new_uuid()),
                    1 => host.host_endpoint_id = EndpointKey::from_bytes([45; 32]),
                    2 => host.device_id = DeviceId::new(kr_ipc::new_uuid()),
                    3 => current.account = None,
                    4 => current.environment_id = EnvironmentId::new(kr_ipc::new_uuid()),
                    5 => current.session_id = SessionId::new(kr_ipc::new_uuid()),
                    6 => current.draft_id = Some(DraftId::new(kr_ipc::new_uuid())),
                    7 => current.revision = Some(DraftRevision::new(8)),
                    8 => current.attachments.swap(1, 2),
                    9 => reply.actor_id = ActorId::new("device:other").unwrap(),
                    10 => reply.action_id = ActionId::new(kr_ipc::new_uuid()),
                    11 => reply.method = Method::AgentTurnSteer.into(),
                    12 => reply.method_version = MethodVersion(2),
                    _ => asked = ActionId::new(kr_ipc::new_uuid()),
                }
                assert!(
                    !current.matches_receipt(&host, asked, &reply),
                    "field {case}"
                );
            }
            let mut different = receipt.clone();
            different.payload_digest = Digest256::from_bytes([0; 32]);
            assert!(!marked.matches_receipt(&identity, action, &different));
        }
    }

    #[tokio::test]
    async fn only_the_verified_applied_answer_removes_a_marked_draft() {
        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (_root, drafts) = storage(&paired, &file);
        let (composed, receipt) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let marked = file.marked(&identity, &composed).unwrap();
        let who = paired.who();
        let claim = drafts
            .claim_shown(&who, file.session_id, &shown(&file))
            .await
            .unwrap();
        for &state in ReceiptState::ALL {
            drafts.write(&paired, &marked).unwrap();
            let mut reply = receipt.clone();
            reply.state = state;
            claim.finish(
                &marked,
                &identity,
                &composed,
                &Ok(Answered::Receipt(Box::new(reply))),
                || true,
                || true,
            );
            let current = drafts.entry(&paired, file.session_id).unwrap();
            match state {
                ReceiptState::Applied => assert!(current.is_none()),
                ReceiptState::Refused | ReceiptState::Rejected => {
                    assert_eq!(current.as_ref(), Some(&file))
                }
                _ => assert_eq!(current.as_ref(), Some(&marked)),
            }
        }
        drafts.write(&paired, &marked).unwrap();
        let mut wrong = receipt.clone();
        wrong.payload_digest = Digest256::from_bytes([19; 32]);
        claim.finish(
            &marked,
            &identity,
            &composed,
            &Ok(Answered::Receipt(Box::new(wrong))),
            || true,
            || true,
        );
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&marked)
        );
        let answer = Ok(Answered::Receipt(Box::new(receipt)));
        claim.finish(&marked, &identity, &composed, &answer, || true, || false);
        assert!(answer.as_ref().unwrap().receipt().is_some());
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&marked)
        );
        claim.finish(&marked, &identity, &composed, &answer, || true, || true);
        assert!(drafts.entry(&paired, file.session_id).unwrap().is_none());
    }

    #[tokio::test]
    async fn replacement_and_withdrawal_fence_old_receipts_even_on_the_same_revision() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        let (_root, drafts) = storage(&paired, &file);
        let (a, earlier) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let (b, later) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let first = file.marked(&identity, &a).unwrap();
        let second = first.marked(&identity, &b).unwrap();
        assert_ne!(earlier.action_id, later.action_id);
        assert_eq!(first.attachments, second.attachments);
        assert_eq!(first.revision, second.revision);
        let claim = drafts
            .claim_shown(&paired.who(), file.session_id, &shown(&file))
            .await
            .unwrap();
        drafts.replace_exact(&file, &first, || true).unwrap();
        drafts.replace_exact(&first, &second, || true).unwrap();
        assert!(!second.matches_receipt(&identity, earlier.action_id, &earlier));
        assert!(second.matches_receipt(&identity, later.action_id, &later));
        claim.finish(
            &first,
            &identity,
            &a,
            &Ok(Answered::Receipt(Box::new(earlier))),
            || true,
            || true,
        );
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&second)
        );
        let token = drafts.pending_send(file.device_id).unwrap();
        drop(drafts.withdraw(file.device_id));
        assert!(
            drafts
                .remove_exact(&second, || token.strong_count() != 0)
                .is_err()
        );
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&second)
        );
        let current = drafts.pending_send(file.device_id).unwrap();
        drafts
            .remove_exact(&second, || current.strong_count() != 0)
            .unwrap();
        assert!(drafts.entry(&paired, file.session_id).unwrap().is_none());
    }

    #[tokio::test]
    async fn a_cancelled_marked_edit_or_bind_cannot_keep_old_removal_authority() {
        for editing in [true, false] {
            let (paired, file) = example(false);
            let identity = pairing(&file);
            let (sent, receipt) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
            let marked = file.marked(&identity, &sent).unwrap();
            let (_root, drafts) = storage(&paired, &marked);
            if editing {
                let mut write = Box::pin(drafts.set_text(
                    paired.clone(),
                    file.target.clone(),
                    file.session_id,
                    "separate edit".into(),
                    shown(&file),
                ));
                assert!(
                    poll_fn(|cx| Poll::Ready(write.as_mut().poll(cx)))
                        .await
                        .is_pending()
                );
            } else {
                let row = &file.attachments[0];
                let mut write = Box::pin(drafts.bind(
                    paired.clone(),
                    file.target.clone(),
                    Bind {
                        session_id: file.session_id,
                        transfer_id: row.handle.transfer_id,
                        text: String::new(),
                        contribution: AttachmentContribution {
                            operation_id: "attach".to_owned(),
                            accepted_media_types: vec![row.handle.declared_media_type.clone()],
                            max_byte_len: row.handle.byte_len,
                            max_count: U64::new(3),
                            model_media_capability: false,
                            insertion_method: row.insertion_method,
                            external_destination: row.external_destination.clone(),
                        },
                    },
                ));
                assert!(
                    poll_fn(|cx| Poll::Ready(write.as_mut().poll(cx)))
                        .await
                        .is_pending()
                );
            }
            let next = drafts.entry(&paired, file.session_id).unwrap().unwrap();
            assert!(drafts.try_turn(&paired, file.session_id).is_some());
            assert_eq!(next.version, MARKED_VERSION);
            assert!(next.revision.is_none());
            assert_eq!(next.submitted_action(), None);
            let saved = next.submission.as_ref().unwrap();
            assert!(!saved.proof.is_present());
            assert_eq!(saved.delivery, marked.submission.as_ref().unwrap().delivery);
            assert_eq!(next.attachments, file.attachments);
            assert!(next.matches_receipt(&identity, receipt.action_id, &receipt));
            drafts.resolve_submission(&next, Decision::Applied, || true, || true);
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap().unwrap(),
                next
            );
            let mut wrong = receipt.clone();
            wrong.payload_digest = Digest256::from_bytes([0; 32]);
            assert!(!next.matches_receipt(&identity, receipt.action_id, &wrong));
            assert!(drafts.remove_exact(&marked, || true).is_err());
        }
    }

    #[tokio::test]
    async fn unrelated_receipts_do_not_wait_for_the_turn_and_replacements_survive() {
        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (sent, receipt) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let marked = file.marked(&identity, &sent).unwrap();
        let data = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let drafts = state.paired_drafts();
        drafts.keep_at(crate::open_transfers::kept_in(data.path()));
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &marked).unwrap();
        let mut delivery = Delivery::new(
            &state,
            identity,
            state.paired_links().generation(),
            None,
            paired.who(),
            file.session_id,
        )
        .unwrap();
        let link = crate::standing::tests::setup_worker(file.environment_id, file.session_id, None);
        let turn = drafts.turn(&paired, file.session_id).await;
        let mut other = receipt.clone();
        other.action_id = ActionId::new(kr_ipc::new_uuid());
        let mut skip = Box::pin(delivery.retire(&link, other.action_id, &other));
        assert!(
            poll_fn(|cx| Poll::Ready(skip.as_mut().poll(cx)))
                .await
                .is_ready()
        );
        drop(skip);
        assert!(delivery.observe(&link, receipt.action_id).unwrap());
        let mut wait = Box::pin(delivery.retire(&link, receipt.action_id, &receipt));
        assert!(
            poll_fn(|cx| Poll::Ready(wait.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        drafts.replace_exact(&marked, &file, || true).unwrap();
        drop(turn);
        wait.await.unwrap();
        assert_eq!(drafts.entry(&paired, file.session_id).unwrap(), Some(file));
    }
    #[tokio::test]
    async fn losing_the_opening_after_publication_restores_only_the_exact_previous_record() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        let (old, _) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let (next, _) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let previous = file.marked(&identity, &old).unwrap();
        for before in [&file, &previous] {
            let (_root, drafts) = storage(&paired, before);
            let path = drafts.path(key_of_file(before)).unwrap();
            let original = std::fs::read(&path).unwrap();
            let claim = drafts
                .claim_shown(&paired.who(), file.session_id, &shown(before))
                .await
                .unwrap();
            let marked = before.marked(&identity, &next).unwrap();
            let failed = claim.prepare(
                &marked,
                || true,
                || true,
                || {
                    assert_eq!(
                        drafts
                            .kept(&paired, file.session_id)
                            .unwrap()
                            .submitted_action_id,
                        Some(next.action_id())
                    );
                    false
                },
            );
            assert_eq!(failed.unwrap_err().code, ErrorCode::DraftConflict);
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert!(paired.session.submitted_actions().await.is_empty());

            let mut replacement = file.clone();
            replacement.revision = Some(DraftRevision::new(9));
            let second = Drafts::default();
            second.keep_at(drafts.root().unwrap());
            claim
                .prepare(
                    &marked,
                    || true,
                    || true,
                    || {
                        second
                            .replace_exact(&marked, &replacement, || true)
                            .unwrap();
                        false
                    },
                )
                .expect_err("opening replaced");
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap().as_ref(),
                Some(&replacement)
            );
            assert!(paired.session.submitted_actions().await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_known_unsent_action_is_retracted_but_an_uncertain_write_keeps_its_marker() {
        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (sent, _) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let marked = file.marked(&identity, &sent).unwrap();
        let (_root, drafts) = storage(&paired, &file);
        let claim = drafts
            .claim_shown(&paired.who(), file.session_id, &shown(&file))
            .await
            .unwrap();
        claim.prepare(&marked, || true, || true, || true).unwrap();
        paired.session.close();
        let refused = paired.session.send_once(&sent).await;
        assert!(matches!(&refused, Err(ClientError::ConnectionEnded)));
        assert!(paired.session.submitted_actions().await.is_empty());
        claim.finish(&marked, &identity, &sent, &refused, || false, || true);
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&file)
        );
        claim.prepare(&marked, || true, || true, || true).unwrap();
        let lost = Err(ClientError::SubmissionUncertain {
            action_id: sent.action_id(),
        });
        claim.finish(&marked, &identity, &sent, &lost, || false, || true);
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&marked)
        );
        let denied = Err(ClientError::Host(kr_protocol::error::ProtocolError::new(
            ErrorCode::PermissionDenied,
            "refused",
        )));
        claim.finish(&marked, &identity, &sent, &denied, || false, || true);
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap().as_ref(),
            Some(&file)
        );
    }

    #[tokio::test]
    async fn only_a_matching_terminal_negative_can_clear_the_marker_without_a_live_link() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        let (sent, receipt) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let marked = file.marked(&identity, &sent).unwrap();
        let (_root, drafts) = storage(&paired, &marked);
        for &state in ReceiptState::ALL {
            drafts.write(&paired, &marked).unwrap();
            let mut reply = receipt.clone();
            reply.state = state;
            assert!(
                marked
                    .decision(&identity, ActionId::new(kr_ipc::new_uuid()), &reply)
                    .is_none()
            );
            if let Some(decision) = marked.decision(&identity, sent.action_id(), &reply) {
                drafts.resolve_submission(&marked, decision, || false, || true);
            }
            let expected = match state {
                ReceiptState::Rejected | ReceiptState::Refused => &file,
                _ => &marked,
            };
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap().as_ref(),
                Some(expected)
            );
            assert_eq!(
                drafts.kept(&paired, file.session_id).unwrap().attachments,
                file.attachments[1..]
            );
        }
    }

    #[tokio::test]
    async fn only_a_typed_acknowledgement_can_remove_its_own_copy_and_never_a_phone_note() {
        use crate::drafts::{DraftDesk, SaveParams};
        use kr_protocol::broker::ActionProvenance;
        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (sent, _) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let marked = file.marked(&identity, &sent).unwrap();
        let (root, drafts) = storage(&paired, &file);
        let mut other = file.clone();
        other.session_id = SessionId::new(kr_ipc::new_uuid());
        other.target.session_id = Nullable::some(other.session_id);
        other.draft_id = Some(DraftId::new(kr_ipc::new_uuid()));
        for row in &mut other.attachments {
            row.handle.session_id = Nullable::some(other.session_id);
        }
        drafts.write(&paired, &other).unwrap();
        let notes = DraftDesk::default();
        notes.keep_at(root.path().to_owned());
        let saved = notes
            .save(
                SaveParams {
                    id: None,
                    expected_revision: None,
                    session_id: file.session_id,
                    application_instance_id: None,
                    agent_binding_revision: None,
                    state: DraftState::Open,
                    text: "personal edit".to_owned(),
                    attachments: vec![],
                },
                TimestampMs::new(100),
            )
            .unwrap()
            .draft;
        let claim = drafts
            .claim_shown(&paired.who(), file.session_id, &shown(&file))
            .await
            .unwrap();
        claim.prepare(&marked, || true, || true, || true).unwrap();
        for (provenance, revision, live, removed) in [
            (ActionProvenance::TerminalInput, 13, true, false),
            (ActionProvenance::UpstreamTypedRpc, 14, true, false),
            (ActionProvenance::UpstreamTypedRpc, 13, false, false),
            (ActionProvenance::UpstreamTypedRpc, 13, true, true),
        ] {
            let result = AgentMutationResult {
                binding_revision: AgentBindingRevision::new(revision),
                provenance,
                upstream_request_id: Nullable::null(),
                turn_id: Nullable::null(),
            };
            let answer = Ok(Answered::Result(
                kr_protocol::envelope::ParamsValue::from_typed(&result).unwrap(),
            ));
            claim.finish(&marked, &identity, &sent, &answer, || live, || true);
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap().is_none(),
                removed
            );
            assert_eq!(
                drafts.entry(&paired, other.session_id).unwrap().as_ref(),
                Some(&other)
            );
            let copies = notes.read().unwrap();
            assert_eq!(copies.drafts.len(), 1);
            assert_eq!(copies.drafts[0].id, saved.id);
            assert_eq!(copies.drafts[0].text, "personal edit");
            assert_eq!(copies.drafts[0].revision, saved.revision);
        }
    }

    // Same original action and wrong digest. Only the time of the local lookup changes.
    #[tokio::test]
    async fn a_saved_edit_before_lookup_must_not_validate_a_bad_prompt_receipt() {
        use crate::drafts::{DraftDesk, SaveParams};

        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (sent, mut bad) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let marked = file.marked(&identity, &sent).unwrap();
        let action = sent.action_id();
        assert!(marked.matches_receipt(&identity, action, &bad));
        bad.payload_digest = Digest256::from_bytes([0; 32]);
        assert!(!marked.matches_receipt(&identity, action, &bad));

        let root = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let drafts = state.paired_drafts();
        drafts.keep_at(crate::open_transfers::kept_in(root.path()));
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &marked).unwrap();
        let link = crate::standing::tests::setup_worker(file.environment_id, file.session_id, None);
        let lookup = || {
            let mut delivery = Delivery::new(
                &state,
                identity,
                state.paired_links().generation(),
                None,
                paired.who(),
                file.session_id,
            )
            .unwrap();
            assert!(delivery.observe(&link, action).unwrap());
            delivery
        };
        let earlier = lookup();
        let notes = DraftDesk::default();
        notes.keep_at(root.path().to_owned());
        let note = notes
            .save(
                SaveParams {
                    id: None,
                    expected_revision: None,
                    session_id: file.session_id,
                    application_instance_id: None,
                    agent_binding_revision: None,
                    state: DraftState::Open,
                    text: "independent edit".to_owned(),
                    attachments: vec![],
                },
                TimestampMs::new(100),
            )
            .unwrap()
            .draft;
        let mut current = drafts.entry(&paired, file.session_id).unwrap().unwrap();
        let revision = current.revision.unwrap();
        let edited = DraftRecord {
            draft_id: current.draft_id.unwrap(),
            environment_id: current.environment_id,
            revision: DraftRevision::new(revision.get() + 1),
            device_id: Nullable::some(paired.device_id),
            session_id: Nullable::some(current.session_id),
            application_instance_id: Nullable::null(),
            state: DraftState::Open,
            text: note.text.clone(),
            attachments: drafts.kept(&paired, file.session_id).unwrap().attachments,
            created_at_ms: TimestampMs::new(10),
            updated_at_ms: TimestampMs::new(101),
        };
        drafts
            .save_reply(&paired, &mut current, revision, &edited, None)
            .unwrap();
        let saved = drafts.kept(&paired, file.session_id).unwrap();
        assert_eq!(saved.revision, Some(edited.revision));
        assert_eq!(saved.attachments, edited.attachments);
        assert!(saved.submitted_action_id.is_none());
        let path = drafts.path(key_of_file(&file)).unwrap();
        let bytes = std::fs::read(&path).unwrap();

        let later = lookup();
        let control = earlier.retire(&link, action, &bad).await.unwrap_err();
        assert_eq!(control.code, ErrorCode::OutcomeUnknown);
        let verdict = later.retire(&link, action, &bad).await;

        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let copies = notes.read().unwrap();
        assert_eq!(copies.drafts.len(), 1);
        assert_eq!(copies.drafts[0].id, note.id);
        assert_eq!(copies.drafts[0].revision, note.revision);
        assert_eq!(copies.drafts[0].text, note.text);
        assert!(paired.session.submitted_actions().await.is_empty());
        assert!(link.session.submitted_actions().await.is_empty());
        assert_eq!(
            verdict.expect_err("bad digest passed after edit").code,
            ErrorCode::OutcomeUnknown
        );
    }

    #[tokio::test]
    async fn a_retired_record_checks_only_a_fresh_applied_receipt_and_forget_removes_it() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        let (sent, receipt) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let mut marked = file.marked(&identity, &sent).unwrap();
        let local = format!("local:{}:{}", file.session_id, kr_ipc::new_uuid());
        marked.submission.as_mut().unwrap().local_id = Some(local.clone());
        let (_root, drafts) = storage(&paired, &marked);
        let path = drafts.path(key_of_file(&marked)).unwrap();
        let active = std::fs::read(&path).unwrap();
        assert_eq!(
            drafts
                .kept(&paired, file.session_id)
                .unwrap()
                .submitted_local_id,
            Some(local)
        );
        assert!(drafts.retire_exact(&marked, || false).is_err());
        assert_eq!(active, std::fs::read(&path).unwrap());
        drafts.retire_exact(&marked, || true).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let record: Retired = serde_json::from_slice(&saved).unwrap();
        assert!(serde_json::from_slice::<DraftFile>(&saved).is_err());
        assert!(record.matches(&identity, receipt.action_id, &receipt));
        assert!(drafts.entry(&paired, file.session_id).unwrap().is_none());
        for &state in ReceiptState::ALL {
            let mut changed = receipt.clone();
            changed.state = state;
            assert_eq!(
                record.matches(&identity, receipt.action_id, &changed),
                state == ReceiptState::Applied
            );
        }
        let mut bad = receipt.clone();
        bad.payload_digest = Digest256::from_bytes([0; 32]);
        assert!(!record.matches(&identity, receipt.action_id, &bad));
        let mut host = identity;
        host.host_endpoint_id = EndpointKey::from_bytes([18; 32]);
        assert!(!record.matches(&host, receipt.action_id, &receipt));
        assert!(!record.matches(&identity, ActionId::new(kr_ipc::new_uuid()), &receipt));
        for (key, value) in [
            ("version", json!(1)),
            ("attachments", json!([])),
            ("retired", Value::Null),
            ("delivery", json!("invalid")),
            ("account", json!("invalid")),
            ("submission", Value::Null),
        ] {
            let mut changed: Value = serde_json::from_slice(&saved).unwrap();
            changed[key] = value;
            let bytes = serde_json::to_vec(&changed).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(
                drafts.kept(&paired, file.session_id).unwrap_err().message,
                NEWER_DRAFT
            );
            assert!(drafts.write(&paired, &file).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::write(&path, &saved).unwrap();
        drafts.withdraw(DeviceId::new(kr_ipc::new_uuid())).clean();
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        drafts.withdraw(file.device_id).clean();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn an_old_retirement_cannot_replace_a_newer_proof_or_an_active_entry() {
        let (paired, file) = example(false);
        let identity = pairing(&file);
        let (a, _) = prompt(&paired, &file, Method::AgentPromptSubmit).await;
        let (b, _) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let first = file.marked(&identity, &a).unwrap();
        let second = file.marked(&identity, &b).unwrap();
        let (_root, drafts) = storage(&paired, &first);
        drafts.retire_exact(&first, || true).unwrap();
        let old = drafts.slot(&paired, file.session_id).unwrap();
        drafts.write(&paired, &second).unwrap();
        assert!(drafts.retire_exact(&first, || true).is_err());
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap(),
            Some(second.clone())
        );
        drafts.retire_exact(&second, || true).unwrap();
        assert!(drafts.write_slot(&paired, old.record(), &file).is_err());
        drafts.write(&paired, &file).unwrap();
        drafts.remove_main(&paired, &file).unwrap();
        assert!(matches!(
            drafts.slot(&paired, file.session_id).unwrap(),
            Read::Absent
        ));
    }
    #[tokio::test]
    async fn detached_negative_requires_a_live_owner_and_the_exact_record() {
        let (paired, file) = example(true);
        let identity = pairing(&file);
        let (sent, receipt) = prompt(&paired, &file, Method::AgentPromptQueue).await;
        let mut detached = file.marked(&identity, &sent).unwrap();
        detached.detach_submission();
        detached.revision = Some(DraftRevision::new(file.revision.unwrap().get() + 1));
        let mut plain = detached.clone();
        plain.set_submission(None);
        let (_root, drafts) = storage(&paired, &detached);
        for &state in ReceiptState::ALL {
            let mut response = receipt.clone();
            response.state = state;
            let decision = detached
                .decision(&identity, sent.action_id(), &response)
                .unwrap();
            assert!(
                detached
                    .decision(&identity, ActionId::new(kr_ipc::new_uuid()), &response)
                    .is_none()
            );
            let mut bad = response.clone();
            bad.payload_digest = Digest256::from_bytes([0; 32]);
            assert!(
                detached
                    .decision(&identity, sent.action_id(), &bad)
                    .is_none()
            );
            for (live, allowed) in [(false, true), (true, false), (true, true)] {
                drafts.write(&paired, &detached).unwrap();
                drafts.resolve_submission(&detached, decision, || live, || allowed);
                let removed = allowed
                    && live
                    && matches!(state, ReceiptState::Refused | ReceiptState::Rejected);
                let wanted = if removed { &plain } else { &detached };
                assert_eq!(
                    drafts.entry(&paired, file.session_id).unwrap().as_ref(),
                    Some(wanted),
                    "detached receipt {state:?} live={live} allowed={allowed}"
                );
            }
        }
        let mut replacement = detached.clone();
        replacement.attachments.swap(0, 1);
        assert_ne!(detached, replacement);
        drafts.write(&paired, &replacement).unwrap();
        drafts.resolve_submission(&detached, Decision::Refused, || true, || true);
        assert_eq!(
            drafts.entry(&paired, file.session_id).unwrap(),
            Some(replacement)
        );
    }
}
