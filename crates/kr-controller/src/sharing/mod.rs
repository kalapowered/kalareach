//! Sharing: roles compiled to grants, single-use invitations, and transfer of control.
//!
//! [`crate::grants`] answers "may this request happen?". This module answers "what does the person
//! who is sharing actually get to choose, and what are they shown before they choose it?".
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`roles`] | Compiling a role selection into explicit actions and history, and the delegation rule |
//! | [`invitation`] | Single-use expiring invitations and the preview their issuer accepted |
//! | [`transfer`] | Handing control of a session to another device |
//!
//! [`SharingService`] is the three of them together, because the sharing method group acts on all
//! three in one transition: a `grant.create` writes a grant, records the invitation and keeps the
//! preview, and any one of those failing has to leave none of them behind.
//!
//! # Owner confirmation
//!
//! Section 23 puts owner confirmation on "persistent enlargement". [`requires_owner_confirmation`]
//! is that phrase as code: a grant that never expires **and** carries a right the recipient does
//! not already hold. Both halves matter. A one-hour invitation is not persistent however wide it
//! is, and re-issuing what a device already holds enlarges nothing. Transfer of control is
//! separate and always confirmed, because it changes who the owner is.

pub mod confirmation;
pub mod invitation;
pub mod roles;
pub mod transfer;

use kr_protocol::confirmation::TransferControlPlan;
use kr_protocol::grant::{Grant, GrantExpiry};
use kr_protocol::ids::{
    AuthorityRevision, DeviceId, EnvironmentId, GrantId, InvitationId, SessionId,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::sharing::{
    AuthorityNotice, GrantCreateResult, GrantListResult, GrantState, InvitationPreview,
    LiveScreenPreview, NamedApprovalPreview, NamedQuestionPreview, RoleSelection,
};

use crate::error::{ControllerError, Result};
use crate::grants::{GrantDirectory, GrantRecord, GrantRevocation};

pub use confirmation::{ConfirmedAction, ExactAction, OwnerConfirmations};
pub use invitation::InvitationRecord;
pub use transfer::{ControlTransfer, TransferWrite};

/// What the issuer supplies when it shares a session.
#[derive(Clone, Debug)]
pub struct ShareRequest {
    /// The invitation's identity, allocated by the host.
    pub invitation_id: InvitationId,
    /// The grant's identity, allocated by the host.
    pub grant_id: GrantId,
    /// The environment the session lives in.
    pub environment_id: EnvironmentId,
    /// The session being shared.
    pub session_id: SessionId,
    /// The device issuing the invitation.
    pub issuer_device_id: DeviceId,
    /// The device it is issued to.
    pub recipient_device_id: DeviceId,
    /// The grant the issuer is delegating from, when it is delegating.
    pub parent_grant_id: Option<GrantId>,
    /// The role and the explicit choices on top of it.
    pub selection: RoleSelection,
    /// The invitation's lifetime. `None` takes section 10's one-hour default.
    pub lifetime_ms: Option<u64>,
    /// The notices the issuer states it was shown and accepted.
    ///
    /// Checked against what the grant actually carries. Section 25 makes a controller's terminal
    /// input conditional on the issuer accepting its account-level implications, and this is where
    /// that acceptance is a fact rather than a hope about the user interface.
    pub accepted_notices: CanonicalSet<AuthorityNotice>,
    /// The live screen as it stands, when the issuer included it.
    pub live_screen: Option<LiveScreenPreview>,
    /// The current questions the invitation names.
    pub named_questions: Vec<NamedQuestionPreview>,
    /// The current approval requests it names.
    pub named_approvals: Vec<NamedApprovalPreview>,
    /// The authority revision the host is issuing under.
    pub authority_revision: AuthorityRevision,
    /// Whether an owner confirmation has been completed for this exact request.
    pub owner_confirmed: bool,
    /// The host's current time, in UTC milliseconds.
    pub now_ms: u64,
}

/// The sharing service: grants, invitations and transfers in one place.
#[derive(Debug)]
pub struct SharingService {
    grants: GrantDirectory,
    /// This host's own device identity.
    ///
    /// The one issuer that may write a grant without delegating from one. Everything else has to
    /// name a parent it holds, which is what stops a device issuing authority out of nothing.
    host_device_id: DeviceId,
    /// The host's order counter and its boot, which every grant's start point is read from.
    boot: crate::boots::BootClock,
}

impl SharingService {
    /// Builds a service over an open grant directory and invitation ledger. A grant's access
    /// begins at a reading of the order counter of `boot`.
    #[must_use]
    pub const fn new(
        grants: GrantDirectory,
        host_device_id: DeviceId,
        boot: crate::boots::BootClock,
    ) -> Self {
        Self {
            grants,
            host_device_id,
            boot,
        }
    }

    /// Opens both stores in memory, which is what a test uses.
    ///
    /// # Errors
    ///
    /// Returns an error when either store cannot be created.
    #[cfg(any(test, feature = "testing"))]
    pub fn in_memory(host_device_id: DeviceId) -> Result<Self> {
        // A boot of its own: the machine's order counter, and an epoch no daemon has.
        let boot = crate::boots::BootClock::new(
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
            kr_protocol::ids::BootEpoch::new(0),
        );
        Ok(Self::new(
            GrantDirectory::in_memory()?,
            host_device_id,
            boot,
        ))
    }

    /// This host's own device identity.
    #[must_use]
    pub const fn host_device_id(&self) -> DeviceId {
        self.host_device_id
    }

    /// The grant directory.
    #[must_use]
    pub const fn grants(&self) -> &GrantDirectory {
        &self.grants
    }

    /// One invitation's record.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    #[cfg(any(test, feature = "testing"))]
    pub fn invitation(&self, invitation_id: InvitationId) -> Result<Option<InvitationRecord>> {
        self.grants.invitation(invitation_id)
    }

    /// Builds the preview an issuer sees before anything is written.
    ///
    /// Nothing durable happens here. Section 25 requires the issuer to be shown what is being
    /// shared, and a preview computed by the same code that will write the grant is the only kind
    /// worth showing: a preview built separately would describe an intention rather than the
    /// effect.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the lifetime is outside its bound.
    pub fn preview(&self, request: &ShareRequest) -> Result<InvitationPreview> {
        // Nothing enters a grant's scope that the issuer was not shown. Section 25 requires the
        // preview to show what is being shared, so a selection naming a question, an approval or
        // the live screen has to arrive with text beside it, naming the same things in both
        // directions: a host that accepted a bare identifier would be sharing something nobody
        // previewed.
        //
        // What this checks is agreement, not currency. Whether the text is what that question says
        // right now, and whether the question is still open, is the caller's to establish from the
        // session that owns it; this service does not hold questions and cannot ask. A caller that
        // supplies stale text produces an invitation whose preview is stale, and the requirement
        // that it not do so is stated here rather than enforced here.
        for question_id in &request.selection.named_questions {
            if !request
                .named_questions
                .iter()
                .any(|preview| preview.question_id == *question_id)
            {
                return Err(ControllerError::InvalidArgument(
                    "this invitation names a question the issuer was not shown".to_owned(),
                ));
            }
        }
        for resource_id in &request.selection.named_approvals {
            if !request
                .named_approvals
                .iter()
                .any(|preview| preview.resource_id == *resource_id)
            {
                return Err(ControllerError::InvalidArgument(
                    "this invitation names an approval the issuer was not shown".to_owned(),
                ));
            }
        }
        // And the other way: a preview of something the selection does not name is a preview of
        // something that is not being shared, which is as misleading as the first case.
        for preview in &request.named_questions {
            if !request
                .selection
                .named_questions
                .contains(&preview.question_id)
            {
                return Err(ControllerError::InvalidArgument(
                    "this invitation previews a question it does not name".to_owned(),
                ));
            }
        }
        for preview in &request.named_approvals {
            if !request
                .selection
                .named_approvals
                .contains(&preview.resource_id)
            {
                return Err(ControllerError::InvalidArgument(
                    "this invitation previews an approval it does not name".to_owned(),
                ));
            }
        }
        if request.selection.include_live_screen && request.live_screen.is_none() {
            return Err(ControllerError::InvalidArgument(
                "this invitation includes the live screen and the issuer was shown none".to_owned(),
            ));
        }
        if !request.selection.include_live_screen && request.live_screen.is_some() {
            return Err(ControllerError::InvalidArgument(
                "this invitation previews a screen it does not include".to_owned(),
            ));
        }
        // A preview that was cut shows the issuer less than the recipient will read, which is the
        // thing the preview is there to prevent.
        if request
            .live_screen
            .as_ref()
            .is_some_and(|screen| screen.truncated)
        {
            return Err(ControllerError::InvalidArgument(
                "the screen this invitation includes is larger than a preview shows, so its issuer \
                 would not be shown all of it"
                    .to_owned(),
            ));
        }
        let proposed = roles::compile(
            &request.selection,
            request.session_id,
            request.lifetime_ms,
            request.now_ms,
        )?;
        let expires_at_ms = match proposed.expiry {
            GrantExpiry::At { expires_at_ms } => expires_at_ms,
            GrantExpiry::Never => {
                return Err(ControllerError::InvalidArgument(
                    "a session invitation expires; persistent access needs owner pairing"
                        .to_owned(),
                ));
            }
        };
        let live_screen = if request.selection.include_live_screen {
            Nullable(request.live_screen.clone())
        } else {
            Nullable::null()
        };
        Ok(InvitationPreview {
            invitation_id: request.invitation_id,
            session_id: request.session_id,
            environment_id: request.environment_id,
            role: request.selection.role,
            actions: proposed.actions.clone(),
            history: proposed.history.clone(),
            expires_at_ms,
            live_screen,
            named_questions: request.named_questions.clone(),
            named_approvals: request.named_approvals.clone(),
            notices: AuthorityNotice::for_actions(&proposed.actions),
            // Section 25: new recipients do not receive historical attachment keys automatically.
            // The field is here so the issuer is told, rather than left to assume either way.
            historical_attachment_keys: false,
            single_use: true,
        })
    }

    /// Shares a session: writes the grant, records the invitation, keeps the preview.
    ///
    /// The order is the order the checks have to happen in. The preview is computed first, because
    /// everything after it is decided against what the issuer was shown. The issuer's acceptance
    /// is checked next, so a surface that showed a softer set of notices than the grant carries
    /// cannot get the grant written. Then the delegation rule, then owner confirmation, then the
    /// two writes.
    ///
    /// The session's worker is not looked at here: the gate on a share for a session whose worker
    /// the host does not hold is in the controller's `grant.create`, not in this type or the store.
    /// A caller must run that check first (`grant.create` does, before it asks the worker for
    /// anything), or the grant is written for a session the host cannot answer for.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the issuer accepted a different set of
    /// notices, when the delegation would exceed its parent, when a persistent enlargement arrives
    /// without owner confirmation, or when `still_admitted` refuses.
    ///
    /// `still_admitted` is run inside the transaction that writes the grant, with the store's lock
    /// held and before anything is written: the checks above and the wait for that lock both take
    /// time, and a request admitted with a deadline can run out of it in between.
    pub fn share(
        &self,
        request: &ShareRequest,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<GrantCreateResult> {
        let preview = self.preview(request)?;

        if request.accepted_notices != preview.notices {
            return Err(ControllerError::PermissionDenied {
                detail: "the issuer accepted a different set of consequences from the ones this \
                         grant carries"
                    .to_owned(),
            });
        }

        let mut grant = Grant {
            grant_id: request.grant_id,
            parent_grant_id: Nullable(request.parent_grant_id),
            issuer_device_id: request.issuer_device_id,
            recipient_device_id: request.recipient_device_id,
            authority_revision: request.authority_revision,
            environment_selector: kr_protocol::grant::EnvironmentSelector::These {
                environment_ids: [request.environment_id].into_iter().collect(),
            },
            session_selector: kr_protocol::grant::SessionSelector::These {
                session_ids: [request.session_id].into_iter().collect(),
            },
            actions: preview.actions.clone(),
            history: preview.history.clone(),
            expiry: GrantExpiry::At {
                expires_at_ms: preview.expires_at_ms,
            },
            organisation: Nullable::null(),
        };

        match request.parent_grant_id {
            Some(parent_grant_id) => {
                let parent = self.delegating_parent(
                    request.issuer_device_id,
                    parent_grant_id,
                    request.now_ms,
                )?;
                // A delegation inherits its parent's organisation requirement. Dropping it would
                // be a way to turn an organisation-scoped grant into a personal one.
                grant.organisation = parent.grant.organisation;
                roles::check_delegation(&grant, &parent.grant)?;
            }
            // No parent. Only this host's own device issues from its own authority; anything else
            // would be a device writing a grant nothing authorised.
            None => {
                if request.issuer_device_id != self.host_device_id {
                    return Err(ControllerError::PermissionDenied {
                        detail: "only this host issues a grant that delegates from nothing"
                            .to_owned(),
                    });
                }
            }
        }

        let held = self.grants_held_by(request.recipient_device_id, request.now_ms)?;
        if requires_owner_confirmation(&grant, &held) && !request.owner_confirmed {
            return Err(ControllerError::PermissionDenied {
                detail: "a persistent enlargement of a device's authority needs the owner's \
                         confirmation"
                    .to_owned(),
            });
        }

        // The grant and its invitation are one commit. The grant is a **proposal**: it authorises
        // nothing until the device it names redeems the invitation that carries it.
        self.grants.issue_shared(
            &GrantRecord {
                grant: grant.clone(),
                session_id: Some(request.session_id),
                issued_at_ms: request.now_ms,
                activated_at_ms: None,
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            &preview,
            request.issuer_device_id,
            request.now_ms,
            &self.boot,
            None,
            still_admitted,
        )?;

        Ok(GrantCreateResult {
            grant,
            preview,
            authority_revision: request.authority_revision,
        })
    }

    /// The grant `issuer` delegates from, once it is shown to hold it and to be allowed to pass
    /// it on.
    ///
    /// The issuer has to *hold* the parent. Naming one is not holding one: without this check any
    /// device that learned a grant identifier could delegate from somebody else's authority, and
    /// the structural narrowing check that follows would happily agree. The parent has to be
    /// standing, under the store's own rule on both of its deadlines, so no expiry is answered from
    /// a reading this host has not written down (the store decides it again where the delegation is
    /// written, so a parent that runs out while this waits is found expired there). And sharing is
    /// its own right: holding the rights a grant contains is not authority to hand them on, which
    /// is what section 23 means by "current issuer/delegation authority" being separate from the
    /// grant's contents.
    fn delegating_parent(
        &self,
        issuer: DeviceId,
        parent_grant_id: GrantId,
        now_ms: u64,
    ) -> Result<GrantRecord> {
        let parent = self.grants.record(parent_grant_id)?.ok_or_else(|| {
            ControllerError::PermissionDenied {
                detail: "this host holds no such parent grant".to_owned(),
            }
        })?;
        if parent.grant.recipient_device_id != issuer {
            return Err(ControllerError::PermissionDenied {
                detail: "that grant belongs to another device, so this one cannot delegate from it"
                    .to_owned(),
            });
        }
        if parent.revoked_at_ms.is_some() {
            return Err(ControllerError::PermissionDenied {
                detail: "the grant this one delegates from has been revoked".to_owned(),
            });
        }
        if self.grants.lapsed(&parent, now_ms)? {
            return Err(ControllerError::PermissionDenied {
                detail: "the grant this one delegates from has expired".to_owned(),
            });
        }
        if !parent.grant.permits(ActionRight::SessionShare) {
            return Err(ControllerError::PermissionDenied {
                detail: "delegating a grant needs session.share".to_owned(),
            });
        }
        Ok(parent)
    }

    /// Whether the delegation `request` asks for is one its issuer may make from the grant it
    /// holds, decided from the grants alone.
    ///
    /// This is [`Self::share`]'s delegation rule without its preview, so a caller can decide it
    /// before it reads anything of the session for the preview: what an issuer is shown is limited
    /// to what the grant it delegates from reaches, and a request that exceeds that parent is
    /// refused before any of the session's text is read for it. Only the request's issuer, parent,
    /// session, selection, lifetime and time are read; the previews it carries are not.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the request names no parent, when the
    /// issuer does not hold the parent or the parent cannot be passed on, and when the delegation
    /// would exceed it; and [`ControllerError::InvalidArgument`] when the lifetime is outside its
    /// bound.
    pub fn delegation_allowed(&self, request: &ShareRequest) -> Result<()> {
        let Some(parent_grant_id) = request.parent_grant_id else {
            return Err(ControllerError::PermissionDenied {
                detail: "a device delegates from a grant it holds, and none was named".to_owned(),
            });
        };
        let proposed = roles::compile(
            &request.selection,
            request.session_id,
            request.lifetime_ms,
            request.now_ms,
        )?;
        let parent =
            self.delegating_parent(request.issuer_device_id, parent_grant_id, request.now_ms)?;
        let child = Grant {
            grant_id: request.grant_id,
            parent_grant_id: Nullable::some(parent_grant_id),
            issuer_device_id: request.issuer_device_id,
            recipient_device_id: request.recipient_device_id,
            authority_revision: request.authority_revision,
            environment_selector: kr_protocol::grant::EnvironmentSelector::These {
                environment_ids: [request.environment_id].into_iter().collect(),
            },
            session_selector: proposed.session_selector,
            actions: proposed.actions,
            history: proposed.history,
            expiry: proposed.expiry,
            organisation: parent.grant.organisation,
        };
        roles::check_delegation(&child, &parent.grant)
    }

    /// What a share that wrote `grant_id` and `invitation_id` produced, when both are here.
    ///
    /// This is how a retry of a share whose attempt ended before it recorded its answer is
    /// answered: from what the attempt wrote, rather than by proposing the grant again. The two
    /// are one commit, so finding both is finding the whole of what the share did, and a share
    /// whose identities are derived from its action is found by the action alone.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    pub fn shared(
        &self,
        grant_id: GrantId,
        invitation_id: InvitationId,
    ) -> Result<Option<GrantCreateResult>> {
        let Some(written) = self.grants.record(grant_id)? else {
            return Ok(None);
        };
        let Some(invitation) = self.grants.invitation(invitation_id)? else {
            return Ok(None);
        };
        if invitation.grant_id != grant_id {
            return Ok(None);
        }
        Ok(Some(GrantCreateResult {
            authority_revision: written.grant.authority_revision,
            grant: written.grant,
            preview: invitation.preview,
        }))
    }

    /// Whether a share wrote the identities that a build before share identities were scoped to the
    /// actor derived from `action`.
    ///
    /// A registry such a build wrote can hold a share whose claim never recorded its answer, and
    /// the identities the claim's actor now derives do not find it. So where a share is absent
    /// under the current identities, this says whether it is present under those, which the host
    /// cannot attribute to the actor, so what became of the action is not known.
    ///
    /// Remove this once no supported release can open a registry written by a build that derived a
    /// share's identities from the action alone.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    pub(crate) fn shared_under_earlier_identities(
        &self,
        action: kr_protocol::scalars::Uuid,
    ) -> Result<bool> {
        let (grant_id, invitation_id) = earlier_share_identities(action);
        Ok(self.shared(grant_id, invitation_id)?.is_some())
    }

    /// Redeems an invitation and activates the grant it carries, once.
    ///
    /// Section 25: an invitation is single use. Redemption is where that is true of the *grant*:
    /// the ledger's row and the grant's activation are one commit, the redeeming device has to be
    /// the one the invitation names, and a second attempt by anybody finds the work done. An
    /// invitation that was withdrawn or has expired activates nothing, so withdrawing one is a
    /// complete answer rather than a note beside a live grant.
    ///
    /// `still_admitted` is run inside the commit, before anything is written, and `claim` is the
    /// hold of the action performing the redemption, when an action performs it: the answer is
    /// written beside it in the same commit ([`GrantDirectory::redeem`]).
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the invitation is unknown or names
    /// another device, and, for the device it names, when it was withdrawn, has expired or has
    /// already been redeemed.
    pub fn redeem(
        &self,
        invitation_id: InvitationId,
        device_id: DeviceId,
        now_ms: u64,
        reached: &std::collections::BTreeSet<kr_protocol::ids::SessionId>,
        still_admitted: impl FnOnce() -> Result<()>,
        claim: Option<&crate::grants::ClaimHold>,
    ) -> Result<Grant> {
        self.grants.redeem(
            invitation_id,
            device_id,
            now_ms,
            &self.boot,
            reached,
            still_admitted,
            claim,
        )
    }

    /// Transfers control of a session from one device to another, in one commit.
    ///
    /// Two effects that have to happen together: the recipient receives the transferring device's
    /// authority over the session, and the transferring device's grant is revoked. It is not a
    /// delegation, since the issuer does not keep what it hands over, so it is its own operation,
    /// and section 23 requires an owner's confirmation for it because it changes who holds
    /// authority.
    ///
    /// The grant it issues is the one `plan` builds, so what is written is what the owner
    /// confirmed, and it is active immediately. There is no invitation to redeem: the owner
    /// confirming the transfer *is* the ceremony, and a transfer that left the recipient holding a
    /// proposal would leave the session with nobody in control. It keeps the issuer and the parent
    /// of the grant it replaces, and ends no later than that grant does on the continuous clock.
    ///
    /// The source is re-read and re-checked inside the transaction, so two transfers of one grant
    /// produce one replacement and one refusal. `still_admitted` is run there too, with the
    /// store's lock held and before anything is written: the wait for that lock can outlast the
    /// admission the transfer was accepted under.
    ///
    /// `confirmation` is the owner's, already verified against the ceremony's challenge by the
    /// caller. This takes evidence rather than a flag, because a Boolean is something any caller
    /// can construct and a confirmation is not.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] when the transferring device does not hold
    /// the grant the plan names at the moment the transaction reads it, when the plan hands over
    /// more than that grant carries, or when the confirmation is about another transfer, was
    /// accepted for another host or boot, or has run out.
    pub fn transfer_control(
        &self,
        plan: &TransferControlPlan,
        confirmation: &ConfirmedAction,
        clock: &dyn kr_pairing::platform::PairingClock,
        write: TransferWrite<'_>,
        still_admitted: impl FnOnce() -> Result<()>,
    ) -> Result<ControlTransfer> {
        let digest = plan
            .action_digest()
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // Against **this** host. Evidence accepted for another host, in another boot, or past the
        // ceremony's own lifetime authorises nothing here. It is checked twice: once now, so an
        // obviously stale confirmation is refused before anything is read, and again inside the
        // transaction, because the deadline can pass while this waits for the store's lock and a
        // check before a wait proves only what was true before the wait.
        confirmation.covers(digest, self.host_device_id, clock, "transfer")?;
        let issued = plan.replacement(write.authority_revision);
        let replacement = GrantRecord {
            grant: issued.clone(),
            // The session the plan names, so a listing that filters by session finds it. Copying a
            // broad source's `None` would leave the replacement out of the very list its recipient
            // would look in.
            session_id: Some(plan.session_id),
            issued_at_ms: write.now_ms,
            // Active on issue. The confirmation is the ceremony; there is nothing left to redeem.
            activated_at_ms: Some(write.now_ms),
            revoked_at_ms: None,
            revoked_by_parent: None,
        };
        let host_device_id = self.host_device_id;
        let revoked = self.grants.transfer(
            plan.source_grant_id,
            &replacement,
            write.now_ms,
            &self.boot,
            write.reached,
            |source| {
                still_admitted()?;
                // Again, inside the transaction. The check above happened before the store's lock
                // was taken, and a confirmation's deadline is short enough that a wait for that
                // lock can outlast it.
                confirmation.covers(digest, host_device_id, clock, "transfer")?;
                transfer::check_transfer(plan, &source.grant)
            },
            write.claim,
        )?;
        Ok(ControlTransfer {
            plan: plan.clone(),
            issued,
            revoked,
        })
    }

    /// Revokes a grant and its descendants.
    ///
    /// `still_admitted` is as [`Self::share`]: run inside the transaction, before anything is
    /// withdrawn. `claim` is the hold of the action performing the revocation, when an action
    /// performs it, and what it withdrew is written beside that claim in the same transaction
    /// ([`GrantDirectory::revoke_claimed`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read or written, when `still_admitted` refuses,
    /// or when the claim cannot take the record.
    pub fn revoke(
        &self,
        grant_id: GrantId,
        scope: crate::grants::Scope,
        now_ms: u64,
        still_admitted: impl FnOnce() -> Result<()>,
        claim: Option<&crate::grants::ClaimHold>,
    ) -> Result<GrantRevocation> {
        self.grants
            .revoke_claimed(grant_id, scope, now_ms, still_admitted, claim)
    }

    /// Lists the grants one issuer may see.
    ///
    /// An issuer sees the grants it issued and their descendants, which is exactly the set its own
    /// delegation authority reaches. Holding a right that a grant happens to contain is not
    /// authority over the grant, so it does not widen this list.
    ///
    /// Whether a grant has run out is decided on its anchor on the continuous clock and on its
    /// expiry in UTC under the host's floor, with the end on record ([`GrantDirectory::lapsed`]).
    /// A list that read the wall clock alone could call a grant active that the host has already
    /// found ended, and a grant that ended never revives.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read, `CLOCK_UNTRUSTED` when an expiring grant
    /// with no end on record has no anchor in this boot and the clock cannot give it one, or while
    /// this boot's clock continuity is lost, and a `STORAGE_UNAVAILABLE` refusal while the clock
    /// floor a grant's expiry is decided on is owed its record, and while an end found cannot be
    /// written down.
    pub fn list_for_issuer(
        &self,
        issuer_device_id: DeviceId,
        session_id: Option<SessionId>,
        include_resolved: bool,
        now_ms: u64,
    ) -> Result<GrantListResult> {
        let all = self.grants.records()?;
        // The host owner sees every grant in its own environment: it is the authority the rest
        // descend from, and a transfer that moved a grant's issuer to another device must not take
        // it out of the owner's sight. Anybody else sees what it issued and what was delegated
        // from that.
        let visible: Vec<GrantRecord> = if issuer_device_id == self.host_device_id {
            all
        } else {
            let mut reached: Vec<GrantId> = all
                .iter()
                .filter(|record| record.grant.issuer_device_id == issuer_device_id)
                .map(|record| record.grant.grant_id)
                .collect();
            // Descendants of what this issuer issued, however deep.
            let mut grew = true;
            while grew {
                grew = false;
                for record in &all {
                    if let Some(parent) = record.grant.parent_grant_id.as_ref()
                        && reached.contains(parent)
                        && !reached.contains(&record.grant.grant_id)
                    {
                        reached.push(record.grant.grant_id);
                        grew = true;
                    }
                }
            }
            all.into_iter()
                .filter(|record| reached.contains(&record.grant.grant_id))
                .collect()
        };
        let mut grants = Vec::new();
        for record in visible
            .into_iter()
            .filter(|record| session_id.is_none_or(|named| record.session_id == Some(named)))
        {
            let state = record.state(self.has_run_out(&record, now_ms)?);
            // A grant is resolved when it is expired or revoked. A proposal nobody has redeemed
            // is neither: it is the thing an issuer most wants to see in a list, because it is
            // the one still waiting for somebody.
            if include_resolved || !matches!(state, GrantState::Expired | GrantState::Revoked) {
                grants.push(record.summary(state));
            }
        }
        Ok(GrantListResult { grants })
    }

    /// Whether a grant that is not revoked has run out: its end is on record, or one of its two
    /// deadlines has passed. A grant that does not expire reads no clock, and a revoked one is
    /// revoked whatever its time says. An end on record is read first and stands whatever the
    /// clocks say, as it does where a share is opened: an object that ended never revives. The
    /// floor on disk at or after the expiry proves it ended next, and a refusal for a clock that
    /// cannot be trusted names the grant it could not decide.
    fn has_run_out(&self, record: &GrantRecord, now_ms: u64) -> Result<bool> {
        if record.revoked_at_ms.is_some() || record.grant.expiry == GrantExpiry::Never {
            return Ok(false);
        }
        if self
            .grants
            .grant_expired_at(record.grant.grant_id)?
            .is_some()
        {
            return Ok(true);
        }
        // The floor on disk at or after the expiry proves the grant ended, and holds while this
        // boot's clock continuity is lost and nothing anchors the grant.
        if self.grants.floor_on_disk_covers(record.grant.expiry) {
            return Ok(true);
        }
        self.grants
            .lapsed(record, now_ms)
            .map_err(|error| match error {
                ControllerError::ClockUntrusted { detail } => ControllerError::ClockUntrusted {
                    detail: format!(
                        "{detail}; the grant it could not decide is {}",
                        record.grant.grant_id
                    ),
                },
                other => other,
            })
    }

    /// Every live grant one device currently holds.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    pub fn grants_held_by(&self, device_id: DeviceId, now_ms: u64) -> Result<Vec<Grant>> {
        Ok(self
            .grants
            .records_for_device(device_id)?
            .into_iter()
            .filter(|record| {
                // Active only. A proposal nobody has redeemed is not something a device *holds*,
                // so it neither covers a persistent enlargement nor contributes a right.
                record.is_active()
                    && record.revoked_at_ms.is_none()
                    && record.grant.expiry.is_valid_at(now_ms)
            })
            .map(|record| record.grant)
            .collect())
    }
}

/// The identities of the grant and of the invitation of a share written as `action` by a build
/// before they were scoped to the actor: the digest of the action and the purpose `grant` or
/// `invitation` alone. See [`SharingService::shared_under_earlier_identities`], which says when to
/// remove it.
fn earlier_share_identities(action: kr_protocol::scalars::Uuid) -> (GrantId, InvitationId) {
    let derived = |purpose: &[u8]| {
        let digest =
            kr_cbor::sha256(&[b"kr-sharing/1".as_slice(), purpose, action.as_bytes()].concat());
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        kr_protocol::scalars::Uuid::from_bytes(bytes)
    };
    (
        GrantId::new(derived(b"grant")),
        InvitationId::new(derived(b"invitation")),
    )
}

/// Whether this grant is a persistent enlargement, and so needs the owner's confirmation.
///
/// Both halves of section 23's phrase, in order:
///
/// * **Persistent.** It never expires. A bounded invitation, however wide, ends on its own.
/// * **Enlargement.** No live grant the recipient already holds covers it. "Covers" is the
///   delegation rule read the other way round: an existing grant covers the new one when the new
///   one would be a valid narrowing of it. Comparing action *names* alone would miss the case that
///   matters most, where a device with a one-hour view of one session is handed a permanent view of
///   every session and nothing asks the owner.
#[must_use]
pub fn requires_owner_confirmation(grant: &Grant, already_held: &[Grant]) -> bool {
    if grant.expiry != GrantExpiry::Never {
        return false;
    }
    !already_held.iter().any(|held| covers(held, grant))
}

/// Whether `held` already reaches everything `proposed` would, so issuing it enlarges nothing.
///
/// [`Grant::narrows`] answers this for a real parent-child pair, and it also checks the parent
/// link, which is not the question here: two grants issued side by side can still make one
/// redundant. So the comparison is the rest of that rule, applied between the two.
fn covers(held: &Grant, proposed: &Grant) -> bool {
    held.recipient_device_id == proposed.recipient_device_id
        && proposed.actions.is_subset(&held.actions)
        && proposed
            .environment_selector
            .narrows(&held.environment_selector)
        && proposed.session_selector.narrows(&held.session_selector)
        && proposed.history.narrows(&held.history)
        && proposed.expiry.narrows(held.expiry)
        && (held.organisation.0.is_none() || proposed.organisation == held.organisation)
}
