//! Sharing: the four default roles, what an invitation previews, and the notices a grant carries.
//!
//! Section 25 fixes the shape of this module. Roles are a *composition* aid: viewer, reviewer,
//! controller and owner each name a set of actions, and issuing under a role writes those actions
//! into the grant. Nothing here ever reaches an authorisation decision, because the host never
//! authorises from a role label: [`Grant`] carries no role, and a request is
//! decided against the actions it carries and nothing else.
//!
//! Three things a role does not decide on its own, because section 25 makes each an explicit
//! choice the issuer has to take:
//!
//! * **Earlier history.** A viewer sees the selected live screen and future events. Anything older
//!   is opt-in through [`RoleSelection::history_from_cursor_ms`].
//! * **`question.respond` for a viewer or reviewer.** Only controller and owner carry it by
//!   default. A viewer or reviewer receives it through [`RoleSelection::include_question_respond`],
//!   which carries [`AuthorityNotice::AgentPermissions`] with it.
//! * **Named current questions and approvals.** An invitation may name exact current decisions
//!   that were created before the history cursor. That permits those decisions, not the
//!   conversation they came from.
//!
//! An issuer sees [`InvitationPreview`] before the invitation exists: the actions the role
//! compiled to, the history the recipient will reach, the live screen as it stands right now, each
//! named question and approval, and every notice the actions carry. A shared live screen can
//! contain text printed before the invitation, so the preview shows what is being shared rather
//! than describing it.

use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::action::RevocationBarrier;
use crate::grant::{Grant, HistoryScope};
use crate::ids::{
    AuthorityRevision, DeviceId, DeviceKeyRevision, EnvironmentId, GrantId, InvitationId,
    PendingResourceId, QuestionId, QuestionRevision, SessionId,
};
use crate::pairing::OwnerConfirmationProof;
use crate::rights::ActionRight;
use crate::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64};

/// How long a session invitation lasts when the issuer chooses nothing, in milliseconds.
///
/// Section 10: session invitations default to view-only for one hour.
pub const DEFAULT_INVITATION_LIFETIME_MS: u64 = 60 * 60 * 1000;

/// The longest a session invitation may last, in milliseconds.
///
/// Section 10: the issuer may shorten it or extend it to at most 30 days. Persistent co-owner
/// access is a separate owner pairing, not a longer invitation.
pub const MAX_INVITATION_LIFETIME_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// The most lines of the live screen a preview carries.
pub const MAX_PREVIEW_LINES: usize = 256;

/// The most characters one preview line carries.
pub const MAX_PREVIEW_LINE_CHARS: usize = 512;

/// The most named questions or approvals one invitation previews.
pub const MAX_NAMED_RESOURCES: usize = 32;

/// One of the four default roles.
///
/// The order is the order of increasing authority, so a comparison reads the way a person expects.
/// It is a display and composition order only: no check anywhere compares two roles to decide a
/// request.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    /// Sees the selected live screen and future events.
    Viewer,
    /// A viewer that also sees selected diffs and files.
    Reviewer,
    /// A reviewer that also holds terminal input, prompts and `question.respond`.
    Controller,
    /// A controller that can also manage grants and close the session.
    Owner,
}

impl SessionRole {
    /// Every role, in order of increasing authority.
    pub const ALL: [Self; 4] = [Self::Viewer, Self::Reviewer, Self::Controller, Self::Owner];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Reviewer => "reviewer",
            Self::Controller => "controller",
            Self::Owner => "owner",
        }
    }

    /// Returns the role for a wire string.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "reviewer" => Some(Self::Reviewer),
            "controller" => Some(Self::Controller),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }

    /// The actions this role carries by default.
    ///
    /// This is the whole of what a role means. It is read once, when a grant is written, and never
    /// again: an authorisation decision reads the grant's actions.
    ///
    /// `question.respond` appears in controller and owner only. Section 25 makes it an explicit
    /// invitation option for the two roles below them, because an answer, including free text, is
    /// input the receiving agent may act on under its own host permissions.
    #[must_use]
    pub const fn default_actions(self) -> &'static [ActionRight] {
        match self {
            Self::Viewer => &[ActionRight::SessionView],
            Self::Reviewer => &[ActionRight::SessionView, ActionRight::FilesRead],
            Self::Controller => &[
                ActionRight::SessionView,
                ActionRight::FilesRead,
                ActionRight::TerminalInput,
                ActionRight::TerminalGeometry,
                ActionRight::AgentPrompt,
                ActionRight::AgentCancel,
                ActionRight::AgentApprovalRespond,
                ActionRight::QuestionRespond,
            ],
            Self::Owner => &[
                ActionRight::SessionView,
                ActionRight::FilesRead,
                ActionRight::TerminalInput,
                ActionRight::TerminalGeometry,
                ActionRight::TerminalGeometryTransfer,
                ActionRight::TerminalPalette,
                ActionRight::AgentPrompt,
                ActionRight::AgentCancel,
                ActionRight::AgentApprovalRespond,
                ActionRight::QuestionRespond,
                ActionRight::SessionRename,
                ActionRight::SessionClose,
                ActionRight::SessionShare,
            ],
        }
    }
}

impl fmt::Display for SessionRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What the issuer chose, on top of the role, before the grant was written.
///
/// Every field here is an explicit choice. A default-constructed selection adds nothing to the
/// role, which is what section 25 requires: earlier history, the live screen, `question.respond`
/// below controller, and named pre-cutoff resources are each opted into or absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleSelection {
    /// The role the issuer chose.
    pub role: SessionRole,
    /// Earlier history, from this cursor. Null keeps the recipient to the live screen and what
    /// follows it.
    pub history_from_cursor_ms: Nullable<TimestampMs>,
    /// How far back from the moment the invitation is issued the recipient's earlier history
    /// reaches, in milliseconds of the host's order counter. A selection that asks for no such span
    /// leaves the member out, as every selection did before it existed. A present null is
    /// refused, and so is any span: this host does not take one with an invitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "DurationMs")]
    pub history_back_ms: Option<DurationMs>,
    /// Whether the currently visible screen is included, previewed to the issuer.
    ///
    /// The exception never reaches inactive screen buffers, scrollback or the backing transcript.
    pub include_live_screen: bool,
    /// Whether a viewer or reviewer also receives `question.respond`.
    ///
    /// Ignored for controller and owner, which carry it already.
    pub include_question_respond: bool,
    /// Current questions this invitation names explicitly.
    pub named_questions: CanonicalSet<QuestionId>,
    /// Current approvals this invitation names explicitly, by the broker's resource identity.
    pub named_approvals: CanonicalSet<PendingResourceId>,
}

impl RoleSelection {
    /// A selection that adds nothing to the role.
    #[must_use]
    pub fn plain(role: SessionRole) -> Self {
        Self {
            role,
            history_from_cursor_ms: Nullable::null(),
            history_back_ms: None,
            include_live_screen: false,
            include_question_respond: false,
            named_questions: CanonicalSet::from_iter([]),
            named_approvals: CanonicalSet::from_iter([]),
        }
    }

    /// The actions this selection compiles to.
    ///
    /// The role's defaults, plus `question.respond` when the issuer opted into it for a role that
    /// does not carry it. Nothing else is added, and nothing is added implicitly.
    #[must_use]
    pub fn actions(&self) -> CanonicalSet<ActionRight> {
        let mut actions: CanonicalSet<ActionRight> =
            self.role.default_actions().iter().copied().collect();
        if self.include_question_respond {
            actions.insert(ActionRight::QuestionRespond);
        }
        actions
    }

    /// The history scope this selection compiles to.
    #[must_use]
    pub fn history(&self) -> HistoryScope {
        HistoryScope {
            lower_bound_ms: self.history_from_cursor_ms,
            include_live_screen: self.include_live_screen,
            named_questions: self.named_questions.clone(),
            named_approvals: self.named_approvals.clone(),
        }
    }
}

/// One consequence of a grant that the issuer is shown before the grant exists.
///
/// Section 10 forbids a label that implies a restrictive sandbox the upstream does not enforce, so
/// the host decides which notices a set of actions carries and states each one in fixed words.
/// A surface may translate [`Self::sentence`]; it may not soften it, and it may not decide for
/// itself that an action is harmless.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityNotice {
    /// `terminal.input`: the recipient types as the shell user.
    AccountAccess,
    /// `agent.prompt`, `agent.approval.respond` or `question.respond`: what the recipient sends is
    /// input the agent may act on under the agent's own permissions.
    AgentPermissions,
    /// `files.upload`, `files.apply_diff`, `project.create`, `workspace.manage` or
    /// `changeset.create`: the recipient changes files in this environment.
    EnvironmentWrites,
    /// `session.share`: the recipient can delegate what it holds to somebody else.
    Delegation,
}

impl AuthorityNotice {
    /// Every notice, in wire order.
    pub const ALL: [Self; 4] = [
        Self::AccountAccess,
        Self::AgentPermissions,
        Self::EnvironmentWrites,
        Self::Delegation,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AccountAccess => "account_access",
            Self::AgentPermissions => "agent_permissions",
            Self::EnvironmentWrites => "environment_writes",
            Self::Delegation => "delegation",
        }
    }

    /// The sentence a surface shows for this notice.
    ///
    /// Each one states what the upstream actually permits. None of them promises a boundary this
    /// host does not enforce.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::AccountAccess => {
                "Terminal input runs as your account. Anything this recipient types can do what \
                 you can do on this machine."
            }
            Self::AgentPermissions => {
                "Prompts, approvals and answers, including free text, are input the agent may act \
                 on under its own permissions on this machine. This is not a restricted sandbox."
            }
            Self::EnvironmentWrites => {
                "This recipient can change files and repositories in this environment."
            }
            Self::Delegation => {
                "This recipient can pass on what it holds, narrowed but never enlarged, to \
                 somebody else."
            }
        }
    }

    /// Returns the notices a set of actions carries.
    #[must_use]
    pub fn for_actions<'a>(
        actions: impl IntoIterator<Item = &'a ActionRight>,
    ) -> CanonicalSet<Self> {
        let mut notices = CanonicalSet::from_iter([]);
        for action in actions {
            match action {
                ActionRight::TerminalInput => {
                    notices.insert(Self::AccountAccess);
                }
                ActionRight::AgentPrompt
                | ActionRight::AgentApprovalRespond
                | ActionRight::QuestionRespond => {
                    notices.insert(Self::AgentPermissions);
                }
                ActionRight::FilesUpload
                | ActionRight::FilesApplyDiff
                | ActionRight::ProjectCreate
                | ActionRight::WorkspaceManage
                | ActionRight::ChangesetCreate => {
                    notices.insert(Self::EnvironmentWrites);
                }
                ActionRight::SessionShare => {
                    notices.insert(Self::Delegation);
                }
                _ => {}
            }
        }
        notices
    }
}

impl fmt::Display for AuthorityNotice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The live screen as it stands, shown to the issuer before the invitation exists.
///
/// A shared live screen can contain text printed long before the invitation, so the preview shows
/// the text rather than promising it is recent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveScreenPreview {
    /// The visible lines, top to bottom, as the recipient would first see them.
    pub lines: Vec<String>,
    /// True when the preview was cut to [`MAX_PREVIEW_LINES`] or [`MAX_PREVIEW_LINE_CHARS`].
    pub truncated: bool,
}

/// Parameters of `session.screen.preview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionScreenPreviewParams {
    /// The session whose screen is previewed.
    pub session_id: SessionId,
    /// The history scope the preview is cut to: the scope of the grant that would be written.
    pub history: HistoryScope,
}

/// The result of `session.screen.preview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionScreenPreviewResult {
    /// The visible lines, or null when the scope does not include the live screen.
    ///
    /// Cut to [`MAX_PREVIEW_LINES`] lines of [`MAX_PREVIEW_LINE_CHARS`] characters, and marked
    /// when it was: a caller that must show all of it refuses a cut one.
    pub screen: Nullable<LiveScreenPreview>,
}

/// One current question an invitation names explicitly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedQuestionPreview {
    /// The question.
    pub question_id: QuestionId,
    /// The revision the issuer was shown.
    pub revision: QuestionRevision,
    /// The question itself.
    pub question: String,
    /// When it was created, which may be before the history cursor.
    pub created_at_ms: TimestampMs,
}

/// One current approval an invitation names explicitly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedApprovalPreview {
    /// The one resource the broker arbitrates for the approval, which is what the grant names.
    pub resource_id: PendingResourceId,
    /// What the upstream is asking to do.
    pub summary: String,
    /// When it was created, which may be before the history cursor.
    pub created_at_ms: TimestampMs,
}

/// What an invitation will share, shown to its issuer before it exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvitationPreview {
    /// The invitation this preview belongs to.
    pub invitation_id: InvitationId,
    /// The session it shares.
    pub session_id: SessionId,
    /// The environment that session lives in.
    pub environment_id: EnvironmentId,
    /// The role the issuer chose.
    pub role: SessionRole,
    /// The actions the role compiled to. The host authorises from these, never from the role.
    pub actions: CanonicalSet<ActionRight>,
    /// The history the recipient will reach.
    pub history: HistoryScope,
    /// When the invitation expires.
    pub expires_at_ms: TimestampMs,
    /// The live screen as it stands, when the issuer included it.
    pub live_screen: Nullable<LiveScreenPreview>,
    /// The current questions this invitation names.
    pub named_questions: Vec<NamedQuestionPreview>,
    /// The current approval requests this invitation names.
    pub named_approvals: Vec<NamedApprovalPreview>,
    /// The notices the actions carry.
    pub notices: CanonicalSet<AuthorityNotice>,
    /// Always false. A new recipient receives no historical attachment keys.
    pub historical_attachment_keys: bool,
    /// Always true. An invitation is redeemed once.
    pub single_use: bool,
}

/// Where an invitation is in its life.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InvitationState {
    /// Issued and not yet redeemed.
    Open,
    /// Redeemed. An invitation is single use, so nothing further can redeem it.
    Redeemed,
    /// Withdrawn by its issuer before anybody redeemed it.
    Cancelled,
    /// Its deadline passed.
    Expired,
}

impl InvitationState {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Redeemed => "redeemed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for InvitationState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Where a grant is in its life.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GrantState {
    /// Written down and checked, and authorising nothing until its invitation is redeemed.
    Pending,
    /// Valid now.
    Active,
    /// Its expiry passed. It never revives.
    Expired,
    /// Revoked, on its own or as the descendant of a revoked parent.
    Revoked,
}

impl GrantState {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

impl fmt::Display for GrantState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One grant as `grant.list` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantSummary {
    /// The grant itself.
    pub grant: Grant,
    /// Where it stands now.
    pub state: GrantState,
    /// When it was revoked, when it was.
    pub revoked_at_ms: Nullable<TimestampMs>,
    /// The grant whose revocation revoked this one, when it was a descendant.
    pub revoked_by_parent: Nullable<GrantId>,
    /// When access under this grant ends, as the host decides it: the earlier of the grant's own
    /// expiry and the end of its recipient's pairing, because a device's pairing bounds everything
    /// the device does. Null when neither ever ends.
    pub ends_at_ms: Nullable<TimestampMs>,
}

/// Parameters of `grant.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantCreateParams {
    /// The session being shared.
    pub session_id: SessionId,
    /// The device the grant is issued to.
    pub recipient_device_id: DeviceId,
    /// The grant this one is delegated from. Null issues from the issuer's own authority.
    pub parent_grant_id: Nullable<GrantId>,
    /// The role and the explicit choices on top of it.
    pub selection: RoleSelection,
    /// How long the invitation lasts. Null takes [`DEFAULT_INVITATION_LIFETIME_MS`].
    pub lifetime_ms: Nullable<DurationMs>,
    /// The notices the issuer states it was shown and accepted.
    ///
    /// The host computes the notices the grant actually carries and refuses the request when the
    /// two sets differ. Section 25 makes a controller's terminal input conditional on the issuer
    /// accepting its account-level implications, and a surface that showed a softer set than the
    /// grant carries therefore cannot get the grant written.
    pub accepted_notices: CanonicalSet<AuthorityNotice>,
    /// The owner's confirmation, when the request enlarges persistent authority.
    pub owner_confirmation: Nullable<OwnerConfirmationProof>,
}

/// The result of `grant.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantCreateResult {
    /// The grant that was written.
    pub grant: Grant,
    /// What the issuer was shown before it was written.
    pub preview: InvitationPreview,
    /// The authority revision it was issued under.
    pub authority_revision: AuthorityRevision,
}

/// Parameters of `grant.revoke`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRevokeParams {
    /// The grant to revoke. Its descendants go with it.
    pub grant_id: GrantId,
}

/// Parameters of `grant.redeem`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRedeemParams {
    /// The invitation to redeem. Its issuer hands it to the recipient; the host answers only the
    /// device it names.
    pub invitation_id: InvitationId,
}

/// Where a page of `grant.held` offers resumes: the key of the last offer already read.
///
/// Offers are ordered by this key, so a page ends at one and the next begins after it, and an
/// offer that is redeemed or withdrawn between two pages moves nothing the reader has not seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferKey {
    /// When the invitation was issued.
    pub issued_at_ms: TimestampMs,
    /// The invitation.
    pub invitation_id: crate::ids::InvitationId,
}

/// Where a page of `grant.held` shares resumes: the key of the last share already read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareKey {
    /// When the grant was issued.
    pub issued_at_ms: TimestampMs,
    /// The grant.
    pub grant_id: GrantId,
}

/// Parameters of `grant.held`.
///
/// Nothing names a device: the device that asks is the one the connection authenticated as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantHeldParams {
    /// Resume the offers after this key. Null begins at the first.
    pub offers_after: Nullable<OfferKey>,
    /// Resume the shares after this key. Null begins at the first.
    pub shares_after: Nullable<ShareKey>,
}

/// The most entries one page of `grant.held` carries in each of its lists.
pub const GRANT_HELD_PAGE: usize = 64;

/// One invitation that names the device asking, as the host tells that device before it redeems.
///
/// Named fields only, so no question or approval text, and no part of the screen its issuer was
/// shown, can leave the host through it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareOffer {
    /// The invitation. Redeeming it is `grant.redeem` with this identity.
    pub invitation_id: crate::ids::InvitationId,
    /// The grant that redeeming it activates.
    pub grant_id: GrantId,
    /// The session it shares.
    pub session_id: SessionId,
    /// That session's number on the host.
    pub display_number: crate::session::DisplayNumber,
    /// The widest role the actions cover, for a person reading the offer. The host decides from
    /// the actions and never from this.
    pub role: Nullable<SessionRole>,
    /// The actions the grant carries.
    pub actions: CanonicalSet<ActionRight>,
    /// The earliest content the share reaches: the moment its history begins.
    pub history_from_ms: TimestampMs,
    /// Whether the live screen is included.
    pub includes_live_screen: bool,
    /// The notices the actions carry.
    pub notices: CanonicalSet<AuthorityNotice>,
    /// When the invitation was issued.
    pub issued_at_ms: TimestampMs,
    /// When access under it would end if redeemed now: the earlier of the invitation's end and the
    /// end of the asking device's pairing. Revocation and policy can end it sooner.
    pub ends_at_ms: TimestampMs,
}

/// One share the asking device holds: an active, unrevoked grant over a session still open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeldShare {
    /// The grant.
    pub grant: Grant,
    /// The session's number on the host.
    pub display_number: crate::session::DisplayNumber,
    /// When the grant was issued; the key a next page resumes after.
    pub issued_at_ms: TimestampMs,
    /// When access under it ends: the earlier of its expiry and the end of the device's pairing.
    pub ends_at_ms: Nullable<TimestampMs>,
}

/// The result of `grant.held`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantHeldResult {
    /// Offers, in key order, at most [`GRANT_HELD_PAGE`].
    pub offers: Vec<ShareOffer>,
    /// Whether more offers follow the last one listed.
    pub offers_more: bool,
    /// Shares, in key order, at most [`GRANT_HELD_PAGE`].
    pub shares: Vec<HeldShare>,
    /// Whether more shares follow the last one listed.
    pub shares_more: bool,
}

/// Parameters of `grant.transfer`.
///
/// The owner's confirmation is not carried here. It is asked for beforehand, through
/// `owner.confirmation.request` naming the same parameters and the identifier of the action that
/// will spend it, and answered on an owner device; `grant.transfer` spends that answer, once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantTransferParams {
    /// The session whose control moves.
    pub session_id: SessionId,
    /// The grant the transferring device holds, which is revoked with its descendants.
    pub from_grant_id: GrantId,
    /// The paired device that receives the control.
    pub to_device_id: DeviceId,
}

/// The result of `grant.transfer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantTransferResult {
    /// The grant the receiving device now holds, active from the moment of the transfer.
    pub replacement: Grant,
    /// What revoking the transferring device's grant did, with the per-worker barrier.
    pub revoked: RevocationResult,
}

/// The result of `grant.redeem`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRedeemResult {
    /// The invitation that was redeemed.
    pub invitation_id: InvitationId,
    /// The grant it carried, now active. It names the session it covers and what it reaches; the
    /// text the issuer was shown stays with the issuer.
    pub grant: Grant,
}

/// The result of `grant.revoke` and `device.revoke`.
///
/// A revocation is not complete when the host records it. It is complete for a worker once that
/// worker has acknowledged the revision and fenced the undispatched actions it affects, or once
/// the worker is confirmed ended, so the barrier travels with the answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevocationResult {
    /// The revision this revocation advanced to.
    pub authority_revision: AuthorityRevision,
    /// The grants it revoked, the named one and its descendants, in identity order, cut to what
    /// one answer carries. `revoked_grants_total` says how many there were.
    pub revoked_grants: CanonicalSet<GrantId>,
    /// How many grants it revoked, counted before the list above was cut.
    pub revoked_grants_total: U64,
    /// The per-worker completion status.
    pub barrier: RevocationBarrier,
}

/// What an answer may spend of the decoder's limits, less what the frame around it needs.
///
/// A revocation takes effect whatever the size of what it withdrew, and the caller is owed an answer
/// that decodes: the decoder refuses a collection above 4,096 members, a frame above 65,536 items
/// and a frame above 1 MiB. The frame's own fields take a few items and a few bytes, so the answer
/// is held to the limits less this much.
const FRAME_RESERVE_ITEMS: usize = 64;
/// See [`FRAME_RESERVE_ITEMS`].
const FRAME_RESERVE_BYTES: usize = 4 * 1024;

/// What one member of an answer costs the decoder: the items it counts and the bytes it takes.
#[derive(Clone, Copy, Debug, Default)]
struct Cost {
    items: usize,
    bytes: usize,
}

impl Cost {
    /// The cost of `value` as one member of an array, its own header excluded.
    fn of<T: Serialize>(value: &T) -> Option<Self> {
        let value = kr_cbor::to_canonical_value(value).ok()?;
        Some(Self {
            items: items_of(&value),
            bytes: kr_cbor::encoded_len(&value),
        })
    }
}

/// How many items the decoder counts in `value`: each value is one, and each map entry's key is
/// one more.
fn items_of(value: &kr_cbor::CanonicalValue) -> usize {
    use kr_cbor::CanonicalValue;

    match value {
        CanonicalValue::Array(members) => 1 + members.iter().map(items_of).sum::<usize>(),
        CanonicalValue::Map(entries) => {
            1 + entries
                .entries()
                .iter()
                .map(|(_, member)| 1 + items_of(member))
                .sum::<usize>()
        }
        _ => 1,
    }
}

/// The bytes an array's header takes for `members` members.
const fn array_header(members: usize) -> usize {
    match members {
        0..=23 => 1,
        24..=255 => 2,
        256..=65_535 => 3,
        _ => 5,
    }
}

/// What is left to spend, and what one list has taken of it.
#[derive(Clone, Copy, Debug)]
struct Pool {
    items: usize,
    bytes: usize,
}

impl Pool {
    /// Takes one more member, growing a list that holds `held` members already, when it fits.
    fn take(&mut self, member: Cost, held: usize) -> bool {
        let header = array_header(held + 1) - array_header(held);
        let cost = Cost {
            items: member.items,
            bytes: member.bytes + header,
        };
        if cost.items > self.items || cost.bytes > self.bytes {
            return false;
        }
        self.items -= cost.items;
        self.bytes -= cost.bytes;
        true
    }
}

/// The longest prefix of `members`, in the order given, that one list may keep: each member
/// measured once, the list held to the collection bound and to what is left in `pool`, and stopped
/// at the first member that does not fit.
fn prefix_within<T: Serialize>(members: Vec<T>, pool: &mut Pool, collection: usize) -> Vec<T> {
    let mut kept = Vec::new();
    for member in members {
        if kept.len() == collection {
            break;
        }
        let Some(cost) = Cost::of(&member) else {
            break;
        };
        if !pool.take(cost, kept.len()) {
            break;
        }
        kept.push(member);
    }
    kept
}

impl RevocationResult {
    /// An answer made of what a revocation did, cut so that it decodes.
    ///
    /// Every total is counted before anything is cut, and each list is cut to a prefix in identity
    /// order, so the same revocation always answers with the same members. The cut is measured and
    /// not estimated: each member is encoded once and counted as the decoder counts, array headers
    /// included, and the three lists (the grants, every worker's rejected actions and every worker's
    /// possibly executed actions) each spend a third of what the answer's own fields leave of the
    /// decoder's limits (4,096 members a collection, 65,536 items and 1 MiB a frame).
    ///
    /// The worker list is cut as well, when a host holds more workers than a frame can carry. The
    /// workers whose barrier has not held are taken before any that has, and one of them is always
    /// kept when there is one, so what the caller reads of the cut barrier
    /// ([`RevocationBarrier::holds`]) is what it would read of the whole. Their totals say what was
    /// left out.
    ///
    /// `barrier` is whole: its lists hold every worker and every name, and a total beside a list
    /// that is below the list's length is raised to it.
    #[must_use]
    pub fn bounded(
        authority_revision: AuthorityRevision,
        revoked_grants: impl IntoIterator<Item = GrantId>,
        barrier: RevocationBarrier,
    ) -> Self {
        Self::bounded_beside(Cost::default(), authority_revision, revoked_grants, barrier)
    }

    /// The same answer, for one that travels in a frame beside something else, which `beside`
    /// has already spent of the decoder's limits.
    fn bounded_beside(
        beside: Cost,
        authority_revision: AuthorityRevision,
        revoked_grants: impl IntoIterator<Item = GrantId>,
        barrier: RevocationBarrier,
    ) -> Self {
        let limits = kr_cbor::Limits::DEFAULT;
        let collection = limits.max_collection_len;
        let revoked: CanonicalSet<GrantId> = revoked_grants.into_iter().collect();
        let revoked_grants_total = U64::new(revoked.len() as u64);
        let workers_total = U64::new(
            barrier
                .workers_total
                .get()
                .max(barrier.workers.len() as u64),
        );
        let RevocationBarrier {
            authority_revision: barrier_revision,
            mut workers,
            ..
        } = barrier;
        // A total is never below how many names its list holds, so what is measured below is what
        // is kept.
        for worker in &mut workers {
            worker.rejected_actions_total = U64::new(
                worker
                    .rejected_actions_total
                    .get()
                    .max(worker.rejected_actions.len() as u64),
            );
            worker.possibly_executed_total = U64::new(
                worker
                    .possibly_executed_total
                    .get()
                    .max(worker.possibly_executed.len() as u64),
            );
        }

        // The answer with every list empty: what the answer's own fields cost.
        let shell = |workers: Vec<crate::action::WorkerBarrier>| Self {
            authority_revision,
            revoked_grants: CanonicalSet::new(),
            revoked_grants_total,
            barrier: RevocationBarrier {
                authority_revision: barrier_revision,
                workers,
                workers_total,
            },
        };
        let bare = shell(Vec::new());
        let fixed = Cost::of(&bare).unwrap_or_default();
        let mut left = Pool {
            items: limits
                .max_items
                .saturating_sub(FRAME_RESERVE_ITEMS)
                .saturating_sub(beside.items)
                .saturating_sub(fixed.items),
            bytes: limits
                .max_message_len
                .saturating_sub(FRAME_RESERVE_BYTES)
                .saturating_sub(beside.bytes)
                .saturating_sub(fixed.bytes),
        };

        // The workers kept, in this order: those whose barrier has not held, then the rest, each
        // group in session order, as many as fit with their lists empty. The first one whose
        // barrier has not held is kept whatever the frame has left.
        let mut order: Vec<usize> = (0..workers.len()).collect();
        order.sort_by_key(|&index| (workers[index].state.holds(), workers[index].session_id));
        let mut keep = vec![false; workers.len()];
        // Every worker before this one was kept, so its position is how many are.
        for (kept, index) in order.into_iter().enumerate() {
            let emptied = crate::action::WorkerBarrier {
                rejected_actions: Vec::new(),
                possibly_executed: Vec::new(),
                ..workers[index].clone()
            };
            let cost = Cost::of(&emptied).unwrap_or_default();
            let first_waiting = kept == 0 && !workers[index].state.holds();
            let fits = kept < collection && left.take(cost, kept);
            if !fits && !first_waiting {
                break;
            }
            if !fits {
                // Whatever the frame has left, the barrier is read as it would be whole.
                left.items = left.items.saturating_sub(cost.items);
                left.bytes = left.bytes.saturating_sub(cost.bytes);
            }
            keep[index] = true;
        }
        let mut workers: Vec<crate::action::WorkerBarrier> = workers
            .into_iter()
            .zip(keep)
            .filter_map(|(worker, keep)| keep.then_some(worker))
            .collect();
        workers.sort_by_key(|worker| worker.session_id);

        // The three lists each take a third of what is left.
        let share = Pool {
            items: left.items / 3,
            bytes: left.bytes / 3,
        };
        let mut grants = share;
        let mut rejected = share;
        let mut possibly = share;
        let revoked_grants: CanonicalSet<GrantId> =
            prefix_within(revoked.iter().copied().collect(), &mut grants, collection)
                .into_iter()
                .collect();
        for worker in &mut workers {
            let mut names = std::mem::take(&mut worker.rejected_actions);
            names.sort_by(|a, b| (&a.actor_id, a.action_id).cmp(&(&b.actor_id, b.action_id)));
            worker.rejected_actions = prefix_within(names, &mut rejected, collection);
            let mut names = std::mem::take(&mut worker.possibly_executed);
            names.sort_by(|a, b| (a.action_id, &a.actor_id).cmp(&(b.action_id, &b.actor_id)));
            worker.possibly_executed = prefix_within(names, &mut possibly, collection);
        }
        let mut answer = shell(workers);
        answer.revoked_grants = revoked_grants;
        answer
    }

    /// Whether this answer decodes inside the decoder's limits, with the frame around it.
    #[must_use]
    pub fn fits_a_frame(&self) -> bool {
        fits_a_frame(self)
    }
}

impl GrantTransferResult {
    /// The answer to a transfer, with the revocation cut to what is left of a frame beside the
    /// grant that was written.
    ///
    /// The revocation takes effect, and the grant is written, whatever the size of what the
    /// revocation withdrew, so the grant is kept whole and the revocation is cut around it as
    /// [`RevocationResult::bounded`] cuts it.
    #[must_use]
    pub fn bounded(
        replacement: Grant,
        authority_revision: AuthorityRevision,
        revoked_grants: impl IntoIterator<Item = GrantId>,
        barrier: RevocationBarrier,
    ) -> Self {
        let beside = Cost::of(&replacement).unwrap_or_default();
        Self {
            revoked: RevocationResult::bounded_beside(
                beside,
                authority_revision,
                revoked_grants,
                barrier,
            ),
            replacement,
        }
    }

    /// Whether this answer decodes inside the decoder's limits, with the frame around it.
    #[must_use]
    pub fn fits_a_frame(&self) -> bool {
        fits_a_frame(self)
    }
}

impl RevocationBarrier {
    /// This barrier cut so that it decodes, for an answer that carries `beside` and nothing else of
    /// a revocation.
    ///
    /// The cut [`RevocationResult::bounded`] makes, measured against what `beside` (the answer's own
    /// fields, with no barrier in them) has already spent of the decoder's limits: the workers whose
    /// barrier has not held are taken before any that has, one of them is always kept when there
    /// is one, the lists are cut to prefixes in identity order, and every total is counted before
    /// anything is cut. What a caller reads of the cut barrier through [`Self::holds`] is what it
    /// would read of the whole. [`Self::pending`] names the pending workers that were kept, which
    /// are all of them unless `workers_total` is above the workers listed.
    #[must_use]
    pub fn bounded_beside<T: Serialize>(self, beside: &T) -> Self {
        let beside = Cost::of(beside).unwrap_or_default();
        RevocationResult::bounded_beside(beside, self.authority_revision, std::iter::empty(), self)
            .barrier
    }
}

/// The length of the longest array or map in `value`, which the decoder holds to one collection.
fn widest_collection(value: &kr_cbor::CanonicalValue) -> usize {
    use kr_cbor::CanonicalValue;

    match value {
        CanonicalValue::Array(members) => members
            .iter()
            .map(widest_collection)
            .fold(members.len(), usize::max),
        CanonicalValue::Map(entries) => entries
            .entries()
            .iter()
            .map(|(_, member)| widest_collection(member))
            .fold(entries.entries().len(), usize::max),
        _ => 0,
    }
}

/// Whether `answer` decodes inside the decoder's limits, with the frame around it: no collection
/// above the collection bound, and the items and bytes the frame leaves.
pub(crate) fn fits_a_frame<T: Serialize>(answer: &T) -> bool {
    let limits = kr_cbor::Limits::DEFAULT;
    kr_cbor::to_canonical_value(answer).is_ok_and(|value| {
        widest_collection(&value) <= limits.max_collection_len
            && items_of(&value) <= limits.max_items - FRAME_RESERVE_ITEMS
            && kr_cbor::encoded_len(&value) <= limits.max_message_len - FRAME_RESERVE_BYTES
    })
}

/// What the host puts before the operating-system user it authenticates a local caller as, to make
/// the actor that caller's actions are claimed under.
pub const LOCAL_PRINCIPAL_PREFIX: &str = "local:";

/// The actor a local caller is, from the user identity the host's acknowledgement states it
/// authenticated. The host builds the actor from the peer it sees, so a client that computes the
/// identities of an action it lost the answer to ([`share_identities`]) takes the user from that
/// acknowledgement, and not from its own process, which a bridge's helper does not share.
#[must_use]
pub fn local_actor(uid: u64) -> crate::ids::ActorId {
    crate::ids::ActorId::new(format!("{LOCAL_PRINCIPAL_PREFIX}{uid}"))
        .unwrap_or_else(|_| crate::ids::ActorId::new("local").expect("a valid principal"))
}

/// The identities of the grant and of the invitation that carries it, for a share written by
/// `actor_id` as `action`.
///
/// They are derived from the actor and the action the caller named, not minted fresh. An attempt
/// that ended before it recorded its answer therefore left a grant and an invitation the host can
/// find by that actor's action, and a retry is answered from them; a client that lost the answer
/// computes the same identities to read what became of the action. An action is claimed per
/// actor, so two actors that send one action identifier write two shares, and neither finds the
/// other's.
#[must_use]
pub fn share_identities(
    actor_id: &crate::ids::ActorId,
    action: crate::scalars::Uuid,
) -> (GrantId, crate::ids::InvitationId) {
    (
        GrantId::new(derived_identity(
            action,
            format!("grant/{}", actor_id.as_str()).as_bytes(),
        )),
        crate::ids::InvitationId::new(derived_identity(
            action,
            format!("invitation/{}", actor_id.as_str()).as_bytes(),
        )),
    )
}

/// The identity of the grant a transfer writes, derived from the actor that performs it and its
/// action, so the plan an owner confirms names it before the action exists, and a retry finds it.
#[must_use]
pub fn transfer_identity(
    actor_id: &crate::ids::ActorId,
    action_id: crate::ids::ActionId,
) -> GrantId {
    GrantId::new(derived_identity(
        action_id.get(),
        format!("transfer/{}", actor_id.as_str()).as_bytes(),
    ))
}

/// One identity derived from an action identifier and a purpose.
///
/// Two identities from one action have to differ, and both have to be the same on a retry, so they
/// are the digest of the action and a purpose label rather than anything freshly random.
fn derived_identity(action: crate::scalars::Uuid, purpose: &[u8]) -> crate::scalars::Uuid {
    let digest =
        kr_cbor::sha256(&[b"kr-sharing/1".as_slice(), purpose, action.as_bytes()].concat());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    crate::scalars::Uuid::from_bytes(bytes)
}

/// Parameters of `grant.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantListParams {
    /// One session, or null for every session the caller may see.
    pub session_id: Nullable<SessionId>,
    /// Whether expired and revoked grants are included.
    pub include_resolved: bool,
}

/// The result of `grant.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantListResult {
    /// The grants, ordered by identity.
    pub grants: Vec<GrantSummary>,
}

/// Parameters of `device.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceListParams {
    /// Whether revoked devices are included.
    pub include_revoked: bool,
}

/// One paired device as `device.list` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceSummary {
    /// The device.
    pub device_id: DeviceId,
    /// The name it was paired under.
    pub display_name: String,
    /// The grant it holds.
    pub grant_id: GrantId,
    /// When it was paired.
    pub paired_at_ms: TimestampMs,
    /// Whether the device has been revoked.
    pub revoked: bool,
    /// The device's four purpose-separated public keys, as its pairing bound them.
    ///
    /// Null for a device paired before this host kept all four, until it declares the rest through
    /// `device.keys.complete`. Another device seals to a device's stored-envelope key only when this
    /// host reports it, because the pairing the owner approved is what binds it to the device.
    pub keys: Nullable<crate::pairing::DevicePublicKeys>,
    /// Whether the device's grant lets it manage this host, which is what an owner's device holds.
    pub manages_host: bool,
    /// What the device said it runs on. Display text, never authority.
    pub platform: crate::pairing::DevicePlatform,
    /// When the device's pairing ends, in UTC milliseconds. Null for a pairing that never ends.
    ///
    /// A share to this device cannot outlast it.
    pub grant_expires_at_ms: Nullable<TimestampMs>,
    /// Whether the host finds the pairing run out now, decided on its settled clock as admission
    /// decides it, and not from a record that changes only when the host first finds the end.
    pub grant_expired: bool,
    /// Whether the pairing admits every session of this environment. Such a device holds every
    /// session through its pairing already, so a share to it adds nothing the transport can use.
    pub all_sessions: bool,
}

/// The result of `device.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceListResult {
    /// The devices, ordered by identity.
    pub devices: Vec<DeviceSummary>,
    /// The revision in force when the list was taken.
    pub authority_revision: AuthorityRevision,
    /// The last time this host synchronised the remote authority feed, when it has.
    pub feed_synchronised_at_ms: Nullable<TimestampMs>,
    /// True when this host's reading of the revocation feed is not current: its last attempt
    /// failed, its last synchronisation is too old, or its age cannot be told. The revocation
    /// status shown may then be stale.
    pub feed_stale: bool,
    /// True when the feed answered that this host was removed from it.
    ///
    /// The host then learns no revocation from the feed again. The default non-expiring owner
    /// grants stay usable; the grants that rest on the feed are refused until the owner acts at the
    /// host: organisation leases, and personal remote access under a bounded offline-validity
    /// policy or on a host that is exclusively organisation-managed.
    /// [`Self::feed_synchronised_at_ms`] is the last time the feed answered before that.
    pub feed_removed: bool,
}

/// Parameters of `device.revoke`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceRevokeParams {
    /// The device to revoke. Every grant it holds goes with it.
    pub device_id: DeviceId,
}

/// Parameters of `device.preview_key.update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DevicePreviewKeyUpdateParams {
    /// The device rotating its key. A device may rotate only its own.
    pub device_id: DeviceId,
    /// The new notification-preview public key.
    pub notification_preview: crate::scalars::NotificationPreviewKey,
    /// The key revision.
    #[serde(default)]
    pub revision: DeviceKeyRevision,
}

/// The result of `device.preview_key.update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DevicePreviewKeyUpdateResult {
    /// The device whose key changed.
    pub device_id: DeviceId,
    /// The key revision now on record.
    #[serde(default)]
    pub revision: DeviceKeyRevision,
    /// The key now on record.
    pub notification_preview: crate::scalars::NotificationPreviewKey,
}

/// The domain a device's declaration of its own public keys is signed under.
pub const DEVICE_KEYS_DOMAIN: &str = "kr-device-keys/1";

/// What a device signs to declare its four public keys to a host that recorded only two of them.
///
/// A device paired before its host kept every key declares the rest once. The declaration names
/// the device and all four keys, and it is signed by the authorisation key the host recorded at
/// pairing, which is what binds the new keys to the device the owner approved: the same binding the
/// signed bundle gave the keys the host did record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceKeysDeclaration {
    /// The device, as the host named it when it committed the pairing.
    pub device_id: DeviceId,
    /// All four of the device's public keys.
    pub keys: crate::pairing::DevicePublicKeys,
}

impl DeviceKeysDeclaration {
    /// Builds the canonical bytes the signature covers: `CBOR(["kr-device-keys/1", declaration])`.
    ///
    /// # Errors
    ///
    /// Returns a CBOR error when the declaration cannot be represented in KR-CBOR-1.
    pub fn signing_input(&self) -> Result<Vec<u8>, kr_cbor::CborError> {
        Ok(kr_cbor::encode(&kr_cbor::signing_value(
            DEVICE_KEYS_DOMAIN,
            vec![kr_cbor::to_canonical_value(self)?],
        )))
    }
}

/// Parameters of `device.keys.complete`.
///
/// The device is the one the connection authenticated as; the parameters name nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceKeysCompleteParams {
    /// All four of the device's public keys. The two the host recorded at pairing must be among
    /// them unchanged.
    pub keys: crate::pairing::DevicePublicKeys,
    /// The Ed25519 signature over [`DeviceKeysDeclaration::signing_input`], by the authorisation
    /// key the host recorded for this device.
    pub signature: crate::scalars::Signature64,
}

/// The result of `device.keys.complete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceKeysCompleteResult {
    /// The device whose keys are on record.
    pub device_id: DeviceId,
    /// The four keys now on record.
    pub keys: crate::pairing::DevicePublicKeys,
}

/// Why a host would not answer under an organisation's authority.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MembershipRefusal {
    /// The host holds no lease for that organisation at all.
    NoLease,
    /// The lease this host holds has expired. A connected transport does not extend it.
    LeaseExpired,
    /// The lease is for another organisation, or was signed under a policy revision this host has
    /// not pinned.
    WrongAuthority,
}

impl MembershipRefusal {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoLease => "no_lease",
            Self::LeaseExpired => "lease_expired",
            Self::WrongAuthority => "wrong_authority",
        }
    }
}

impl fmt::Display for MembershipRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A host owner's bounded offline-validity policy for personal remote access.
///
/// Section 10 makes this optional and explicit. The default personal owner grant stays
/// account-free and non-expiring, so independent operation never depends on a cloud lease; an
/// owner who wants a bound chooses one, and the host shows the feed status and the last successful
/// synchronisation beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfflineValidityPolicy {
    /// How long personal remote access stays valid without a successful authority-feed
    /// synchronisation.
    pub maximum_offline_ms: DurationMs,
    /// The last successful synchronisation, when there has been one.
    pub last_synchronised_at_ms: Nullable<TimestampMs>,
}

/// What this host shows about the remote authority feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthorityFeedStatus {
    /// The latest revision this host has accepted. It never goes backwards.
    pub accepted_revision: AuthorityRevision,
    /// The last successful synchronisation, when there has been one.
    pub last_synchronised_at_ms: Nullable<TimestampMs>,
    /// True when this host's reading of the revocation feed is not current: its last attempt
    /// failed, its last synchronisation is too old, or its age cannot be told. The revocation
    /// status shown may then be stale.
    pub stale: bool,
    /// When the feed answered that this host was removed from it, when it did.
    pub removed_at_ms: Nullable<TimestampMs>,
    /// How many retained revocation records have not yet been acknowledged by every enrolled host.
    pub unacknowledged_records: u32,
}

#[cfg(test)]
mod tests {
    use kr_cbor::{CanonicalMap, CanonicalValue, Limits};

    use super::*;
    use crate::envelope::ParamsValue;
    use crate::wire;

    #[test]
    fn each_role_carries_everything_the_role_below_it_carries() {
        for pair in SessionRole::ALL.windows(2) {
            let (lower, higher) = (pair[0], pair[1]);
            for right in lower.default_actions() {
                assert!(
                    higher.default_actions().contains(right),
                    "{higher} drops {right}, which {lower} carries"
                );
            }
        }
    }

    #[test]
    fn a_viewer_receives_question_respond_only_when_the_issuer_asks_for_it() {
        let plain = RoleSelection::plain(SessionRole::Viewer);
        assert!(!plain.actions().contains(&ActionRight::QuestionRespond));

        let opted = RoleSelection {
            include_question_respond: true,
            ..RoleSelection::plain(SessionRole::Viewer)
        };
        assert!(opted.actions().contains(&ActionRight::QuestionRespond));
        assert!(
            AuthorityNotice::for_actions(&opted.actions())
                .contains(&AuthorityNotice::AgentPermissions),
            "the option carries the notice that explains what an answer is"
        );
    }

    #[test]
    fn a_plain_selection_adds_no_history_and_no_live_screen() {
        let history = RoleSelection::plain(SessionRole::Reviewer).history();
        assert!(!history.include_live_screen);
        assert!(history.lower_bound_ms.as_ref().is_none());
        assert!(history.named_questions.is_empty());
        assert!(history.named_approvals.is_empty());
    }

    /// A selection as the release before wrote it, which has no earlier-history span: the six
    /// members of a plain viewer selection, with `span` added when one is given.
    fn selection_map(span: Option<CanonicalValue>) -> CanonicalValue {
        let mut members = vec![
            ("role".to_owned(), CanonicalValue::Text("viewer".to_owned())),
            ("history_from_cursor_ms".to_owned(), CanonicalValue::Null),
            (
                "include_live_screen".to_owned(),
                CanonicalValue::Bool(false),
            ),
            (
                "include_question_respond".to_owned(),
                CanonicalValue::Bool(false),
            ),
            (
                "named_questions".to_owned(),
                CanonicalValue::Array(Vec::new()),
            ),
            (
                "named_approvals".to_owned(),
                CanonicalValue::Array(Vec::new()),
            ),
        ];
        if let Some(span) = span {
            members.push(("history_back_ms".to_owned(), span));
        }
        CanonicalValue::Map(CanonicalMap::from_entries(members).expect("distinct keys"))
    }

    /// A selection with no span has the bytes of a selection of the release before: it reads as no
    /// span, encodes to the bytes it was read from, and is what a plain selection writes.
    #[test]
    fn a_selection_without_the_earlier_history_span_reads_as_no_span_and_encodes_to_the_same_bytes()
    {
        let earlier = selection_map(None);
        let bytes = kr_cbor::encode(&earlier);
        let read = wire::decode::<RoleSelection>(&bytes, &Limits::DEFAULT);
        assert!(
            read.is_ok(),
            "a selection without the span is read: {read:?}"
        );
        let read = read.expect("read above");
        assert!(
            read.history_back_ms.as_ref().is_none(),
            "it reads as no span"
        );
        assert_eq!(read, RoleSelection::plain(SessionRole::Viewer));
        assert_eq!(
            kr_cbor::to_canonical_vec(&read).expect("bytes"),
            bytes,
            "it encodes to the bytes it was read from"
        );
        assert_eq!(
            kr_cbor::to_canonical_value(&RoleSelection::plain(SessionRole::Viewer))
                .expect("a value"),
            earlier,
            "a plain selection writes no member for the span"
        );
        let typed = ParamsValue::from(earlier).to_typed::<RoleSelection>();
        assert_eq!(
            typed.ok(),
            Some(read),
            "the parameters' own door reads it too"
        );
    }

    /// A span is written as its number and read back as the same number.
    #[test]
    fn an_earlier_history_span_is_written_with_its_value_and_read_back() {
        let span = CanonicalValue::Integer(3_600_000_u64.into());
        let bytes = kr_cbor::encode(&selection_map(Some(span.clone())));
        let read = wire::decode::<RoleSelection>(&bytes, &Limits::DEFAULT);
        assert!(read.is_ok(), "a selection with a span is read: {read:?}");
        let read = read.expect("read above");
        assert_eq!(
            read.history_back_ms.as_ref().map(|span| span.get()),
            Some(3_600_000),
            "the span is read as it was written"
        );
        let CanonicalValue::Map(written) = kr_cbor::to_canonical_value(&read).expect("a value")
        else {
            unreachable!("a selection is a map");
        };
        assert_eq!(
            written.get("history_back_ms"),
            Some(&span),
            "the span is written with its value"
        );
        assert_eq!(
            kr_cbor::to_canonical_vec(&read).expect("bytes"),
            bytes,
            "it encodes to the bytes it was read from"
        );
    }

    /// A null span is not a second spelling of no span: the one encoding that a selection with no
    /// span has leaves the member out, so a null does not re-encode to itself and is refused.
    #[test]
    fn a_present_null_span_is_refused_at_the_canonical_door_as_non_canonical() {
        let nulled = selection_map(Some(CanonicalValue::Null));
        let refused = wire::decode::<RoleSelection>(&kr_cbor::encode(&nulled), &Limits::DEFAULT);
        assert!(refused.is_err(), "a null span is refused: {refused:?}");
        let error = refused.expect_err("refused above");
        assert_eq!(error.rule(), "non_canonical", "{error}");
        assert_eq!(wire::refusal_code(&error).as_str(), "INVALID_ARGUMENT");
        let through_params = ParamsValue::from(nulled).to_typed::<RoleSelection>();
        assert!(
            through_params.is_err(),
            "the parameters' own door refuses it too: {through_params:?}"
        );
        assert_eq!(
            through_params.expect_err("refused above").rule(),
            "non_canonical"
        );
    }

    /// The published schema says what the wire accepts: the member may be left out and is never
    /// null, so a client type generated from it cannot hold a span that the wire refuses.
    #[test]
    fn the_schema_declares_the_earlier_history_span_optional_and_never_null() {
        let schema = crate::schema::protocol_schema();
        let selection = &schema["$defs"]["RoleSelection"];
        let member = &selection["properties"]["history_back_ms"];
        assert_eq!(
            member["$ref"], "#/$defs/DurationMs",
            "the member is a duration and nothing else: {member}"
        );
        for alternative in ["anyOf", "oneOf", "type"] {
            assert!(
                member.get(alternative).is_none(),
                "the member has no {alternative}, so it has no null arm: {member}"
            );
        }
        let required = selection["required"]
            .as_array()
            .expect("the selection lists its required members");
        assert!(
            required.iter().all(|name| name != "history_back_ms"),
            "the member is not required: {required:?}"
        );
        assert!(
            required.iter().any(|name| name == "role"),
            "the other members still are"
        );
    }

    /// A selection as the release before declares it, a closed type with six members.
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct EarlierSelection {
        role: SessionRole,
        history_from_cursor_ms: Nullable<TimestampMs>,
        include_live_screen: bool,
        include_question_respond: bool,
        named_questions: CanonicalSet<QuestionId>,
        named_approvals: CanonicalSet<PendingResourceId>,
    }

    /// A reader of the release before reads the bytes that a selection with no span has, and
    /// refuses a selection with a span as a member it does not know, so a span fails closed there.
    #[test]
    fn a_reader_of_the_release_before_reads_a_selection_without_a_span_and_refuses_one_with_it() {
        let plain = kr_cbor::to_canonical_value(&RoleSelection::plain(SessionRole::Viewer))
            .expect("a value");
        let read = wire::from_value::<EarlierSelection>(&plain);
        assert!(
            read.is_ok(),
            "the release before reads what a plain selection writes: {read:?}"
        );
        let spanned = selection_map(Some(CanonicalValue::Integer(3_600_000_u64.into())));
        let refused = wire::from_value::<EarlierSelection>(&spanned);
        assert!(refused.is_err(), "the release before refuses a span");
        let error = refused.expect_err("refused above");
        assert_eq!(error.rule(), "unknown_field", "{error}");
        assert_eq!(wire::refusal_code(&error).as_str(), "UNSUPPORTED_SCHEMA");
    }

    #[test]
    fn terminal_input_always_carries_the_account_notice() {
        let notices = AuthorityNotice::for_actions(&[ActionRight::TerminalInput]);
        assert!(notices.contains(&AuthorityNotice::AccountAccess));
        assert!(
            AuthorityNotice::AccountAccess
                .sentence()
                .contains("runs as your account")
        );
    }

    #[test]
    fn every_role_and_notice_resolves_from_its_own_wire_string() {
        for role in SessionRole::ALL {
            assert_eq!(SessionRole::from_wire(role.as_str()), Some(role));
        }
        for notice in AuthorityNotice::ALL {
            assert_eq!(
                serde_json::to_value(notice).expect("a notice encodes"),
                serde_json::Value::String(notice.as_str().to_owned())
            );
        }
    }
}
