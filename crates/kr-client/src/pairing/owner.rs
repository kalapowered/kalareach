//! An owner device answering the owner-confirmation challenges its hosts issue.
//!
//! Section 10 has six actions need a fresh owner confirmation bound to the exact action digest,
//! destination keys and rights, host, nonce and a short expiry, and prefers a protected native
//! ceremony on the unlocked owner device. A caller on the host (`kr pair invite`, `kr pair
//! confirm`, the project service) asks the host for a challenge; this device reads it from
//! `owner.confirmation.pending`, runs its platform's ceremony, signs the challenge with its
//! authorisation key on the `owner_device_presence` channel, and sends the proof with
//! `owner.confirmation.complete`.
//!
//! # Before anything is signed
//!
//! A challenge is signed only when what the person is shown is bound to what is signed. Matching
//! the action's name and rights is not enough, because two invitations with the same rights can
//! differ in origin, expiry or scope, so wherever this device can recompute the digest from what
//! it shows, it does ([`check`]). A challenge that fails any check is listed as one that cannot be
//! checked, and is never signed.
//!
//! # What this does not protect
//!
//! The authorisation key also signs every connection handshake, silently, so it is not held behind
//! the ceremony; the ceremony guards the signing path. A process that already controls the
//! device's files and keys can sign without it, as section 10 says of any software-only account.

use std::sync::Arc;
use std::time::Duration;

use kr_crypto::keys::AuthorisationKeyPair;
use kr_pairing::platform::PairingClock;
use kr_protocol::confirmation::{
    CLOCK_PURPOSE, CatalogueTrustPlan, ConfirmationDisplay, DescribedAction,
    ExclusiveManagementPlan, OrganisationEnrolPlan, OwnerConfirmationCompleteParams,
    OwnerConfirmationCompleteResult, OwnerConfirmationPendingParams,
    OwnerConfirmationPendingResult, PendingConfirmation, PluginInstallPlan, TransferControlPlan,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::GrantExpiry;
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::invitation::{
    InviteGrantKind, InviteModeKind, PairCandidateView, issuance_digest,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{
    ConfirmationChannel, DevicePlatform, OwnerConfirmationRequest, ProposedGrant, RendezvousOrigin,
    SensitiveAction, group_verification_value,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable};
use kr_protocol::sharing::SessionRole;
use serde::Serialize;

use super::BoxFuture;
use super::invitation::origin_host;
use super::paired::PairedHost;
use crate::error::ClientError;
use crate::session::Session;

/// How long a completion may stay acceptable to the host. A challenge lives two minutes; its
/// answer is sent at once or not at all.
const COMPLETION_TTL: DurationMs = DurationMs::new(60_000);

/// The longest reason a ceremony is given. The platforms' dialogs show one short line.
pub const MAX_REASON_CHARS: usize = 200;

/// How long a host may take to take an answer. A host that holds its connection open and answers
/// nothing ends the review not confirmed at this bound, rather than holding the review, and
/// whatever waits on it, for as long as the connection stays open.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How a device reaches its host's owner-confirmation methods.
///
/// [`SessionChannel`] is the product's: the device's own authorised session. A test puts a layer
/// that alters what the host listed, or counts what is sent, in its place.
pub trait OwnerChannel: Send + Sync {
    /// Reads the challenges the host holds open.
    fn pending(&self) -> BoxFuture<'_, Result<OwnerConfirmationPendingResult, ClientError>>;

    /// Checks `wanted` at the writer. A receipt alone proves no answer.
    fn complete<'a>(
        &'a self,
        params: &'a OwnerConfirmationCompleteParams,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> BoxFuture<'a, Result<Option<OwnerConfirmationCompleteResult>, ClientError>>;

    /// Whether the host's hello says it writes the placement reading under its own label. A
    /// channel with no hello of a host says no, and a statement is then the publisher's whole.
    fn host_states_placement_reading(&self) -> bool;
}

/// A method that takes no parameters, as the empty map the protocol expects.
#[derive(Serialize)]
struct NoParams {}

/// The owner-confirmation methods over this device's authorised session with a host.
#[derive(Debug)]
pub struct SessionChannel {
    session: Arc<Session>,
    environment: EnvironmentId,
}

impl SessionChannel {
    /// The channel over `session`, targeting the host's environment.
    ///
    /// # Errors
    ///
    /// Returns the session's failure when the host cannot say which environment it is.
    pub async fn open(session: Arc<Session>) -> Result<Self, ClientError> {
        let info: HostInfoResult = session.read(Method::HostInfo, &NoParams {}).await?;
        Ok(Self {
            session,
            environment: info.environment_id,
        })
    }

    /// The session the channel uses.
    #[must_use]
    pub const fn session(&self) -> &Arc<Session> {
        &self.session
    }
}

impl OwnerChannel for SessionChannel {
    fn host_states_placement_reading(&self) -> bool {
        self.session.transport().host_states_placement_reading()
    }

    fn pending(&self) -> BoxFuture<'_, Result<OwnerConfirmationPendingResult, ClientError>> {
        Box::pin(async move {
            self.session
                .read(
                    Method::OwnerConfirmationPending,
                    &OwnerConfirmationPendingParams {
                        setup: self.session.transport().supports_plugin_setup(),
                    },
                )
                .await
        })
    }

    fn complete<'a>(
        &'a self,
        params: &'a OwnerConfirmationCompleteParams,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> BoxFuture<'a, Result<Option<OwnerConfirmationCompleteResult>, ClientError>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + ANSWER_WITHIN;
            let composed = self
                .session
                .compose(
                    Method::OwnerConfirmationComplete,
                    kr_protocol::ids::ActionId::new(kr_transport::random::fresh_uuid_v4()?),
                    ActionTarget::environment(self.environment),
                    None,
                    &NoParams {},
                    params,
                    COMPLETION_TTL,
                )
                .await?;
            self.session
                .send_once_before(&composed, deadline, wanted)
                .await
                .map(|settled| settled.result().and_then(|value| value.to_typed().ok()))
        })
    }
}

/// The decisions a successful setup must report for this signed plan.
#[must_use]
pub fn setup_decisions(
    plan: &kr_protocol::confirmation::PluginSetupPlan,
) -> Option<Vec<(&str, kr_protocol::catalogue::PluginGrantRequirement)>> {
    use kr_plugin_sdk::capability::PluginCapability;
    use kr_protocol::catalogue::PluginGrantRequirement;

    plan.requested
        .iter()
        .map(|name| {
            let cap = PluginCapability::ALL
                .iter()
                .find(|cap| cap.as_str() == name)?;
            let requirement = if cap.confirmed_on_every_release() {
                PluginGrantRequirement::ConfirmedInstallationGrant
            } else if cap.requires_installation_grant() {
                PluginGrantRequirement::InstallationGrant
            } else if cap.within_default_ceiling() || plan.ceiling.contains(name) {
                PluginGrantRequirement::WithinCeiling
            } else {
                PluginGrantRequirement::RepositoryGrant
            };
            (plan.params.grant.contains(name)
                == (requirement != PluginGrantRequirement::WithinCeiling))
                .then_some((name.as_str(), requirement))
        })
        .collect()
}

/// Which ceremony a device offers, so an interface can name its button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CeremonyKind {
    /// Touch ID, with the password or the passcode as its fallback.
    TouchId,
    /// The device password, on a Mac without Touch ID.
    Password,
    /// Face ID, with the passcode as its fallback.
    FaceId,
    /// The passcode, on an iPhone or iPad without Touch ID or Face ID set up.
    Passcode,
    /// A strong biometric on an Android phone (a fingerprint, a face or an iris), with the screen
    /// lock as its fallback where the system allows one.
    Biometric,
    /// The screen lock (a PIN, a pattern or a password) on an Android phone with no strong
    /// biometric set up.
    ScreenLock,
    /// Windows Hello.
    WindowsHello,
    /// None: this device cannot check that it is its owner in front of it.
    None,
}

/// What a ceremony answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeremonyOutcome {
    /// The person completed it.
    Confirmed,
    /// The person declined, cancelled or failed it, or it was not answered in time.
    NotConfirmed,
    /// The device has no ceremony to run.
    Unavailable,
}

/// The platform's user-verification ceremony.
///
/// It is the operating system's own dialog, which is where the evidence of presence comes from: a
/// click the page or desktop automation can synthesise can open it, and cannot complete it.
pub trait Ceremony: Send + Sync {
    /// Which ceremony this is.
    fn kind(&self) -> CeremonyKind;

    /// Runs the ceremony for `reason`, and ends it when `within` passes.
    fn verify<'a>(&'a self, reason: &'a str, within: Duration) -> BoxFuture<'a, CeremonyOutcome>;
}

/// What a checked challenge approves, as the person is shown it.
#[derive(Clone, PartialEq, Eq)]
pub enum Subject {
    /// Issuing an invitation.
    IssueInvitation {
        /// How it will be offered.
        mode: InviteModeKind,
        /// The origin a code invitation reserves at.
        origin: Option<RendezvousOrigin>,
        /// Which rules the proposal is checked against.
        grant_kind: InviteGrantKind,
        /// The exact proposal.
        proposed_grant: ProposedGrant,
    },
    /// Adding a device.
    ConfirmDevice {
        /// The device, its keys and the value both devices display.
        candidate: PairCandidateView,
        /// The grant it would receive.
        proposed_grant: ProposedGrant,
    },
    /// Trusting the host's clock again.
    EstablishClock,
    /// Adopting a repository's trust root, as the host's catalogue described the enrolment: the
    /// plan whose digest this device recomputed from what it shows.
    CatalogueAdd(CatalogueTrustPlan),
    /// Installing a release with a grant, as the host's catalogue described the installation: the
    /// plan whose digest this device recomputed from what it shows.
    PluginInstall(PluginInstallPlan),
    /// An exact setup request from this paired device.
    PluginSetup(Box<kr_protocol::confirmation::PluginSetupPlan>),
    /// Handing a session's control to another device, as the host described the transfer: the
    /// plan whose digest this device recomputed from what it shows.
    TransferControl(Box<TransferControlPlan>),
    /// Opting the host into an organisation's policy and pinning the keys that sign it: the plan
    /// whose digest this device recomputed from the keys it shows.
    EnrolOrganisation(OrganisationEnrolPlan),
    /// Making the host exclusively organisation-managed, or ending that: the plan whose digest
    /// this device recomputed from what it shows.
    SetExclusiveManagement(ExclusiveManagementPlan),
    /// An action its caller described by class, rights and digest only.
    Described(DescribedAction),
}

impl std::fmt::Debug for Subject {
    /// Which action it is, and an invitation's mode and kind of grant. Never an origin, a grant's
    /// scopes, a candidate's description or an action's words, which are what a person typed or a
    /// device sent.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IssueInvitation {
                mode, grant_kind, ..
            } => formatter
                .debug_struct("IssueInvitation")
                .field("mode", mode)
                .field("grant_kind", grant_kind)
                .finish_non_exhaustive(),
            Self::ConfirmDevice { .. } => formatter
                .debug_struct("ConfirmDevice")
                .finish_non_exhaustive(),
            Self::EstablishClock => formatter.write_str("EstablishClock"),
            Self::CatalogueAdd(_) => formatter.write_str("CatalogueAdd(..)"),
            Self::PluginSetup(_) => formatter.write_str("PluginSetup(..)"),
            Self::PluginInstall(_) => formatter.write_str("PluginInstall(..)"),
            Self::TransferControl(_) => formatter.write_str("TransferControl(..)"),
            Self::EnrolOrganisation(_) => formatter.write_str("EnrolOrganisation(..)"),
            Self::SetExclusiveManagement(_) => formatter.write_str("SetExclusiveManagement(..)"),
            Self::Described(_) => formatter.write_str("Described(..)"),
        }
    }
}

/// Why a challenge could not be checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CannotCheck {
    /// It names another host than the one this device paired with.
    AnotherHost,
    /// What it shows is another kind of action than the one it would authorise.
    ActionMismatch,
    /// What it shows is not what its digest covers.
    DigestMismatch,
    /// It sends authority to keys the action does not name, or names none where it should.
    Destination,
    /// Its rights are not the rights it shows.
    Rights,
    /// What it shows could not be encoded to check.
    Unreadable,
    /// What it would authorise cannot be said in one line of the platform's prompt.
    CannotShow,
    /// The value it shows is not a verification value.
    Value,
}

/// Checks that what a challenge shows is what it would authorise, on the host it is for.
///
/// # Errors
///
/// Returns why the challenge cannot be checked.
pub fn check(pending: &PendingConfirmation, host: &PairedHost) -> Result<Subject, CannotCheck> {
    let request = &pending.request;
    if request.host_device_id != host.host_device_id
        || request.host_endpoint_id != host.host_endpoint_id
    {
        return Err(CannotCheck::AnotherHost);
    }
    let expect = |action: SensitiveAction| {
        if request.action == action {
            Ok(())
        } else {
            Err(CannotCheck::ActionMismatch)
        }
    };
    let rights = |shown: &kr_protocol::scalars::CanonicalSet<ActionRight>| {
        if &request.destination_rights == shown {
            Ok(())
        } else {
            Err(CannotCheck::Rights)
        }
    };
    let no_destination = || {
        if request.destination_keys.is_present() {
            Err(CannotCheck::Destination)
        } else {
            Ok(())
        }
    };
    match &pending.display {
        ConfirmationDisplay::IssueInvitation {
            mode,
            rendezvous_origin,
            grant_kind,
            proposed_grant,
        } => {
            expect(SensitiveAction::IssueInvitation)?;
            let digest = issuance_digest(
                *mode,
                rendezvous_origin.as_ref(),
                *grant_kind,
                proposed_grant,
            )
            .map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            rights(&proposed_grant.actions)?;
            Ok(Subject::IssueInvitation {
                mode: *mode,
                origin: rendezvous_origin.as_ref().cloned(),
                grant_kind: *grant_kind,
                proposed_grant: proposed_grant.clone(),
            })
        }
        ConfirmationDisplay::ConfirmDevice {
            candidate,
            proposed_grant,
            ..
        } => {
            expect(SensitiveAction::ConfirmDevice)?;
            // The digest binds the host's transcript and the candidate's key digest, which no owner
            // device can recompute; the value both devices show is the person's check that the
            // candidate is the device in front of them.
            if request.destination_keys.as_ref() != Some(&candidate.keys) {
                return Err(CannotCheck::Destination);
            }
            // The value goes into the platform's own dialog as it is, so it has to be the value a
            // host computes and nothing else.
            if !is_verification_value(&candidate.verification_value) {
                return Err(CannotCheck::Value);
            }
            rights(&proposed_grant.actions)?;
            Ok(Subject::ConfirmDevice {
                candidate: candidate.clone(),
                proposed_grant: proposed_grant.clone(),
            })
        }
        ConfirmationDisplay::EstablishClock => {
            expect(SensitiveAction::ChangeHostAuthority)?;
            let digest = kr_pairing::confirm::action_digest(&CLOCK_PURPOSE)
                .map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            if !request.destination_rights.is_empty() {
                return Err(CannotCheck::Rights);
            }
            Ok(Subject::EstablishClock)
        }
        ConfirmationDisplay::Described(described) => {
            expect(described.action)?;
            if described.action_digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            if described.destination_keys != request.destination_keys {
                return Err(CannotCheck::Destination);
            }
            rights(&described.destination_rights)?;
            Ok(Subject::Described(described.clone()))
        }
        ConfirmationDisplay::CatalogueAdd { .. } => {
            expect(SensitiveAction::TrustRepositoryRoot)?;
            // The plan is built again from what the person is shown, so a host that shows one
            // enrolment and asks for the confirmation of another is found here.
            let plan =
                CatalogueTrustPlan::of_display(&pending.display).ok_or(CannotCheck::Unreadable)?;
            let digest = plan.action_digest().map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            rights(&kr_protocol::scalars::CanonicalSet::new())?;
            Ok(Subject::CatalogueAdd(plan))
        }
        ConfirmationDisplay::TransferControl(plan) => {
            expect(SensitiveAction::ChangeHostAuthority)?;
            // The digest is built again from what the person is shown, so a host that shows one
            // transfer and asks for the confirmation of another is found here. The device the
            // control goes to and the rights it is given are the challenge's own members too.
            let digest = plan.action_digest().map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            if request.destination_keys.as_ref() != Some(&plan.to_keys) {
                return Err(CannotCheck::Destination);
            }
            rights(&plan.actions)?;
            Ok(Subject::TransferControl(plan.clone()))
        }
        ConfirmationDisplay::PluginSetup(plan) => {
            expect(SensitiveAction::GrantExecutableCapability)?;
            no_destination()?;
            rights(&kr_protocol::scalars::CanonicalSet::new())?;
            let params = &plan.params;
            if plan.host_device_id != host.host_device_id
                || params.device_id != host.device_id
                || params.grant_id != host.grant_id
                || plan.actor_id != kr_transport::listener::device_principal(&host.device_id)
                || !plan.enabled
                || setup_decisions(plan).is_none()
                || plan.notices != kr_protocol::confirmation::install_notices(&params.grant)
                || !plan.requested.windows(2).all(|pair| pair[0] < pair[1])
                || !plan.ceiling.windows(2).all(|pair| pair[0] < pair[1])
                || params
                    .grant
                    .iter()
                    .any(|cap| cap == "native_bridge.install" || !plan.requested.contains(cap))
                || params
                    .grant
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    != params.grant.len()
                || (params.prior == kr_protocol::agent_programs::SetupPrior::UntouchedSeed
                    && params.grant.is_empty())
            {
                return Err(CannotCheck::Unreadable);
            }
            if plan.action_digest().map_err(|_| CannotCheck::Unreadable)? != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            Ok(Subject::PluginSetup(plan.clone()))
        }
        ConfirmationDisplay::PluginInstall { .. } => {
            expect(SensitiveAction::GrantExecutableCapability)?;
            let plan =
                PluginInstallPlan::of_display(&pending.display).ok_or(CannotCheck::Unreadable)?;
            let digest = plan.action_digest().map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            rights(&kr_protocol::scalars::CanonicalSet::new())?;
            Ok(Subject::PluginInstall(plan))
        }
        ConfirmationDisplay::EnrolOrganisation { .. } => {
            expect(SensitiveAction::ChangeHostAuthority)?;
            // The keys are shown whole, so the digest is built again from them: a host that shows
            // one chain and asks for the confirmation of another is found here.
            let plan = OrganisationEnrolPlan::of_display(&pending.display)
                .ok_or(CannotCheck::Unreadable)?;
            let digest = plan.action_digest().map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            rights(&kr_protocol::scalars::CanonicalSet::new())?;
            Ok(Subject::EnrolOrganisation(plan))
        }
        ConfirmationDisplay::ExclusiveManagement { .. } => {
            expect(SensitiveAction::ChangeHostAuthority)?;
            let plan = ExclusiveManagementPlan::of_display(&pending.display)
                .ok_or(CannotCheck::Unreadable)?;
            let digest = plan.action_digest().map_err(|_| CannotCheck::Unreadable)?;
            if digest != request.action_digest {
                return Err(CannotCheck::DigestMismatch);
            }
            no_destination()?;
            rights(&kr_protocol::scalars::CanonicalSet::new())?;
            Ok(Subject::SetExclusiveManagement(plan))
        }
        // A device confirms only what it recomputes from what it shows, and it recomputes no
        // security key's enrolment: it refuses to check one rather than approve a digest it did
        // not build.
        ConfirmationDisplay::EnrolPresenceSigner(_) => Err(CannotCheck::Unreadable),
    }
}

/// The kinds of action a grant can let a device take, strongest first, as a prompt names them.
///
/// Every right belongs to exactly one kind, and a prompt names every kind a grant holds, each in
/// words that cover everything its rights allow, so no authority is shown as a smaller one. Host
/// management is the owner's and is named on its own.
const KINDS: [(&str, &[ActionRight]); 15] = [
    ("type in terminals", &[ActionRight::TerminalInput]),
    (
        "install, enable, pause and run automations",
        &[ActionRight::AutomationManage],
    ),
    (
        "change files",
        &[ActionRight::FilesUpload, ActionRight::FilesApplyDiff],
    ),
    (
        "direct agents",
        &[ActionRight::AgentPrompt, ActionRight::AgentCancel],
    ),
    (
        "answer agents' approval requests and questions",
        &[
            ActionRight::AgentApprovalRespond,
            ActionRight::QuestionRespond,
        ],
    ),
    ("share sessions with others", &[ActionRight::SessionShare]),
    (
        "create projects from repositories",
        &[ActionRight::ProjectCreate],
    ),
    (
        "create and remove workspaces",
        &[ActionRight::WorkspaceManage],
    ),
    (
        "create, rename and close sessions",
        &[
            ActionRight::SessionCreate,
            ActionRight::SessionRename,
            ActionRight::SessionClose,
        ],
    ),
    ("capture change sets", &[ActionRight::ChangesetCreate]),
    ("read files", &[ActionRight::FilesRead]),
    ("use voice", &[ActionRight::VoiceUse]),
    (
        "resize terminals",
        &[
            ActionRight::TerminalGeometry,
            ActionRight::TerminalGeometryTransfer,
        ],
    ),
    ("change terminal colours", &[ActionRight::TerminalPalette]),
    ("view sessions", &[ActionRight::SessionView]),
];

/// What a pairing's grant lets a device do, in the words a person is shown on every surface: the
/// owner's prompt, the pairing screen and the list of paired hosts.
///
/// A grant over no session says so, because the rights it carries are of no use on a session until
/// one is shared with the device: a guest holds none and reaches no session at all.
#[must_use]
pub fn describe_rights(
    rights: &kr_protocol::scalars::CanonicalSet<ActionRight>,
    sessions: &kr_protocol::grant::SessionSelector,
) -> String {
    authority_over(Rights::Listed, rights, sessions)
        .unwrap_or_else(|| "do what the host allows".to_owned())
}

/// How a line says what a grant lets a device do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rights {
    /// Each kind of thing the rights let it do, which names every one of them.
    Listed,
    /// The role whose rights these are exactly, which stands for every one of them, and the kinds
    /// listed where the rights are not exactly a role's.
    Role,
}

/// The words for what a pairing grant lets a device do, or `None` when a right has no words here.
fn authority_over(
    form: Rights,
    rights: &kr_protocol::scalars::CanonicalSet<ActionRight>,
    sessions: &kr_protocol::grant::SessionSelector,
) -> Option<String> {
    const NONE: &str = "reach only the sessions shared with it";
    if !matches!(sessions, kr_protocol::grant::SessionSelector::None)
        || rights.contains(&ActionRight::HostManage)
    {
        return authority_in(form, rights, false);
    }
    if rights.is_empty() {
        return Some(NONE.to_owned());
    }
    authority_in(form, rights, false).map(|words| format!("{words}, and {NONE}"))
}

/// What `rights` let a device do, said as `form` says it: in the role they are exactly when the form
/// is [`Rights::Role`] and they are one's, and by listing the kinds otherwise. `of_the_session` says
/// the line names the session, so that the role is the session's.
fn authority_in(
    form: Rights,
    rights: &kr_protocol::scalars::CanonicalSet<ActionRight>,
    of_the_session: bool,
) -> Option<String> {
    if form == Rights::Role
        && let Some(role) = role_of(rights)
    {
        return Some(if of_the_session {
            format!("act as the session's {role}")
        } else {
            format!("act as a session {role}")
        });
    }
    authority(rights)
}

/// The role whose default rights are exactly `rights`, which is what the sharing sheet and the
/// invitation name the grant by. A set that is one right more or one right fewer is no role's.
fn role_of(rights: &kr_protocol::scalars::CanonicalSet<ActionRight>) -> Option<SessionRole> {
    SessionRole::ALL.into_iter().find(|role| {
        let defaults = role.default_actions();
        defaults.len() == rights.len() && defaults.iter().all(|right| rights.contains(right))
    })
}

/// What `rights` let a device do, in words, or `None` when a right has no words here.
fn authority(rights: &kr_protocol::scalars::CanonicalSet<ActionRight>) -> Option<String> {
    if rights.contains(&ActionRight::HostManage) {
        return Some("manage the host as an owner".to_owned());
    }
    let named = rights
        .iter()
        .all(|right| KINDS.iter().any(|(_, kind)| kind.contains(right)));
    if !named {
        return None;
    }
    let kinds: Vec<&str> = KINDS
        .iter()
        .filter(|(_, kind)| kind.iter().any(|right| rights.contains(right)))
        .map(|(phrase, _)| *phrase)
        .collect();
    Some(match kinds.as_slice() {
        [] => "do nothing".to_owned(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    })
}

/// How long a grant lasts, from `now_ms`, in words. Each unit is rounded up, so the words never
/// say a grant ends sooner than it does: 71 hours is "for 3 days".
fn duration(expiry: &GrantExpiry, now_ms: u64) -> String {
    const MINUTE_MS: u64 = 60_000;
    const HOUR_MS: u64 = 60 * MINUTE_MS;
    const DAY_MS: u64 = 24 * HOUR_MS;
    let GrantExpiry::At { expires_at_ms } = expiry else {
        return "until it is revoked".to_owned();
    };
    let left = expires_at_ms.get().saturating_sub(now_ms);
    let minutes = left.div_ceil(MINUTE_MS);
    let hours = left.div_ceil(HOUR_MS);
    match (minutes, hours) {
        (0, _) => "for no time at all".to_owned(),
        (1, _) => "for 1 minute".to_owned(),
        (2..=119, _) => format!("for {minutes} minutes"),
        (_, ..=47) => format!("for {hours} hours"),
        _ => format!("for {} days", left.div_ceil(DAY_MS)),
    }
}

/// How much a prompt says of the organisation a grant answers to.
#[derive(Clone, Copy)]
enum Membership {
    /// The start of its identifier and the enrolment of this host that the grant names.
    Full,
    /// The start of its identifier.
    Organisation,
    /// That the grant answers to an organisation's membership, and no more.
    Members,
    /// Nothing: the page beside the line lists the organisation and the enrolment.
    Unsaid,
}

/// What a grant that requires an organisation's membership says of it in a prompt, or nothing for
/// a personal grant: the access answers to the organisation's lease, so a person who confirms it
/// is told so where the line has room. A line with none says nothing of it, and the page beside
/// the line lists the organisation and the enrolment.
fn membership(grant: &ProposedGrant, form: Membership) -> String {
    grant
        .organisation
        .as_ref()
        .map_or_else(String::new, |requirement| {
            let start = organisation_start(&requirement.organisation_id);
            match form {
                Membership::Full => format!(
                    ", only for members of organisation {start} (enrolment {})",
                    requirement.policy_revision.get()
                ),
                Membership::Organisation => format!(", only for members of organisation {start}"),
                Membership::Members => ", only for organisation members".to_owned(),
                Membership::Unsaid => String::new(),
            }
        })
}

/// The first 32 bits of an organisation's identifier, grouped.
fn organisation_start(organisation: &kr_protocol::ids::OrganisationId) -> String {
    group_verification_value(&organisation.to_string().replace('-', "")[..8])
}

/// Where a repository's metadata is served from.
enum Location {
    /// A named host.
    Host(String),
    /// A folder on the host's own machine.
    Folder,
    /// An address this prompt cannot name.
    Unknown,
}

/// Where the repository at `metadata_url` is served from, in the words a prompt uses.
fn location(metadata_url: &str) -> Location {
    match url::Url::parse(metadata_url) {
        Ok(url) if url.scheme() == "file" => Location::Folder,
        Ok(url) => url
            .host_str()
            .map_or(Location::Unknown, |name| Location::Host(name.to_owned())),
        Err(_) => Location::Unknown,
    }
}

/// The first eight characters of a hash a host reports, grouped as a verification value is, or
/// `None` when it is not a hash as a host writes one: sixty-four lower-case hexadecimal
/// characters.
fn hash_start(hash: &str) -> Option<String> {
    (hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| group_verification_value(&hash[..8]))
}

/// True for a verification value as a host computes it: eight lower-case hexadecimal characters.
fn is_verification_value(value: &str) -> bool {
    value.len() == kr_protocol::pairing::VERIFICATION_VALUE_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The first eight hexadecimal characters of a session's identity, which is how a person tells
/// sessions apart where no name is shown.
#[must_use]
pub fn session_label(session_id: kr_protocol::ids::SessionId) -> String {
    session_id.get().as_bytes()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The first eight hexadecimal characters of a digest, grouped as a value is.
fn digest_prefix(digest: &kr_protocol::scalars::Digest256) -> String {
    let hex: String = digest.as_bytes()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    group_verification_value(&hex)
}

/// The one line a platform's dialog shows for a subject, completing "KalaReach is trying to ...".
///
/// It names everything the confirmation would authorise: every kind of action the rights allow,
/// for how long, and to which device. Names a candidate or a host chose are display text: they are
/// shortened, and stripped of control characters, line separators and the characters that reorder
/// text, before they are shown. When what the challenge authorises cannot be said in one line of
/// at most [`MAX_REASON_CHARS`] characters, even with the names shortened, there is no line: a
/// prompt that left authority out would be asking the person to approve what it did not show.
///
/// A set of rights is said by listing the kinds of action it allows. Where that does not fit, a set
/// that is exactly one role's default rights is said by the role ("act as the session's
/// controller"), and a role's name stands for every right the role holds. It never stands for a set
/// that is one right more or fewer than a role's, which stays listed and, where the list does not
/// fit, has no line. The page that shows the line lists every right beside it.
///
/// # Errors
///
/// Returns [`CannotCheck::CannotShow`] when no line can say it all.
pub fn reason(subject: &Subject, host_name: &str, now_ms: u64) -> Result<String, CannotCheck> {
    if !is_showable(subject) {
        return Err(CannotCheck::CannotShow);
    }
    // Each pass says less than the one before. A host's name is shortened first; then what a grant
    // says of the organisation it answers to. The last of those leaves that to the page beside the
    // line: the clause only narrows the access the line states, so a line that has no room for it
    // is still the whole of what the confirmation authorises, and a grant that could be shown
    // without the clause is never made unshowable by it. The pass after them names the role whose
    // rights the grant is exactly, where it is one's: a role stands for every right it holds, as
    // host management's phrase does, so nothing the confirmation authorises is left out, and the
    // page beside the line lists each right. A grant that is not exactly a role's is listed in
    // every pass, and where the list does not fit there is no line.
    for (names, membership_form, form) in [
        (40, Membership::Full, Rights::Listed),
        (24, Membership::Full, Rights::Listed),
        (16, Membership::Full, Rights::Listed),
        (16, Membership::Organisation, Rights::Listed),
        (16, Membership::Members, Rights::Listed),
        (16, Membership::Unsaid, Rights::Listed),
        (16, Membership::Unsaid, Rights::Role),
    ] {
        let host = shown_host(host_name, names);
        let text = match subject {
            Subject::IssueInvitation {
                mode,
                origin,
                proposed_grant,
                ..
            } => {
                let offered = match (mode, origin) {
                    (InviteModeKind::Code, Some(origin)) => {
                        format!("a code at {}", shown(origin_host(origin), names + 20))
                    }
                    (InviteModeKind::Code, None) => "a code".to_owned(),
                    (InviteModeKind::Direct, _) => "a QR code on this network".to_owned(),
                };
                format!(
                    "issue an invitation from {host}: {offered}, for a device that may {} {}{}",
                    authority_over(
                        form,
                        &proposed_grant.actions,
                        &proposed_grant.session_selector
                    )
                    .ok_or(CannotCheck::CannotShow)?,
                    duration(&proposed_grant.expiry, now_ms),
                    membership(proposed_grant, membership_form)
                )
            }
            Subject::ConfirmDevice {
                candidate,
                proposed_grant,
            } => format!(
                "confirm adding {} ({}) to {host}, which may {} {}{}. {}",
                shown(candidate.device_name.as_str(), names),
                platform(candidate.platform),
                authority_over(
                    form,
                    &proposed_grant.actions,
                    &proposed_grant.session_selector
                )
                .ok_or(CannotCheck::CannotShow)?,
                duration(&proposed_grant.expiry, now_ms),
                membership(proposed_grant, membership_form),
                shows_value(&group_verification_value(&candidate.verification_value))
            ),
            Subject::EstablishClock => format!("trust the clock of {host} again"),
            Subject::CatalogueAdd(plan) => {
                let served = match location(&plan.metadata_url) {
                    Location::Host(name) => shown(&name, names + 20),
                    Location::Folder => "a folder on that host".to_owned(),
                    Location::Unknown => return Err(CannotCheck::CannotShow),
                };
                let root = hash_start(&plan.root_digest).ok_or(CannotCheck::CannotShow)?;
                let may = match plan.ceiling.len() {
                    0 => "its packages may hold nothing beyond the default".to_owned(),
                    1 => "its packages may hold 1 capability beyond the default".to_owned(),
                    more => format!("its packages may hold {more} capabilities beyond the default"),
                };
                format!(
                    "trust the plugin repository {} on {host}, served from {served}: its root \
                     starts {root}, and {may}",
                    shown(&plan.catalogue_id, names)
                )
            }
            Subject::PluginSetup(plan) => {
                let params = &plan.params;
                let effect = match params.prior {
                    kr_protocol::agent_programs::SetupPrior::NeverInstalled => "install and enable",
                    kr_protocol::agent_programs::SetupPrior::UntouchedSeed => {
                        "grant permissions to"
                    }
                };
                format!(
                    "{effect} {} {} on {host} with {} additional permissions",
                    shown(params.plugin_id.as_str(), names),
                    shown(&params.version, names),
                    params.grant.len()
                )
            }
            Subject::PluginInstall(plan) => {
                let package = hash_start(&plan.package_digest).ok_or(CannotCheck::CannotShow)?;
                // What the grant lets the package do that the host describes in its own words. A
                // grant that holds both says less of each, to stay inside the one line a dialog
                // shows.
                let held = |name: &str| plan.grant.contains(&name.to_owned());
                let among = |what: &str| match plan.grant.len() {
                    1 => format!("1 capability, {what}"),
                    more => format!("{more} capabilities, among them {what}"),
                };
                let granting = match (
                    plan.grant.len(),
                    held("native_bridge.install"),
                    held("command_integration.launch"),
                ) {
                    (0, ..) => "nothing beyond what the repository allows".to_owned(),
                    (1, false, false) => "1 capability".to_owned(),
                    (more, false, false) => format!("{more} capabilities"),
                    (_, true, false) => {
                        among("a native bridge that runs outside the plugin sandbox")
                    }
                    (_, false, true) => {
                        among("a command integration that changes how a command starts")
                    }
                    (_, true, true) => {
                        among("a native bridge outside the sandbox and a command integration")
                    }
                };
                format!(
                    "install {} {} from {} on {host}, granting {granting}; package starts \
                     {package}",
                    shown(plan.plugin_id.as_str(), names),
                    shown(&plan.version, names),
                    shown(&plan.catalogue_id, names)
                )
            }
            Subject::TransferControl(plan) => format!(
                "hand control of session {} on {host} from {} to {}, who may {} {}",
                session_label(plan.session_id),
                shown(plan.from_device_name.as_str(), names),
                shown(plan.to_device_name.as_str(), names),
                authority_in(form, &plan.actions, true).ok_or(CannotCheck::CannotShow)?,
                duration(&plan.expiry, now_ms)
            ),
            Subject::EnrolOrganisation(plan) => format!(
                "trust organisation key {} (from {}), now key {} (revision {}, from {}), to sign \
                 the access it grants on {host}",
                key_start(&plan.root.public_key),
                utc_minute(plan.root.not_before_ms.get()).ok_or(CannotCheck::CannotShow)?,
                key_start(&plan.anchor.public_key),
                plan.anchor.revision.get(),
                utc_minute(plan.anchor.not_before_ms.get()).ok_or(CannotCheck::CannotShow)?,
            ),
            Subject::SetExclusiveManagement(plan) => {
                let (organisations, possessive) = match plan.organisation_ids.len() {
                    1 => (
                        "its organisation".to_owned(),
                        "its organisation's".to_owned(),
                    ),
                    more => (
                        format!("its {more} organisations"),
                        format!("its {more} organisations'"),
                    ),
                };
                if plan.exclusive {
                    format!(
                        "make {host} answer to {organisations} for your own access too: every \
                         access to it then needs a current membership lease"
                    )
                } else {
                    format!(
                        "end {possessive} exclusive management of {host}: your own access \
                         then needs no lease"
                    )
                }
            }
            Subject::Described(described) => {
                let action = match described.action {
                    SensitiveAction::EnlargeGrant => "widen what devices may do",
                    SensitiveAction::TrustRepositoryRoot => "trust a plugin repository",
                    SensitiveAction::GrantExecutableCapability => {
                        "let a plugin use new capabilities"
                    }
                    SensitiveAction::IssueInvitation => "issue an invitation",
                    SensitiveAction::ConfirmDevice => "add a device",
                    SensitiveAction::ChangeHostAuthority => "change who manages the host",
                };
                let rights = if described.destination_rights.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", so that a device may {}",
                        // The sheet of a described request lists no rights beside the line, so the
                        // line lists them: a role's name stands for rights only where a sheet does.
                        authority_in(Rights::Listed, &described.destination_rights, false)
                            .ok_or(CannotCheck::CannotShow)?
                    )
                };
                format!(
                    "{action} on {host}{rights}. The host did not say which location or package; \
                     its digest starts {}",
                    digest_prefix(&described.action_digest)
                )
            }
        };
        // Every part of the line is fixed text, a checked value or a name `shown` cleaned, so a
        // character a dialog must not show here is a fault: no line is better than a wrong one.
        if !is_plain_text(&text) {
            return Err(CannotCheck::CannotShow);
        }
        if text.chars().count() <= MAX_REASON_CHARS {
            return Ok(text);
        }
    }
    Err(CannotCheck::CannotShow)
}

/// The sentence a device confirmation's reason ends with: the value, grouped, that the device being
/// added shows. An interface that shows the value in a place of its own leaves this sentence out
/// of the line it shows beside it.
#[must_use]
pub fn shows_value(grouped: &str) -> String {
    format!("It shows {grouped}.")
}

/// A platform's name as people know it.
const fn platform(platform: DevicePlatform) -> &'static str {
    match platform {
        DevicePlatform::Macos => "macOS",
        DevicePlatform::Windows => "Windows",
        DevicePlatform::Linux => "Linux",
        DevicePlatform::Ios => "iOS",
        DevicePlatform::Android => "Android",
    }
}

/// The longest address, name or identifier an enrolment or an installation shows whole.
pub const FIELD_CHARS: usize = 2048;

/// The longest statement an installation's confirmation carries, and so the longest shown whole.
pub use kr_protocol::confirmation::STATEMENT_CHARS;

/// True when `text` is one line a person reads as it is written: no control character, no
/// character that reorders or hides text, and no white space but the space.
///
/// What a host or a publisher wrote is shown as it is or not at all, never cleaned into words it
/// did not write.
#[must_use]
pub fn is_plain_text(text: &str) -> bool {
    !text
        .chars()
        .any(|character| character.is_control() || invisible(character))
        && !text
            .chars()
            .any(|character| character.is_whitespace() && character != ' ')
}

/// The identifier of a policy-signing key as an administrator reads it out, in lower-case
/// hexadecimal: a hash of the key that names it whole.
#[must_use]
pub fn policy_key_identifier(key: &kr_protocol::scalars::AuthorisationKey) -> String {
    kr_protocol::pairing::key_id(
        kr_protocol::pairing::KeyPurpose::Authorisation,
        key.as_bytes(),
    )
    .as_bytes()
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect()
}

/// The first 64 bits of a key's identifier, grouped, which is what a prompt with one line to say it
/// in shows. Every surface with room for it shows the whole identifier.
fn key_start(key: &kr_protocol::scalars::AuthorisationKey) -> String {
    group_verification_value(&policy_key_identifier(key)[..16])
}

/// A moment, given in UTC milliseconds, as the minute it falls in, or `None` for one that cannot
/// be written as a date.
#[must_use]
pub fn utc_minute(milliseconds: u64) -> Option<String> {
    let moment = jiff::Timestamp::from_millisecond(i64::try_from(milliseconds).ok()?).ok()?;
    Some(
        moment
            .to_zoned(jiff::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M UTC")
            .to_string(),
    )
}

/// A moment, given in UTC milliseconds, to the second, or `None` for one that cannot be written as
/// a date.
#[must_use]
pub fn utc_second(milliseconds: u64) -> Option<String> {
    let moment = jiff::Timestamp::from_millisecond(i64::try_from(milliseconds).ok()?).ok()?;
    Some(
        moment
            .to_zoned(jiff::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S UTC")
            .to_string(),
    )
}

/// True when every word an enrolment or an installation shows can be shown exactly as written:
/// each is one plain line within its bound. A request with a word that cannot be is not offered
/// to anybody to confirm, because what it shows would not be what its digest covers.
fn is_showable(subject: &Subject) -> bool {
    let line =
        |text: &str| !text.is_empty() && text.chars().count() <= FIELD_CHARS && is_plain_text(text);
    match subject {
        Subject::CatalogueAdd(plan) => {
            line(&plan.catalogue_id)
                && line(&plan.metadata_url)
                && line(&plan.targets_url)
                && line(&plan.root_digest)
                && plan.root_key_ids.iter().all(|key| line(key))
                && plan.ceiling.iter().all(|capability| line(capability))
        }
        Subject::PluginSetup(plan) => {
            let params = &plan.params;
            line(params.plugin_id.as_str())
                && line(&params.version)
                && line(&params.catalogue_id)
                && line(&params.package_digest)
                && line(&plan.publisher_id)
                && line(&plan.enrolment)
                && line(&plan.root_digest)
                && line(&plan.index_digest)
                && plan
                    .requested
                    .iter()
                    .chain(&plan.ceiling)
                    .chain(&params.grant)
                    .all(|name| line(name))
                && plan.grant_statement.as_ref().is_none_or(|text| {
                    !text.is_empty()
                        && text.chars().count() <= STATEMENT_CHARS
                        && is_plain_text(text)
                })
        }
        Subject::PluginInstall(plan) => {
            line(plan.plugin_id.as_str())
                && line(&plan.version)
                && line(&plan.catalogue_id)
                && line(&plan.package_digest)
                && plan.ceiling.iter().all(|capability| line(capability))
                && plan.grant.iter().all(|capability| line(capability))
                && plan.grant_statement.as_ref().is_none_or(|statement| {
                    !statement.is_empty()
                        && statement.chars().count() <= STATEMENT_CHARS
                        && is_plain_text(statement)
                })
        }
        _ => true,
    }
}

/// True for a character that reorders or hides text, which a dialog's line leaves out: the
/// characters every package's own text is held to, apart from the control characters, which a
/// line turns into spaces.
fn invisible(character: char) -> bool {
    kr_plugin_sdk::text::is_forbidden_text_char(character)
        && !character.is_control()
        && !character.is_whitespace()
}

/// A host's name as a dialog's line and a page both show it: cleaned as [`shown`] cleans every
/// name, and the unnamed host's where nothing is left to show.
#[must_use]
pub fn shown_host(name: &str, limit: usize) -> String {
    let name = shown(name, limit);
    if name.is_empty() {
        UNNAMED_HOST.to_owned()
    } else {
        name
    }
}

/// What a host without a name to show is called.
pub const UNNAMED_HOST: &str = "your host";

/// Display text as a dialog may show it: on one line, with the characters that reorder or hide
/// text left out, runs of space as one, and at most `limit` characters.
///
/// A control character becomes a space, and splitting on Unicode white space turns every other
/// break, the line and paragraph separators U+2028 and U+2029 among them, into single spaces.
/// What an interface shows of a name a host or a person chose goes through this too, so that it
/// reads as the dialog's line does.
#[must_use]
pub fn shown(text: &str, limit: usize) -> String {
    let spaced: String = text
        .chars()
        .filter(|character| !invisible(*character))
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let clean = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= limit {
        return clean;
    }
    let mut shortened: String = clean.chars().take(limit.saturating_sub(1)).collect();
    shortened.push('\u{2026}');
    shortened
}

/// One challenge the host holds open, as this device checked it.
#[derive(Clone)]
pub struct Listed {
    /// The challenge, exactly as a proof must answer it.
    pub request: OwnerConfirmationRequest,
    /// What it approves, or why it cannot be checked.
    pub subject: Result<Subject, CannotCheck>,
    /// True once a proof has answered it and it waits for its action.
    pub answered: bool,
    /// Whether the host's hello says it writes the placement reading under its own label, which
    /// decides whether a statement is told apart at that label
    /// ([`kr_protocol::confirmation::split_install_statement`]).
    pub host_states_placement_reading: bool,
}

/// How a review ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    /// The person completed the ceremony and the host has the proof.
    Confirmed,
    /// The person did not complete the ceremony, or the host refused the proof.
    NotConfirmed,
    /// The challenge expired first.
    Expired,
    /// The challenge could not be checked, so it was not offered to the ceremony.
    CannotCheck,
    /// This device has no ceremony, so it signs nothing.
    NoCeremony,
    /// The answer was sent, and the host has not said whether it took it: it did not reply in
    /// time, it said it could not tell or could not take it now, or the connection ended first.
    /// What the host lists next shows whether it did.
    Unknown,
}

/// One paired host's owner confirmations, answered by this device.
pub struct OwnerConfirmations {
    host: PairedHost,
    authorisation: AuthorisationKeyPair,
    channel: Arc<dyn OwnerChannel>,
    clock: Arc<dyn PairingClock + Send + Sync>,
}

impl std::fmt::Debug for OwnerConfirmations {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerConfirmations")
            .field("host", &self.host.host_device_id)
            .finish_non_exhaustive()
    }
}

impl OwnerConfirmations {
    /// The confirmations of `host`, answered with `authorisation` over `channel`.
    #[must_use]
    pub fn new(
        host: PairedHost,
        authorisation: AuthorisationKeyPair,
        channel: Arc<dyn OwnerChannel>,
        clock: Arc<dyn PairingClock + Send + Sync>,
    ) -> Self {
        Self {
            host,
            authorisation,
            channel,
            clock,
        }
    }

    /// The host these confirmations are for.
    #[must_use]
    pub const fn host(&self) -> &PairedHost {
        &self.host
    }

    /// Reads and checks the challenges the host holds open.
    ///
    /// # Errors
    ///
    /// Returns the channel's failure.
    pub async fn pending(&self) -> Result<Vec<Listed>, ClientError> {
        let listed = self.channel.pending().await?;
        let host_states_placement_reading = self.channel.host_states_placement_reading();
        Ok(listed
            .pending
            .iter()
            .map(|pending| Listed {
                request: pending.request.clone(),
                subject: check(pending, &self.host),
                answered: pending.answered,
                host_states_placement_reading,
            })
            .collect())
    }

    /// Runs the ceremony for one listed challenge and, when the person completes it in time, signs
    /// the challenge on `owner_device_presence` and sends the proof.
    pub async fn review(&self, listed: &Listed, ceremony: &dyn Ceremony) -> ReviewOutcome {
        self.review_while(listed, ceremony, || true).await
    }

    /// Checks the initiating visit before showing the prompt and again before signing.
    pub async fn review_while(
        &self,
        listed: &Listed,
        ceremony: &dyn Ceremony,
        current: impl Fn() -> bool + Send + Sync,
    ) -> ReviewOutcome {
        if !current() {
            return ReviewOutcome::CannotCheck;
        }
        let Ok(subject) = &listed.subject else {
            return ReviewOutcome::CannotCheck;
        };
        if listed.answered {
            if matches!(subject, Subject::PluginSetup(_)) {
                return ReviewOutcome::CannotCheck;
            }
            return ReviewOutcome::Confirmed;
        }
        let expires_at_ms = listed.request.expires_at_ms.get();
        let now = self.clock.wall_clock_ms();
        if now >= expires_at_ms {
            return ReviewOutcome::Expired;
        }
        if ceremony.kind() == CeremonyKind::None {
            return ReviewOutcome::NoCeremony;
        }
        let host_name = self.host.name.as_deref().unwrap_or(UNNAMED_HOST);
        let Ok(reason) = reason(subject, host_name, now) else {
            return ReviewOutcome::CannotCheck;
        };
        let within = Duration::from_millis(expires_at_ms - now);
        match ceremony.verify(&reason, within).await {
            CeremonyOutcome::Unavailable => return ReviewOutcome::NoCeremony,
            CeremonyOutcome::NotConfirmed => return ReviewOutcome::NotConfirmed,
            CeremonyOutcome::Confirmed => {}
        }
        // A ceremony answered after the challenge expired confirms nothing, whatever it says.
        if self.clock.wall_clock_ms() >= expires_at_ms {
            return ReviewOutcome::Expired;
        }
        if !current() {
            return ReviewOutcome::CannotCheck;
        }
        let Ok(proof) = kr_pairing::confirm::sign_confirmation(
            &self.authorisation,
            &listed.request,
            ConfirmationChannel::OwnerDevicePresence,
        ) else {
            return ReviewOutcome::NotConfirmed;
        };
        let params = OwnerConfirmationCompleteParams {
            proof,
            bootstrap_signer: Nullable::null(),
        };
        let wanted = || current() && self.clock.wall_clock_ms() < expires_at_ms;
        let sent =
            tokio::time::timeout(ANSWER_WITHIN, self.channel.complete(&params, &wanted)).await;
        match sent {
            Ok(Ok(Some(answer)))
                if answer.confirmation_id == listed.request.confirmation_id
                    && answer.channel == ConfirmationChannel::OwnerDevicePresence
                    && answer.answered_at_ms.get() < expires_at_ms =>
            {
                ReviewOutcome::Confirmed
            }
            Ok(Ok(_)) => ReviewOutcome::Unknown,
            Ok(Err(ClientError::Withheld)) => ReviewOutcome::CannotCheck,
            // The host's definite refusal: it did not take the answer. A host that says it does
            // not know what came of the answer has refused nothing, and one that says it cannot
            // take it now has not decided: the answer may yet be taken.
            Ok(Err(ClientError::Host(error) | ClientError::Refused { error, .. }))
                if crate::error::is_definite(error.code) =>
            {
                if error.code == ErrorCode::OwnerConfirmationRequired
                    && self.clock.wall_clock_ms() >= expires_at_ms
                {
                    ReviewOutcome::Expired
                } else {
                    ReviewOutcome::NotConfirmed
                }
            }
            // No reply, one that does not know, a transient refusal, or none from the host: it may
            // have taken the answer all the same.
            // The pending list carries no signed presence result. Setup cannot
            // infer one from a flag, even when every displayed field matches.
            Ok(Err(_)) | Err(_) if matches!(subject, Subject::PluginSetup(_)) => {
                ReviewOutcome::Unknown
            }
            Ok(Err(_)) | Err(_) => self.settled(listed).await,
        }
    }

    /// Whether the host took an answer it gave no reply to, from what it lists now: a challenge it
    /// lists as answered was taken, and anything else leaves the outcome unknown.
    async fn settled(&self, shown: &Listed) -> ReviewOutcome {
        match tokio::time::timeout(ANSWER_WITHIN, self.pending()).await {
            Ok(Ok(listed))
                if listed.iter().any(|pending| {
                    pending.answered
                        && pending.request == shown.request
                        && pending.subject == shown.subject
                        && pending.host_states_placement_reading
                            == shown.host_states_placement_reading
                }) =>
            {
                ReviewOutcome::Confirmed
            }
            _ => ReviewOutcome::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use kr_crypto::keys::DeviceKeys;
    use kr_protocol::error::ProtocolError;
    use kr_protocol::grant::{EnvironmentSelector, HistoryScope, SessionSelector};
    use kr_protocol::ids::{ConfirmationId, DeviceId, DeviceKeyRevision, GrantId, InvitationId};
    use kr_protocol::invitation::PairCandidateView;
    use kr_protocol::pairing::{DeviceName, NetworkConfig};
    use kr_protocol::scalars::{CanonicalSet, Digest256, Nonce256, TimestampMs, Uuid};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const NOW: u64 = 1_764_000_000_000;

    fn grant(rights: &[ActionRight], expiry: GrantExpiry) -> ProposedGrant {
        ProposedGrant {
            parent_grant_id: Nullable::null(),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: rights.iter().copied().collect::<CanonicalSet<_>>(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: true,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry,
            organisation: Nullable::null(),
        }
    }

    fn an_hour() -> GrantExpiry {
        GrantExpiry::At {
            expires_at_ms: TimestampMs::new(NOW + 60 * 60_000),
        }
    }

    fn candidate(name: &str) -> PairCandidateView {
        PairCandidateView {
            device_name: DeviceName::new(name).expect("a name"),
            platform: DevicePlatform::Android,
            keys: DeviceKeys::generate().expect("keys").public_keys(),
            verification_value: "f3c146fd".to_owned(),
        }
    }

    /// KR-REQ-10.06: every kind of action a grant allows is named, for how long, and a grant that
    /// lets a device type in terminals is never shown as one that lets it view sessions.
    #[test]
    fn a_reason_names_all_the_authority_it_would_confirm() {
        let broad = Subject::ConfirmDevice {
            candidate: candidate("Pixel 8"),
            proposed_grant: grant(
                &[ActionRight::SessionView, ActionRight::TerminalInput],
                an_hour(),
            ),
        };
        let line = reason(&broad, "studio", NOW).expect("a line");
        assert_eq!(
            line,
            "confirm adding Pixel 8 (Android) to studio, which may type in terminals and view \
             sessions for 60 minutes. It shows f3c1 46fd."
        );

        let owner = Subject::IssueInvitation {
            mode: InviteModeKind::Code,
            origin: Some(RendezvousOrigin::new("https://reach.kala.to").expect("an origin")),
            grant_kind: InviteGrantKind::PersonalOwner,
            proposed_grant: grant(&[ActionRight::HostManage], GrantExpiry::Never),
        };
        assert_eq!(
            reason(&owner, "studio", NOW).expect("a line"),
            "issue an invitation from studio: a code at reach.kala.to, for a device that may \
             manage the host as an owner until it is revoked"
        );

        let described = Subject::Described(DescribedAction {
            action: SensitiveAction::EnlargeGrant,
            action_digest: Digest256::from_bytes([0xf3; 32]),
            destination_keys: Nullable::null(),
            destination_rights: [ActionRight::FilesApplyDiff].into_iter().collect(),
        });
        assert_eq!(
            reason(&described, "studio", NOW).expect("a line"),
            "widen what devices may do on studio, so that a device may change files. The host did \
             not say which location or package; its digest starts f3f3 f3f3"
        );
    }

    /// The rights a role carries by default.
    fn rights_of(role: SessionRole) -> Vec<ActionRight> {
        role.default_actions().to_vec()
    }

    /// KR-REQ-18.15, KR-REQ-10.06: where the kinds of action a grant allows do not fit in one line,
    /// a set of rights that is exactly a role's default set is said by the role, and a role's name
    /// stands for every right the role holds. A hand-over of a controller's or an owner's session
    /// has a line to confirm; before, its list was longer than a dialog's line and it had none.
    #[test]
    fn a_role_stands_for_its_rights_where_the_list_does_not_fit() {
        let line_for = |role: SessionRole| {
            let mut plan = transfer_plan();
            plan.actions = rights_of(role).into_iter().collect();
            reason(&Subject::TransferControl(Box::new(plan)), "studio", NOW)
        };
        for (role, said) in [
            (SessionRole::Controller, "act as the session's controller"),
            (SessionRole::Owner, "act as the session's owner"),
        ] {
            let line = line_for(role).unwrap_or_else(|failure| panic!("{role}: {failure:?}"));
            assert!(line.contains(said), "{role}: {line}");
            assert!(line.contains("for 60 minutes"), "{role}: {line}");
            assert!(line.chars().count() <= MAX_REASON_CHARS, "{role}: {line}");
        }
        // Where the list fits, it is the list: the role is not said in its place.
        for role in [SessionRole::Viewer, SessionRole::Reviewer] {
            let line = line_for(role).expect("a line");
            assert!(line.contains("view sessions"), "{role}: {line}");
            assert!(!line.contains("act as"), "{role}: {line}");
        }
    }

    /// KR-REQ-10.06: a role's name stands for exactly its rights and no other set. A set that is
    /// one right fewer or one right more than an owner's has no role to be said by, so it is listed
    /// as before and, where the list does not fit, there is no line.
    #[test]
    fn a_set_one_right_off_a_roles_is_listed_and_where_that_does_not_fit_has_no_line() {
        let owner = rights_of(SessionRole::Owner);
        let mut one_fewer = owner.clone();
        one_fewer.retain(|right| *right != ActionRight::SessionClose);
        let mut one_more = owner;
        one_more.push(ActionRight::FilesUpload);
        for (what, rights) in [("one right fewer", one_fewer), ("one right more", one_more)] {
            let mut plan = transfer_plan();
            plan.actions = rights.into_iter().collect();
            assert_eq!(
                reason(&Subject::TransferControl(Box::new(plan)), "studio", NOW),
                Err(CannotCheck::CannotShow),
                "{what}"
            );
        }
    }

    /// A request the host only describes has no facts beside its line on the sheet, so its rights are
    /// listed in the line, and a set that is exactly a role's and does not fit has no line.
    #[test]
    fn a_described_request_is_never_said_by_a_role() {
        let described = Subject::Described(DescribedAction {
            action: SensitiveAction::EnlargeGrant,
            action_digest: Digest256::from_bytes([0xf3; 32]),
            destination_keys: Nullable::null(),
            destination_rights: rights_of(SessionRole::Owner).into_iter().collect(),
        });
        assert_eq!(
            reason(&described, "studio", NOW),
            Err(CannotCheck::CannotShow)
        );
    }

    /// KR-REQ-10.06: the rule is the line's, not the hand-over's: an invitation and a device
    /// confirmation whose rights are exactly a role's say the role where their list does not fit,
    /// and keep the rest of the line as it was.
    #[test]
    fn an_invitation_and_a_device_confirmation_say_a_role_their_rights_are_exactly() {
        let rights = rights_of(SessionRole::Owner);
        let invitation = Subject::IssueInvitation {
            mode: InviteModeKind::Direct,
            origin: None,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant(&rights, an_hour()),
        };
        assert_eq!(
            reason(&invitation, "studio", NOW).expect("a line"),
            "issue an invitation from studio: a QR code on this network, for a device that may \
             act as a session owner for 60 minutes"
        );
        let device = Subject::ConfirmDevice {
            candidate: candidate("Pixel 8"),
            proposed_grant: grant(&rights, an_hour()),
        };
        assert_eq!(
            reason(&device, "studio", NOW).expect("a line"),
            "confirm adding Pixel 8 (Android) to studio, which may act as a session owner for 60 \
             minutes. It shows f3c1 46fd."
        );
        // Not a role's: the list is said where it fits, as before.
        let broad = Subject::ConfirmDevice {
            candidate: candidate("Pixel 8"),
            proposed_grant: grant(
                &[ActionRight::SessionView, ActionRight::TerminalInput],
                an_hour(),
            ),
        };
        assert!(
            !reason(&broad, "studio", NOW)
                .expect("a line")
                .contains("act as"),
            "a grant that is no role's is never said by one"
        );
    }

    /// Every right but the owner's belongs to exactly one kind, so no right can be left out of a
    /// prompt for want of words, or be described twice.
    #[test]
    fn every_right_has_words() {
        for right in ActionRight::ALL {
            let kinds = KINDS
                .iter()
                .filter(|(_, kind)| kind.contains(right))
                .count();
            let expected = usize::from(*right != ActionRight::HostManage);
            assert_eq!(kinds, expected, "{right}");
            let rights = [*right].into_iter().collect::<CanonicalSet<_>>();
            assert!(authority(&rights).is_some(), "{right}");
        }
    }

    /// The owner is told that a guest pairing reaches only the sessions shared with it, on the
    /// prompt that asks for the confirmation and on the words every other surface shows, and a
    /// pairing over every session says what its rights allow as it always did.
    #[test]
    fn a_pairing_over_no_session_says_so() {
        let guest = ProposedGrant {
            session_selector: SessionSelector::None,
            ..grant(&[], an_hour())
        };
        let subject = Subject::IssueInvitation {
            mode: InviteModeKind::Direct,
            origin: None,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: guest.clone(),
        };
        let line = reason(&subject, "studio", NOW).expect("a line");
        assert!(
            line.contains("may reach only the sessions shared with it for"),
            "{line}"
        );
        assert_eq!(
            describe_rights(&guest.actions, &guest.session_selector),
            "reach only the sessions shared with it"
        );
        let wide = grant(&[ActionRight::SessionView], an_hour());
        assert_eq!(
            describe_rights(&wide.actions, &wide.session_selector),
            "view sessions"
        );
        assert_eq!(
            describe_rights(&CanonicalSet::new(), &SessionSelector::Any),
            "do nothing"
        );
    }

    /// KR-REQ-10.06: a right on its own is named for everything it allows, never for less.
    #[test]
    fn each_right_is_named_for_what_it_allows() {
        for (right, words) in [
            (ActionRight::FilesRead, "read files"),
            (ActionRight::FilesApplyDiff, "change files"),
            (
                ActionRight::AutomationManage,
                "install, enable, pause and run automations",
            ),
            (ActionRight::TerminalPalette, "change terminal colours"),
            (ActionRight::TerminalGeometry, "resize terminals"),
            (ActionRight::SessionShare, "share sessions with others"),
            (
                ActionRight::AgentApprovalRespond,
                "answer agents' approval requests and questions",
            ),
            (ActionRight::HostManage, "manage the host as an owner"),
        ] {
            let rights = [right].into_iter().collect::<CanonicalSet<_>>();
            assert_eq!(authority(&rights).as_deref(), Some(words), "{right}");
        }
    }

    /// KR-REQ-10.06: a grant's duration is rounded up in every unit, so the prompt never says it
    /// ends sooner than it does.
    #[test]
    fn a_duration_is_never_shorter_than_the_grant() {
        const MINUTE: u64 = 60_000;
        const HOUR: u64 = 60 * MINUTE;
        for (left, words) in [
            (1, "for 1 minute"),
            (61 * MINUTE, "for 61 minutes"),
            (119 * MINUTE + 30_000, "for 2 hours"),
            (24 * HOUR, "for 24 hours"),
            (47 * HOUR + 30 * MINUTE, "for 2 days"),
            (71 * HOUR, "for 3 days"),
        ] {
            let expiry = GrantExpiry::At {
                expires_at_ms: TimestampMs::new(NOW + left),
            };
            assert_eq!(duration(&expiry, NOW), words, "{left} ms");
        }
        assert_eq!(duration(&GrantExpiry::Never, NOW), "until it is revoked");
    }

    /// KR-REQ-10.06: a dialog's line is one line whatever a candidate or a host calls itself: no
    /// control character, line or paragraph separator or reordering character survives, and the
    /// names are shortened before any authority is left out. A device name already refuses control
    /// characters; a host's name is whatever its owner typed.
    #[test]
    fn a_reason_is_one_line_whatever_the_names() {
        let subject = Subject::ConfirmDevice {
            candidate: candidate("Pixel\u{2028}8\u{2029}Pro\u{202E}\u{2066}droid\u{FEFF}"),
            proposed_grant: grant(&[ActionRight::SessionView], an_hour()),
        };
        let line = reason(&subject, "stu\u{2028}di\no\r\u{1b}", NOW).expect("a line");
        for hidden_character in [
            '\n', '\r', '\u{1b}', '\u{2028}', '\u{2029}', '\u{202E}', '\u{2066}', '\u{FEFF}',
        ] {
            assert!(!line.contains(hidden_character), "{line:?}");
        }
        assert!(
            line.starts_with("confirm adding Pixel 8 Prodroid (Android) to stu di o,"),
            "{line}"
        );

        let long = Subject::ConfirmDevice {
            candidate: candidate(&"a".repeat(120)),
            proposed_grant: grant(
                &[ActionRight::SessionView, ActionRight::TerminalInput],
                an_hour(),
            ),
        };
        let line = reason(&long, &"h".repeat(120), NOW).expect("a line");
        assert!(line.chars().count() <= MAX_REASON_CHARS, "{line}");
        assert!(
            line.contains("type in terminals and view sessions"),
            "{line}"
        );
    }

    /// KR-REQ-10.06: a host whose name has nothing left to show once the characters that hide or
    /// reorder text are gone is the unnamed host, in the dialog's line as on a page, and the line
    /// never says "on ," for it.
    #[test]
    fn a_host_name_with_nothing_left_to_show_is_the_unnamed_host() {
        let trust = Subject::CatalogueAdd(trust_plan());
        for name in ["", "\u{202E}\u{200B}\n", "   "] {
            let line = reason(&trust, name, NOW).expect("a line");
            assert!(
                line.contains(" on your host, served from "),
                "{name:?}: {line}"
            );
            assert_eq!(shown_host(name, 40), "your host", "{name:?}");
        }
        let device = Subject::ConfirmDevice {
            candidate: candidate("Pixel 8"),
            proposed_grant: grant(&[ActionRight::SessionView], an_hour()),
        };
        let line = reason(&device, "\u{202E}", NOW).expect("a line");
        assert!(line.contains(" to your host, which may"), "{line}");
        assert_eq!(shown_host("studio", 40), "studio");
    }

    /// The host a device is paired with.
    fn paired_host() -> PairedHost {
        let host_keys = DeviceKeys::generate().expect("keys").public_keys();
        PairedHost {
            host_device_id: DeviceId::new(Uuid::from_bytes([1; 16])),
            host_key_revision: DeviceKeyRevision::new(1),
            host_endpoint_id: host_keys.transport,
            host_keys,
            network_config: NetworkConfig::empty(),
            device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
            grant_id: GrantId::new(Uuid::from_bytes([3; 16])),
            proposed_grant: grant(&[ActionRight::HostManage], GrantExpiry::Never),
            name: Some("studio".to_owned()),
            paired_at_ms: NOW,
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        }
    }

    /// The challenge a host issues for an action with `digest`: no destination, no rights.
    fn challenge_for(
        host: &PairedHost,
        action: SensitiveAction,
        digest: Digest256,
    ) -> OwnerConfirmationRequest {
        OwnerConfirmationRequest {
            confirmation_id: ConfirmationId::new(Uuid::from_bytes([4; 16])),
            action,
            action_digest: digest,
            destination_keys: Nullable::null(),
            destination_rights: CanonicalSet::new(),
            host_device_id: host.host_device_id,
            host_endpoint_id: host.host_endpoint_id,
            nonce: Nonce256::from_bytes([6; 32]),
            expires_at_ms: TimestampMs::new(NOW + 60_000),
        }
    }

    fn environment() -> kr_protocol::ids::EnvironmentId {
        kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([8; 16]))
    }

    /// The enrolment a host describes: a community repository, its root and what it may do.
    fn trust_plan() -> CatalogueTrustPlan {
        use kr_protocol::catalogue::{CatalogueAddParams, CatalogueBudgets, CatalogueKind};
        use kr_protocol::scalars::U64;
        let params = CatalogueAddParams {
            environment_id: environment(),
            catalogue_id: "community".to_owned(),
            kind: CatalogueKind::Community,
            metadata_url: "https://repo.example/metadata/".to_owned(),
            targets_url: "https://repo.example/targets/".to_owned(),
            root: "cm9vdA==".to_owned(),
            budgets: CatalogueBudgets {
                metadata_bytes: U64::new(67_108_864),
                metadata_entries: U64::new(100_000),
                retained_generations: U64::new(2),
                retained_metadata_bytes: U64::new(268_435_456),
                payload_cache_bytes: U64::new(2_147_483_648),
                full_offline_mirror: false,
            },
            ceiling: vec!["terminal.stream".to_owned()],
            owner_confirmation: Nullable::null(),
        };
        CatalogueTrustPlan::of_request(
            &params,
            "1a2b3c4d".repeat(8),
            ["key-one".to_owned(), "key-two".to_owned()]
                .into_iter()
                .collect(),
        )
    }

    /// The installation a host describes: a release with a native bridge and what it grants.
    fn install_plan() -> PluginInstallPlan {
        PluginInstallPlan {
            environment_id: environment(),
            catalogue_id: "community".to_owned(),
            ceiling: ["metadata.match".to_owned()].into_iter().collect(),
            plugin_id: kr_protocol::ids::PluginId::new("kalareach/claude-code")
                .expect("a plugin identifier"),
            version: "0.3.0".to_owned(),
            package_digest: "e5f60718".repeat(8),
            grant: [
                "approval.respond".to_owned(),
                "native_bridge.install".to_owned(),
            ]
            .into_iter()
            .collect(),
            grant_statement: Some(
                "Adds one registration file in Claude Code's directory.".to_owned(),
            ),
        }
    }

    fn pending_for(
        host: &PairedHost,
        action: SensitiveAction,
        digest: Digest256,
        display: ConfirmationDisplay,
    ) -> PendingConfirmation {
        PendingConfirmation {
            request: challenge_for(host, action, digest),
            display,
            answered: false,
        }
    }

    /// KR-REQ-11.42, KR-REQ-10.05: an owner device shows what a host describes of an enrolment or
    /// an installation, builds the plan again from it, and takes the challenge only when the
    /// digest it recomputes is the one the host issued: what the person is shown is what the
    /// confirmation covers.
    #[test]
    fn what_a_host_describes_of_an_enrolment_and_an_installation_is_checked_against_its_digest() {
        let host = paired_host();
        let trust = trust_plan();
        let pending = pending_for(
            &host,
            SensitiveAction::TrustRepositoryRoot,
            trust.action_digest().expect("a digest"),
            trust.display(),
        );
        assert_eq!(
            check(&pending, &host),
            Ok(Subject::CatalogueAdd(trust.clone())),
            "an enrolment the host describes"
        );

        let install = install_plan();
        let pending = pending_for(
            &host,
            SensitiveAction::GrantExecutableCapability,
            install.action_digest().expect("a digest"),
            install.display(),
        );
        assert_eq!(
            check(&pending, &host),
            Ok(Subject::PluginInstall(install)),
            "an installation the host describes"
        );
    }

    /// One key of an organisation's chain, as a host describes it.
    fn policy_key(
        seed: u8,
        revision: u64,
        not_before_ms: u64,
    ) -> kr_protocol::confirmation::PolicyKeyShown {
        kr_protocol::confirmation::PolicyKeyShown {
            revision: kr_protocol::ids::PolicyKeyRevision::new(revision),
            public_key: kr_protocol::scalars::AuthorisationKey::from_bytes([seed; 32]),
            not_before_ms: TimestampMs::new(not_before_ms),
        }
    }

    /// The enrolment a host describes: an organisation, its first key and the key signing now.
    fn enrol_plan() -> OrganisationEnrolPlan {
        OrganisationEnrolPlan {
            organisation_id: kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([0x21; 16])),
            root: policy_key(0x31, 1, NOW - 2 * 86_400_000),
            anchor: policy_key(0x32, 2, NOW - 3_600_000),
        }
    }

    /// KR-REQ-17.53, KR-REQ-10.05: an owner device takes an organisation's enrolment and a change
    /// of exclusive management only when the digest it builds again from what it is shown is the
    /// one the host issued. A display that differs in any member, activation times included, is
    /// refused, and the control is the display the digest covers.
    #[test]
    fn what_a_host_describes_of_an_organisation_is_checked_against_its_digest() {
        let host = paired_host();
        let plan = enrol_plan();
        let confirmed = plan.action_digest().expect("a digest");
        let pending = pending_for(
            &host,
            SensitiveAction::ChangeHostAuthority,
            confirmed,
            plan.display(),
        );
        assert_eq!(
            check(&pending, &host),
            Ok(Subject::EnrolOrganisation(plan)),
            "an enrolment the digest covers"
        );
        let edits: Edits<OrganisationEnrolPlan> = vec![
            (
                "the organisation",
                Box::new(|plan| {
                    plan.organisation_id =
                        kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([0x22; 16]));
                }),
            ),
            (
                "the first key",
                Box::new(|plan| plan.root = policy_key(0x41, 1, NOW - 2 * 86_400_000)),
            ),
            (
                "when the first key took over",
                Box::new(|plan| plan.root.not_before_ms = TimestampMs::new(NOW - 86_400_000)),
            ),
            (
                "the key signing now",
                Box::new(|plan| plan.anchor = policy_key(0x42, 2, NOW - 3_600_000)),
            ),
            (
                "when the key signing now took over",
                Box::new(|plan| plan.anchor.not_before_ms = TimestampMs::new(NOW - 60_000)),
            ),
            (
                "the revision of the key signing now",
                Box::new(|plan| {
                    plan.anchor.revision = kr_protocol::ids::PolicyKeyRevision::new(3);
                }),
            ),
        ];
        for (name, edit) in edits {
            let mut altered = plan;
            edit(&mut altered);
            let pending = pending_for(
                &host,
                SensitiveAction::ChangeHostAuthority,
                confirmed,
                altered.display(),
            );
            assert_eq!(
                check(&pending, &host),
                Err(CannotCheck::DigestMismatch),
                "{name}"
            );
        }

        let exclusive = ExclusiveManagementPlan {
            exclusive: true,
            organisation_ids: [kr_protocol::ids::OrganisationId::new(Uuid::from_bytes(
                [0x21; 16],
            ))]
            .into_iter()
            .collect(),
        };
        let confirmed = exclusive.action_digest().expect("a digest");
        let pending = pending_for(
            &host,
            SensitiveAction::ChangeHostAuthority,
            confirmed,
            exclusive.display(),
        );
        assert_eq!(
            check(&pending, &host),
            Ok(Subject::SetExclusiveManagement(exclusive.clone())),
            "a change of exclusive management the digest covers"
        );
        for (name, altered) in [
            (
                "the new state",
                ExclusiveManagementPlan {
                    exclusive: false,
                    ..exclusive.clone()
                },
            ),
            (
                "the organisations",
                ExclusiveManagementPlan {
                    organisation_ids: CanonicalSet::new(),
                    ..exclusive.clone()
                },
            ),
        ] {
            let pending = pending_for(
                &host,
                SensitiveAction::ChangeHostAuthority,
                confirmed,
                altered.display(),
            );
            assert_eq!(
                check(&pending, &host),
                Err(CannotCheck::DigestMismatch),
                "{name}"
            );
        }
        // Another action is not a change of this kind.
        let pending = pending_for(
            &host,
            SensitiveAction::EnlargeGrant,
            plan.action_digest().expect("a digest"),
            plan.display(),
        );
        assert_eq!(check(&pending, &host), Err(CannotCheck::ActionMismatch));
    }

    /// KR-REQ-17.53: the line a platform's dialog shows for an enrolment names both keys by the
    /// start of their identifiers and when each took over, and reads as one line: two plans that
    /// differ only in a key's activation time are two different lines.
    #[test]
    fn the_line_for_an_enrolment_names_both_keys_and_when_they_took_over() {
        let plan = enrol_plan();
        let line = reason(&Subject::EnrolOrganisation(plan), "studio", NOW).expect("a line");
        assert!(line.chars().count() <= MAX_REASON_CHARS, "{line}");
        assert!(!line.contains("  "), "no run of spaces: {line:?}");
        assert!(line.ends_with(" on studio"), "{line}");
        for key in [&plan.root, &plan.anchor] {
            assert!(line.contains(&key_start(&key.public_key)), "{line}");
            assert_eq!(
                key_start(&key.public_key).replace(' ', ""),
                policy_key_identifier(&key.public_key)[..16],
                "64 bits of the identifier"
            );
        }
        let anchor_minute = utc_minute(plan.anchor.not_before_ms.get()).expect("a date");
        let root_minute = utc_minute(plan.root.not_before_ms.get()).expect("a date");
        assert!(
            line.contains(&root_minute) && line.contains(&anchor_minute),
            "{line}"
        );
        assert!(line.contains("revision 2"), "{line}");

        let mut later = plan;
        later.anchor.not_before_ms = TimestampMs::new(plan.anchor.not_before_ms.get() + 120_000);
        let other = reason(&Subject::EnrolOrganisation(later), "studio", NOW).expect("a line");
        assert_ne!(line, other, "activation times are in the line");

        // A host name is shortened before anything of the keys is left out, and the line stays one
        // line even for a long name.
        let long = reason(
            &Subject::EnrolOrganisation(plan),
            &"a very long name for a studio host ".repeat(4),
            NOW,
        )
        .expect("a line");
        assert!(long.chars().count() <= MAX_REASON_CHARS, "{long}");
        assert!(long.contains(&key_start(&plan.anchor.public_key)), "{long}");
    }

    /// KR-REQ-17.54: the line for a change of exclusive management says whether it makes the
    /// host answer to its organisations for the person's own access or ends that.
    #[test]
    fn the_line_for_exclusive_management_says_which_way_it_changes_the_host() {
        let organisations = |count: u8| -> CanonicalSet<kr_protocol::ids::OrganisationId> {
            (1..=count)
                .map(|n| kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([n; 16])))
                .collect()
        };
        for (exclusive, count, words) in [
            (
                true,
                1,
                "make studio answer to its organisation for your own access too",
            ),
            (
                true,
                2,
                "make studio answer to its 2 organisations for your own access too",
            ),
            (
                false,
                1,
                "end its organisation's exclusive management of studio",
            ),
            (
                false,
                3,
                "end its 3 organisations' exclusive management of studio",
            ),
        ] {
            let plan = ExclusiveManagementPlan {
                exclusive,
                organisation_ids: organisations(count),
            };
            let line =
                reason(&Subject::SetExclusiveManagement(plan), "studio", NOW).expect("a line");
            assert!(line.starts_with(words), "{line}");
            assert!(line.chars().count() <= MAX_REASON_CHARS, "{line}");
        }
    }

    /// KR-REQ-17.53: an invitation or a device whose grant answers to an organisation's lease says
    /// so, with the organisation and the enrolment of the host it names, where the line has room
    /// for it; a personal grant says nothing of it. The clause only narrows the access the line
    /// states, so it never makes a grant that could be shown without it unshowable: at every role's
    /// ceiling and for a long host name, a grant whose line fits as a personal grant has a line
    /// that fits as a member's, and a line that fits is within the budget.
    #[test]
    fn a_prompt_for_a_grant_that_requires_an_organisation_names_it_where_it_fits() {
        use kr_protocol::account::TeamRole;

        let organisation = kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([0x21; 16]));
        let requirement = kr_protocol::grant::OrganisationRequirement {
            organisation_id: organisation,
            policy_revision: kr_protocol::ids::AuthorityRevision::new(7),
        };
        let invitation = |proposed_grant: ProposedGrant| Subject::IssueInvitation {
            mode: InviteModeKind::Direct,
            origin: None,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant,
        };
        let device = |proposed_grant: ProposedGrant| Subject::ConfirmDevice {
            candidate: candidate("Pixel 8"),
            proposed_grant,
        };
        let mut said = 0;
        for role in [
            TeamRole::Viewer,
            TeamRole::Reviewer,
            TeamRole::Controller,
            TeamRole::Owner,
        ] {
            let mut personal = grant(&[], an_hour());
            personal.actions = role.maximum_grants();
            let mut member = personal.clone();
            member.organisation = Nullable::some(requirement);
            for host in ["studio", "a-host-with-a-sixteen-character-name"] {
                for (name, make) in [
                    (
                        "an invitation",
                        &invitation as &dyn Fn(ProposedGrant) -> Subject,
                    ),
                    ("a device", &device as &dyn Fn(ProposedGrant) -> Subject),
                ] {
                    let which = format!("{role} {name} on {host}");
                    let personal_line = reason(&make(personal.clone()), host, NOW);
                    let member_line = reason(&make(member.clone()), host, NOW);
                    match (personal_line, member_line) {
                        (Ok(personal_line), Ok(member_line)) => {
                            assert!(
                                member_line.chars().count() <= MAX_REASON_CHARS,
                                "{which}: {member_line}"
                            );
                            assert!(
                                !personal_line.contains("organisation"),
                                "{which}: {personal_line}"
                            );
                            if member_line.contains("organisation") {
                                said += 1;
                            }
                        }
                        (Err(_), Err(_)) => {}
                        (personal_line, member_line) => panic!(
                            "{which}: the clause changed whether the line can be shown: \
                             {personal_line:?} against {member_line:?}"
                        ),
                    }
                }
            }
        }
        assert!(said > 0, "some member's line carries the clause");

        // The control: with room, the line says which organisation and which enrolment of this host.
        let mut viewer = grant(&[ActionRight::SessionView], an_hour());
        viewer.organisation = Nullable::some(requirement);
        for line in [
            reason(&invitation(viewer.clone()), "studio", NOW).expect("a line"),
            reason(&device(viewer), "studio", NOW).expect("a line"),
        ] {
            assert!(
                line.contains(", only for members of organisation 2121 2121 (enrolment 7)"),
                "{line}"
            );
        }

        // Each form is the fullest that fits. On "studio" for an hour, a viewer ceiling's invitation
        // has room for the short clause, its device line for the organisation, and a reviewer
        // ceiling's invitation for none.
        for (role, make, clause) in [
            (
                TeamRole::Viewer,
                &invitation as &dyn Fn(ProposedGrant) -> Subject,
                Some(", only for organisation members"),
            ),
            (
                TeamRole::Viewer,
                &device as &dyn Fn(ProposedGrant) -> Subject,
                Some(", only for members of organisation 2121 2121."),
            ),
            (
                TeamRole::Reviewer,
                &invitation as &dyn Fn(ProposedGrant) -> Subject,
                None,
            ),
        ] {
            let mut member = grant(&[], an_hour());
            member.actions = role.maximum_grants();
            member.organisation = Nullable::some(requirement);
            let line = reason(&make(member), "studio", NOW).expect("a line");
            match clause {
                Some(clause) => assert!(line.contains(clause), "{role}: {line}"),
                None => assert!(!line.contains("organisation"), "{role}: {line}"),
            }
        }
    }

    /// A change to one member of a plan, named for what it changes.
    type Edits<P> = Vec<(&'static str, Box<dyn Fn(&mut P)>)>;

    /// KR-REQ-11.42, KR-REQ-10.05: a challenge whose digest covers something other than what the
    /// display shows is refused, whichever member of the display differs. The control is the
    /// display the digest covers.
    #[test]
    fn a_display_that_differs_from_its_digest_in_any_member_is_refused() {
        let host = paired_host();
        let trust = trust_plan();
        let confirmed = trust.action_digest().expect("a digest");
        let edits: Edits<CatalogueTrustPlan> = vec![
            (
                "the environment",
                Box::new(|plan| {
                    plan.environment_id =
                        kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([9; 16]))
                }),
            ),
            (
                "the name",
                Box::new(|plan| "elsewhere".clone_into(&mut plan.catalogue_id)),
            ),
            (
                "the kind",
                Box::new(|plan| plan.kind = kr_protocol::catalogue::CatalogueKind::Official),
            ),
            (
                "the metadata location",
                Box::new(|plan| {
                    "https://other.example/metadata/".clone_into(&mut plan.metadata_url)
                }),
            ),
            (
                "the targets location",
                Box::new(|plan| "https://other.example/targets/".clone_into(&mut plan.targets_url)),
            ),
            (
                "the root",
                Box::new(|plan| plan.root_digest = "ffff0000".repeat(8)),
            ),
            (
                "the root's keys",
                Box::new(|plan| {
                    plan.root_key_ids.insert("key-three".to_owned());
                }),
            ),
            (
                "the metadata budget",
                Box::new(|plan| plan.budgets.metadata_bytes = kr_protocol::scalars::U64::new(1)),
            ),
            (
                "the entry budget",
                Box::new(|plan| plan.budgets.metadata_entries = kr_protocol::scalars::U64::new(1)),
            ),
            (
                "the generations kept",
                Box::new(|plan| {
                    plan.budgets.retained_generations = kr_protocol::scalars::U64::new(9)
                }),
            ),
            (
                "the metadata kept",
                Box::new(|plan| {
                    plan.budgets.retained_metadata_bytes = kr_protocol::scalars::U64::new(1)
                }),
            ),
            (
                "the package cache",
                Box::new(|plan| {
                    plan.budgets.payload_cache_bytes = kr_protocol::scalars::U64::new(1)
                }),
            ),
            (
                "the offline mirror",
                Box::new(|plan| plan.budgets.full_offline_mirror = true),
            ),
            (
                "the ceiling",
                Box::new(|plan| {
                    plan.ceiling.insert("native_bridge.install".to_owned());
                }),
            ),
        ];
        for (name, edit) in &edits {
            let mut shown = trust.clone();
            edit(&mut shown);
            assert_ne!(shown, trust, "{name}: the edit changes the plan");
            let pending = pending_for(
                &host,
                SensitiveAction::TrustRepositoryRoot,
                confirmed,
                shown.display(),
            );
            assert_eq!(
                check(&pending, &host),
                Err(CannotCheck::DigestMismatch),
                "{name}"
            );
        }

        let install = install_plan();
        let confirmed = install.action_digest().expect("a digest");
        let edits: Edits<PluginInstallPlan> = vec![
            (
                "the environment",
                Box::new(|plan| {
                    plan.environment_id =
                        kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([9; 16]))
                }),
            ),
            (
                "the repository",
                Box::new(|plan| "wide".clone_into(&mut plan.catalogue_id)),
            ),
            (
                "the repository's ceiling",
                Box::new(|plan| {
                    plan.ceiling.insert("terminal.stream".to_owned());
                }),
            ),
            (
                "the package",
                Box::new(|plan| {
                    plan.plugin_id =
                        kr_protocol::ids::PluginId::new("kalareach/other").expect("an identifier")
                }),
            ),
            (
                "the release",
                Box::new(|plan| "0.4.0".clone_into(&mut plan.version)),
            ),
            (
                "the package hash",
                Box::new(|plan| plan.package_digest = "00000000".repeat(8)),
            ),
            (
                "the grant",
                Box::new(|plan| {
                    plan.grant.insert("upstream.action".to_owned());
                }),
            ),
            (
                "the publisher's statement",
                Box::new(|plan| plan.grant_statement = Some("Does something else.".to_owned())),
            ),
            ("no statement", Box::new(|plan| plan.grant_statement = None)),
        ];
        for (name, edit) in &edits {
            let mut shown = install.clone();
            edit(&mut shown);
            assert_ne!(shown, install, "{name}: the edit changes the plan");
            let pending = pending_for(
                &host,
                SensitiveAction::GrantExecutableCapability,
                confirmed,
                shown.display(),
            );
            assert_eq!(
                check(&pending, &host),
                Err(CannotCheck::DigestMismatch),
                "{name}"
            );
        }
    }

    /// KR-REQ-10.05: a display is checked against the kind of action it would authorise, the host
    /// it is for, and the destination and rights the challenge carries, which an enrolment and an
    /// installation have none of.
    #[test]
    fn an_enrolment_or_an_installation_is_refused_for_another_action_host_destination_or_rights() {
        let host = paired_host();
        let trust = trust_plan();
        let digest = trust.action_digest().expect("a digest");
        let asked = |action, edit: &dyn Fn(&mut PendingConfirmation)| {
            let mut pending = pending_for(&host, action, digest, trust.display());
            edit(&mut pending);
            check(&pending, &host)
        };
        assert!(matches!(
            asked(SensitiveAction::TrustRepositoryRoot, &|_| {}),
            Ok(Subject::CatalogueAdd(_))
        ));
        assert_eq!(
            asked(SensitiveAction::GrantExecutableCapability, &|_| {}),
            Err(CannotCheck::ActionMismatch),
            "an enrolment is not an installation"
        );
        assert_eq!(
            asked(SensitiveAction::TrustRepositoryRoot, &|pending| {
                pending.request.host_device_id = DeviceId::new(Uuid::from_bytes([42; 16]));
            }),
            Err(CannotCheck::AnotherHost)
        );
        assert_eq!(
            asked(SensitiveAction::TrustRepositoryRoot, &|pending| {
                pending.request.destination_keys =
                    Nullable::some(DeviceKeys::generate().expect("keys").public_keys());
            }),
            Err(CannotCheck::Destination)
        );
        assert_eq!(
            asked(SensitiveAction::TrustRepositoryRoot, &|pending| {
                pending.request.destination_rights =
                    [ActionRight::SessionView].into_iter().collect();
            }),
            Err(CannotCheck::Rights)
        );

        // A host that lists a set out of its canonical order has not followed the definition.
        let install = install_plan();
        let mut display = install.display();
        if let ConfirmationDisplay::PluginInstall { grant, .. } = &mut display {
            grant.reverse();
        }
        let pending = pending_for(
            &host,
            SensitiveAction::GrantExecutableCapability,
            install.action_digest().expect("a digest"),
            display,
        );
        assert_eq!(check(&pending, &host), Err(CannotCheck::Unreadable));
    }

    /// The transfer of control a host describes: a session handed from one device to another.
    fn transfer_plan() -> TransferControlPlan {
        TransferControlPlan {
            environment_id: environment(),
            session_id: kr_protocol::ids::SessionId::new(Uuid::from_bytes([10; 16])),
            source_grant_id: GrantId::new(Uuid::from_bytes([11; 16])),
            parent_grant_id: Nullable::null(),
            issuer_device_id: DeviceId::new(Uuid::from_bytes([1; 16])),
            from_device_id: DeviceId::new(Uuid::from_bytes([12; 16])),
            from_device_name: DeviceName::new("laptop").expect("a name"),
            to_device_id: DeviceId::new(Uuid::from_bytes([13; 16])),
            to_device_name: DeviceName::new("phone").expect("a name"),
            to_keys: DeviceKeys::generate().expect("keys").public_keys(),
            to_key_revision: DeviceKeyRevision::new(1),
            new_grant_id: GrantId::new(Uuid::from_bytes([14; 16])),
            environment_selector: EnvironmentSelector::Any,
            actions: [ActionRight::SessionView, ActionRight::SessionShare]
                .into_iter()
                .collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::At {
                expires_at_ms: TimestampMs::new(NOW + 3_600_000),
            },
            organisation: Nullable::null(),
        }
    }

    /// The challenge a host issues for a transfer: the receiving device's keys and the rights it is
    /// given are the challenge's own members.
    fn transfer_challenge(host: &PairedHost, plan: &TransferControlPlan) -> PendingConfirmation {
        let mut request = challenge_for(
            host,
            SensitiveAction::ChangeHostAuthority,
            plan.action_digest().expect("a digest"),
        );
        request.destination_keys = Nullable::some(plan.to_keys);
        request.destination_rights = plan.actions.clone();
        PendingConfirmation {
            request,
            display: plan.display(),
            answered: false,
        }
    }

    /// KR-REQ-18.03, KR-REQ-10.05: an owner device shows the transfer a host describes, builds its
    /// digest again from what it is shown, and takes the challenge only when that is the digest
    /// the host issued, the keys of the device that receives the control and the rights it is
    /// given. What the person is shown is what the confirmation covers, whichever member differs.
    #[test]
    fn a_transfer_the_host_describes_is_checked_against_its_digest_its_device_and_its_rights() {
        let host = paired_host();
        let plan = transfer_plan();
        assert_eq!(
            check(&transfer_challenge(&host, &plan), &host),
            Ok(Subject::TransferControl(Box::new(plan.clone()))),
            "the control: a transfer shown as it was confirmed"
        );
        let line = reason(
            &Subject::TransferControl(Box::new(plan.clone())),
            "studio",
            NOW,
        )
        .expect("a line");
        for named in ["studio", "laptop", "phone", "0a0a0a0a", "for 60 minutes"] {
            assert!(line.contains(named), "{named}: {line}");
        }

        let confirmed = plan.action_digest().expect("a digest");
        let edits: Edits<TransferControlPlan> = vec![
            (
                "the session",
                Box::new(|plan| {
                    plan.session_id = kr_protocol::ids::SessionId::new(Uuid::from_bytes([9; 16]))
                }),
            ),
            (
                "the grant given up",
                Box::new(|plan| plan.source_grant_id = GrantId::new(Uuid::from_bytes([9; 16]))),
            ),
            (
                "the device it is taken from",
                Box::new(|plan| plan.from_device_id = DeviceId::new(Uuid::from_bytes([9; 16]))),
            ),
            (
                "the device it goes to",
                Box::new(|plan| plan.to_device_id = DeviceId::new(Uuid::from_bytes([9; 16]))),
            ),
            (
                "the name it is shown under",
                Box::new(|plan| plan.to_device_name = DeviceName::new("tablet").expect("a name")),
            ),
            (
                "the revision of its keys",
                Box::new(|plan| plan.to_key_revision = DeviceKeyRevision::new(2)),
            ),
            (
                "the grant written",
                Box::new(|plan| plan.new_grant_id = GrantId::new(Uuid::from_bytes([9; 16]))),
            ),
            (
                "the issuer",
                Box::new(|plan| plan.issuer_device_id = DeviceId::new(Uuid::from_bytes([9; 16]))),
            ),
            (
                "the rights",
                Box::new(|plan| {
                    plan.actions.insert(ActionRight::TerminalInput);
                }),
            ),
            (
                "how long it lasts",
                Box::new(|plan| plan.expiry = GrantExpiry::Never),
            ),
            (
                "how far back it sees",
                Box::new(|plan| plan.history.include_live_screen = true),
            ),
        ];
        for (name, edit) in &edits {
            let mut shown = plan.clone();
            edit(&mut shown);
            assert_ne!(shown, plan, "{name}: the edit changes the plan");
            let mut pending = transfer_challenge(&host, &plan);
            pending.display = shown.display();
            assert_eq!(
                check(&pending, &host),
                Err(CannotCheck::DigestMismatch),
                "{name}: {confirmed:?}"
            );
        }

        // A challenge for the right plan that sends the authority to other keys, or grants other
        // rights, is not the transfer the person is shown.
        let mut elsewhere = transfer_challenge(&host, &plan);
        elsewhere.request.destination_keys =
            Nullable::some(DeviceKeys::generate().expect("keys").public_keys());
        assert_eq!(check(&elsewhere, &host), Err(CannotCheck::Destination));
        let mut wider = transfer_challenge(&host, &plan);
        wider
            .request
            .destination_rights
            .insert(ActionRight::TerminalInput);
        assert_eq!(check(&wider, &host), Err(CannotCheck::Rights));
    }

    /// KR-REQ-11.42: the dialog's line names what an enrolment and an installation authorise: the
    /// repository and where it is served from, the first characters of the root or package hash
    /// the page shows in full, the capabilities, and for a native bridge that it runs outside the
    /// plugin sandbox. It is one line whatever the names, and a hash that is not a hash has no
    /// line.
    #[test]
    fn a_reason_for_an_enrolment_and_an_installation_names_what_each_authorises() {
        let trust = Subject::CatalogueAdd(trust_plan());
        assert_eq!(
            reason(&trust, "studio", NOW).expect("a line"),
            "trust the plugin repository community on studio, served from repo.example: its \
             root starts 1a2b 3c4d, and its packages may hold 1 capability beyond the default"
        );
        let nothing_more = Subject::CatalogueAdd(CatalogueTrustPlan {
            ceiling: CanonicalSet::new(),
            metadata_url: "file:///srv/community/metadata/".to_owned(),
            ..trust_plan()
        });
        assert_eq!(
            reason(&nothing_more, "studio", NOW).expect("a line"),
            "trust the plugin repository community on studio, served from a folder on that \
             host: its root starts 1a2b 3c4d, and its packages may hold nothing beyond the \
             default"
        );

        let install = Subject::PluginInstall(install_plan());
        assert_eq!(
            reason(&install, "studio", NOW).expect("a line"),
            "install kalareach/claude-code 0.3.0 from community on studio, granting 2 \
             capabilities, among them a native bridge that runs outside the plugin sandbox; \
             package starts e5f6 0718"
        );
        let plain = Subject::PluginInstall(PluginInstallPlan {
            grant: CanonicalSet::new(),
            grant_statement: None,
            ..install_plan()
        });
        assert_eq!(
            reason(&plain, "studio", NOW).expect("a line"),
            "install kalareach/claude-code 0.3.0 from community on studio, granting nothing \
             beyond what the repository allows; package starts e5f6 0718"
        );
        // A command integration is named for what it is, and a bridge is not claimed for it; a
        // grant that holds both names both.
        let integrating = |grant: &[&str]| {
            Subject::PluginInstall(PluginInstallPlan {
                grant: grant.iter().map(|name| (*name).to_owned()).collect(),
                ..install_plan()
            })
        };
        let line =
            reason(&integrating(&["command_integration.launch"]), "studio", NOW).expect("a line");
        assert!(
            line.contains(
                "granting 1 capability, a command integration that changes how a command starts"
            ) && !line.contains("native bridge"),
            "{line}"
        );
        let line = reason(
            &integrating(&["command_integration.launch", "native_bridge.install"]),
            "studio",
            NOW,
        )
        .expect("a line");
        assert!(
            line.contains(
                "granting 2 capabilities, among them a native bridge outside the sandbox and a \
                 command integration"
            ),
            "{line}"
        );

        let long = Subject::PluginInstall(PluginInstallPlan {
            catalogue_id: "community".repeat(30),
            ..install_plan()
        });
        let line = reason(&long, &"h".repeat(120), NOW).expect("a line");
        assert!(line.chars().count() <= MAX_REASON_CHARS, "{line}");
        assert!(
            line.contains("runs outside the plugin sandbox"),
            "authority is never shortened away: {line}"
        );
        // A grant that holds a command integration as well still has its line, with both named.
        let both = Subject::PluginInstall(PluginInstallPlan {
            catalogue_id: "community".repeat(30),
            grant: [
                "command_integration.launch".to_owned(),
                "native_bridge.install".to_owned(),
            ]
            .into_iter()
            .collect(),
            ..install_plan()
        });
        let line = reason(&both, &"h".repeat(120), NOW).expect("a line");
        assert!(line.chars().count() <= MAX_REASON_CHARS, "{line}");
        assert!(
            line.contains("a native bridge outside the sandbox and a command integration"),
            "authority is never shortened away: {line}"
        );

        // Words that cannot be shown as written are not cleaned into words the host did not
        // write: there is no line.
        for hidden in [
            "com\u{2028}munity",
            "com\u{202E}munity",
            "com\nmunity",
            "com\u{00AD}munity",
        ] {
            let hostile = Subject::PluginInstall(PluginInstallPlan {
                catalogue_id: hidden.to_owned(),
                ..install_plan()
            });
            assert_eq!(
                reason(&hostile, "studio", NOW),
                Err(CannotCheck::CannotShow),
                "{hidden:?}"
            );
        }

        for broken in ["", "not a hash", &"G".repeat(64), &"a".repeat(63)] {
            let subject = Subject::CatalogueAdd(CatalogueTrustPlan {
                root_digest: (*broken).to_owned(),
                ..trust_plan()
            });
            assert_eq!(
                reason(&subject, "studio", NOW),
                Err(CannotCheck::CannotShow),
                "{broken:?}"
            );
        }
    }

    /// KR-REQ-11.42: a character that hides or reorders text is never shown: U+00AD and U+061C are
    /// not control characters or white space and are in the policy every package's own text is held
    /// to. A host's name, an address with one in its path or a publisher's statement that carries
    /// one is a line no dialog is given, so the confirmation is not offered to the ceremony.
    #[test]
    fn text_that_hides_or_reorders_characters_is_never_shown() {
        for hidden in [
            '\u{00AD}', '\u{061C}', '\u{200B}', '\u{202E}', '\u{FFF9}', '\u{FEFF}',
        ] {
            assert!(
                !is_plain_text(&format!("a{hidden}b")),
                "U+{:04X}",
                hidden as u32
            );
        }
        assert!(is_plain_text(
            "an ordinary line, with spaces and https://repo.example/a-b_c/"
        ));
        assert!(!is_plain_text("two\nlines"));
        assert!(!is_plain_text("tab\there"));

        let mut subjects = Vec::new();
        for text in [
            "https://repo.example/me\u{00AD}tadata/",
            "https://repo.example/me\u{061C}tadata/",
        ] {
            subjects.push(Subject::CatalogueAdd(CatalogueTrustPlan {
                metadata_url: text.to_owned(),
                ..trust_plan()
            }));
            subjects.push(Subject::CatalogueAdd(CatalogueTrustPlan {
                targets_url: text.to_owned(),
                ..trust_plan()
            }));
        }
        subjects.push(Subject::CatalogueAdd(CatalogueTrustPlan {
            targets_url: format!("https://repo.example/{}", "a".repeat(5000)),
            ..trust_plan()
        }));
        subjects.push(Subject::PluginInstall(PluginInstallPlan {
            grant_statement: Some("it\u{00AD}s fine".to_owned()),
            ..install_plan()
        }));
        subjects.push(Subject::PluginInstall(PluginInstallPlan {
            grant_statement: Some("x".repeat(STATEMENT_CHARS + 1)),
            ..install_plan()
        }));
        subjects.push(Subject::PluginInstall(PluginInstallPlan {
            version: "0.3\u{061C}.0".to_owned(),
            ..install_plan()
        }));
        for subject in &subjects {
            assert_eq!(
                reason(subject, "studio", NOW),
                Err(CannotCheck::CannotShow),
                "{subject:?}"
            );
        }
        // The control: the same plans with the text as written.
        assert!(reason(&Subject::CatalogueAdd(trust_plan()), "studio", NOW).is_ok());
        assert!(reason(&Subject::PluginInstall(install_plan()), "studio", NOW).is_ok());
        // The longest statement a bridge's words and an integration's reading can make together
        // is shown whole.
        let longest = Subject::PluginInstall(PluginInstallPlan {
            grant_statement: Some("x".repeat(STATEMENT_CHARS)),
            ..install_plan()
        });
        assert!(is_showable(&longest));
    }

    /// A review of one listed challenge on a listing of its own, and what the person was asked and
    /// what was sent.
    async fn reviewed(
        host: &PairedHost,
        pending: PendingConfirmation,
    ) -> (ReviewOutcome, usize, usize) {
        reviewed_while(host, pending, || true).await
    }

    async fn reviewed_while(
        host: &PairedHost,
        pending: PendingConfirmation,
        current: impl Fn() -> bool + Send + Sync,
    ) -> (ReviewOutcome, usize, usize) {
        let listing = Arc::new(Listing {
            pending: Mutex::new(vec![pending]),
            completions: AtomicUsize::new(0),
            takes: std::sync::atomic::AtomicBool::new(true),
            reply: Mutex::new(Reply::Took),
        });
        let confirmations = OwnerConfirmations::new(
            host.clone(),
            DeviceKeys::generate().expect("keys").authorisation,
            listing.clone(),
            Arc::new(Fixed(NOW)),
        );
        let listed = confirmations.pending().await.expect("the listing");
        assert!(listed[0].subject.is_ok(), "the challenge itself checks");
        let asked = Asked(Mutex::new(Vec::new()));
        let outcome = confirmations
            .review_while(&listed[0], &asked, current)
            .await;
        let asked = asked.0.lock().expect("the record").len();
        (outcome, asked, listing.completions.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn setup_requires_the_exact_display_and_a_fresh_local_ceremony() {
        use kr_protocol::agent_programs::SetupPrior;
        use kr_protocol::catalogue::PluginSetupParams;
        use kr_protocol::confirmation::PluginSetupPlan;
        use kr_protocol::ids::{ActionId, ActorId, PluginId};
        use kr_protocol::scalars::U64;
        let host = paired_host();
        let params = PluginSetupParams {
            action_id: ActionId::new(Uuid::from_bytes([19; 16])),
            device_id: host.device_id,
            grant_id: host.grant_id,
            environment_id: environment(),
            catalogue_id: "official".to_owned(),
            plugin_id: PluginId::new("kalareach/example").expect("plugin"),
            version: "1.0.0".to_owned(),
            package_digest: "1".repeat(64),
            prior: SetupPrior::UntouchedSeed,
            grant: vec!["terminal.input".to_owned()],
        };
        let plan = PluginSetupPlan {
            notices: kr_protocol::confirmation::install_notices(&params.grant)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            params,
            pairing_digest: Digest256::from_bytes([1; 32]),
            selection_digest: Digest256::from_bytes([9; 32]),
            host_device_id: host.host_device_id,
            actor_id: kr_transport::listener::device_principal(&host.device_id),
            enrolment: "2".repeat(32),
            root_digest: "3".repeat(64),
            generation: U64::new(4),
            index_digest: "5".repeat(64),
            admission_revision: U64::new(6),
            publisher_id: "example".to_owned(),
            ceiling: vec![],
            requested: vec!["terminal.input".to_owned()],
            grant_statement: Nullable::null(),
            enabled: true,
        };
        let pending = |shown| {
            pending_for(
                &host,
                SensitiveAction::GrantExecutableCapability,
                plan.action_digest().expect("digest"),
                ConfirmationDisplay::PluginSetup(Box::new(shown)),
            )
        };
        let edits: Edits<PluginSetupPlan> = vec![
            (
                "action",
                Box::new(|p| p.params.action_id = ActionId::new(Uuid::NIL)),
            ),
            (
                "device",
                Box::new(|p| p.params.device_id = DeviceId::new(Uuid::NIL)),
            ),
            (
                "grant id",
                Box::new(|p| p.params.grant_id = GrantId::new(Uuid::NIL)),
            ),
            (
                "environment",
                Box::new(|p| p.params.environment_id = EnvironmentId::new(Uuid::NIL)),
            ),
            ("catalogue", Box::new(|p| p.params.catalogue_id.push('x'))),
            (
                "plugin",
                Box::new(|p| p.params.plugin_id = PluginId::new("another").expect("id")),
            ),
            ("version", Box::new(|p| p.params.version.push('1'))),
            ("package", Box::new(|p| p.params.package_digest.push('1'))),
            (
                "history",
                Box::new(|p| p.params.prior = SetupPrior::NeverInstalled),
            ),
            ("grant", Box::new(|p| p.params.grant.clear())),
            (
                "host",
                Box::new(|p| p.host_device_id = DeviceId::new(Uuid::NIL)),
            ),
            (
                "actor",
                Box::new(|p| p.actor_id = ActorId::new("another").expect("actor")),
            ),
            (
                "pairing",
                Box::new(|p| p.pairing_digest = Digest256::from_bytes([0; 32])),
            ),
            (
                "selection",
                Box::new(|p| p.selection_digest = Digest256::from_bytes([0; 32])),
            ),
            ("enrolment", Box::new(|p| p.enrolment.push('x'))),
            ("root", Box::new(|p| p.root_digest.push('x'))),
            ("generation", Box::new(|p| p.generation = U64::new(12))),
            ("index", Box::new(|p| p.index_digest.push('x'))),
            (
                "revision",
                Box::new(|p| p.admission_revision = U64::new(12)),
            ),
            ("publisher", Box::new(|p| p.publisher_id.push('x'))),
            ("ceiling", Box::new(|p| p.ceiling.push("x".to_owned()))),
            ("requests", Box::new(|p| p.requested.push("x".to_owned()))),
            (
                "statement",
                Box::new(|p| p.grant_statement = Nullable::some("changed".to_owned())),
            ),
            ("notice", Box::new(|p| p.notices.push("x".to_owned()))),
            ("enabled", Box::new(|p| p.enabled = false)),
        ];
        for (name, edit) in edits {
            let mut altered = plan.clone();
            edit(&mut altered);
            assert_ne!(
                plan.action_digest().expect("digest"),
                altered.action_digest().expect("changed digest"),
                "{name}"
            );
            let mut edited = pending(altered.clone());
            assert!(check(&edited, &host).is_err(), "{name}");
            if matches!(
                name,
                "device" | "grant id" | "grant" | "host" | "actor" | "notice" | "enabled"
            ) {
                edited.request.action_digest = altered.action_digest().expect("matching digest");
                assert_eq!(
                    check(&edited, &host),
                    Err(CannotCheck::Unreadable),
                    "{name}"
                );
            }
        }
        // These displays have a matching digest, notices and capability
        // decisions. Only the order or the empty seed grant rules them out.
        let checked = |shown: &PluginSetupPlan| {
            assert!(setup_decisions(shown).is_some());
            let mut request = pending(shown.clone());
            request.request.action_digest = shown.action_digest().expect("matching digest");
            check(&request, &host)
        };
        let mut ordered = plan.clone();
        ordered.requested.insert(0, "metadata.match".to_owned());
        assert!(checked(&ordered).is_ok());
        ordered.requested.reverse();
        assert_eq!(
            checked(&ordered),
            Err(CannotCheck::Unreadable),
            "request order"
        );

        let mut empty = plan.clone();
        empty.requested = vec!["metadata.match".to_owned()];
        empty.params.grant.clear();
        empty.notices.clear();
        empty.params.prior = SetupPrior::NeverInstalled;
        assert!(checked(&empty).is_ok());
        empty.params.prior = SetupPrior::UntouchedSeed;
        assert_eq!(
            checked(&empty),
            Err(CannotCheck::Unreadable),
            "empty seed grant"
        );

        let invalid: Edits<PluginSetupPlan> = vec![
            (
                "unordered requests",
                Box::new(|p| p.requested.push("approval.respond".to_owned())),
            ),
            (
                "unordered ceiling",
                Box::new(|p| p.ceiling = vec!["z".to_owned(), "a".to_owned()]),
            ),
            ("unrequested", Box::new(|p| p.requested.clear())),
            (
                "duplicate",
                Box::new(|p| p.params.grant.push("terminal.input".to_owned())),
            ),
            (
                "bridge",
                Box::new(|p| {
                    p.params.grant = vec!["native_bridge.install".to_owned()];
                    p.requested = p.params.grant.clone();
                    p.notices = kr_protocol::confirmation::install_notices(&p.params.grant)
                        .into_iter()
                        .map(str::to_owned)
                        .collect();
                }),
            ),
        ];
        for (name, edit) in invalid {
            let mut altered = plan.clone();
            edit(&mut altered);
            let mut shown = pending(altered.clone());
            shown.request.action_digest = altered.action_digest().expect("matching digest");
            assert_eq!(check(&shown, &host), Err(CannotCheck::Unreadable), "{name}");
        }
        let good = pending(plan.clone());
        let channel = Arc::new(Listing {
            pending: Mutex::new(vec![good.clone()]),
            completions: AtomicUsize::new(0),
            takes: std::sync::atomic::AtomicBool::new(true),
            reply: Mutex::new(Reply::OutcomeUnknown),
        });
        let confirmations = OwnerConfirmations::new(
            host.clone(),
            DeviceKeys::generate().expect("keys").authorisation,
            channel.clone(),
            Arc::new(Fixed(NOW)),
        );
        let shown = confirmations.pending().await.expect("pending").remove(0);
        assert_eq!(
            confirmations
                .review(&shown, &Asked(Mutex::new(Vec::new())))
                .await,
            ReviewOutcome::Unknown
        );
        assert!(channel.pending.lock().expect("pending")[0].answered);
        assert_eq!(channel.completions.load(Ordering::SeqCst), 1);
        assert_eq!(
            reviewed_while(&host, good.clone(), || false).await,
            (ReviewOutcome::CannotCheck, 0, 0)
        );
        let count = AtomicUsize::new(0);
        assert_eq!(
            reviewed_while(&host, good.clone(), || count.fetch_add(1, Ordering::SeqCst)
                == 0)
            .await,
            (ReviewOutcome::CannotCheck, 1, 0)
        );
        let mut answered = good.clone();
        answered.answered = true;
        assert_eq!(
            reviewed(&host, answered).await,
            (ReviewOutcome::CannotCheck, 0, 0)
        );
        let mut expired = good.clone();
        expired.request.expires_at_ms = TimestampMs::new(NOW);
        assert_eq!(
            reviewed(&host, expired).await,
            (ReviewOutcome::Expired, 0, 0)
        );
        assert_eq!(
            reviewed(&host, good).await,
            (ReviewOutcome::Confirmed, 1, 1)
        );
    }

    /// KR-REQ-11.42: a request whose text cannot be shown as written never reaches the ceremony,
    /// whoever asks for the review: the review runs the same check before it asks the person, so
    /// a signature is never given for facts a page withheld. Nothing is signed or sent. The
    /// control is the same challenge with its text as written, which the person is asked about.
    #[tokio::test]
    async fn a_request_whose_text_cannot_be_shown_is_not_offered_to_the_ceremony() {
        let host = paired_host();
        for unshowable in [
            CatalogueTrustPlan {
                targets_url: format!("https://repo.example/{}", "a".repeat(5000)),
                ..trust_plan()
            },
            CatalogueTrustPlan {
                metadata_url: "https://repo.example/me\u{00AD}tadata/".to_owned(),
                ..trust_plan()
            },
        ] {
            let pending = pending_for(
                &host,
                SensitiveAction::TrustRepositoryRoot,
                unshowable.action_digest().expect("a digest"),
                unshowable.display(),
            );
            assert_eq!(
                reviewed(&host, pending).await,
                (ReviewOutcome::CannotCheck, 0, 0),
                "{unshowable:?}"
            );
        }
        let trust = trust_plan();
        let pending = pending_for(
            &host,
            SensitiveAction::TrustRepositoryRoot,
            trust.action_digest().expect("a digest"),
            trust.display(),
        );
        assert_eq!(
            reviewed(&host, pending).await,
            (ReviewOutcome::Confirmed, 1, 1)
        );
    }

    /// An owner channel over a listing a test writes, which counts what is sent.
    struct Listing {
        pending: Mutex<Vec<PendingConfirmation>>,
        completions: AtomicUsize,
        /// Lists a challenge as answered once an answer to it arrives.
        takes: std::sync::atomic::AtomicBool,
        /// What the host replies to an answer.
        reply: Mutex<Reply>,
    }

    /// What a host replies to an answer.
    #[derive(Clone, Copy)]
    enum Reply {
        /// That it took it.
        Took,
        Receipt,
        WrongChannel,
        WrongChallenge,
        TooLate,
        /// Nothing, ever.
        Nothing,
        /// That it does not know what came of it.
        OutcomeUnknown,
        /// That it cannot take it now.
        ForNow,
        /// That it refuses it, for good.
        Refuses,
    }

    impl OwnerChannel for Listing {
        fn host_states_placement_reading(&self) -> bool {
            false
        }

        fn pending(&self) -> BoxFuture<'_, Result<OwnerConfirmationPendingResult, ClientError>> {
            let pending = self.pending.lock().expect("the listing").clone();
            Box::pin(async move { Ok(OwnerConfirmationPendingResult { pending }) })
        }

        fn complete<'a>(
            &'a self,
            params: &'a OwnerConfirmationCompleteParams,
            wanted: &'a (dyn Fn() -> bool + Send + Sync),
        ) -> BoxFuture<'a, Result<Option<OwnerConfirmationCompleteResult>, ClientError>> {
            if !wanted() {
                return Box::pin(async { Err(ClientError::Withheld) });
            }
            self.completions.fetch_add(1, Ordering::SeqCst);
            if self.takes.load(Ordering::SeqCst) {
                for pending in self.pending.lock().expect("the listing").iter_mut() {
                    pending.answered = true;
                }
            }
            let reply = *self.reply.lock().expect("the reply");
            Box::pin(async move {
                match reply {
                    Reply::Took => Ok(Some(OwnerConfirmationCompleteResult {
                        confirmation_id: params.proof.request.confirmation_id,
                        channel: params.proof.channel,
                        answered_at_ms: TimestampMs::new(NOW),
                    })),
                    Reply::Receipt => Ok(None),
                    Reply::WrongChannel | Reply::WrongChallenge | Reply::TooLate => {
                        Ok(Some(OwnerConfirmationCompleteResult {
                            confirmation_id: if matches!(reply, Reply::WrongChallenge) {
                                ConfirmationId::new(Uuid::NIL)
                            } else {
                                params.proof.request.confirmation_id
                            },
                            channel: if matches!(reply, Reply::WrongChannel) {
                                ConfirmationChannel::PairedOwnerDevice
                            } else {
                                params.proof.channel
                            },
                            answered_at_ms: if matches!(reply, Reply::TooLate) {
                                params.proof.request.expires_at_ms
                            } else {
                                TimestampMs::new(NOW)
                            },
                        }))
                    }
                    Reply::Nothing => std::future::pending().await,
                    Reply::OutcomeUnknown => Err(ClientError::Host(ProtocolError::new(
                        ErrorCode::OutcomeUnknown,
                        "the host could not tell whether the answer took effect",
                    ))),
                    Reply::ForNow => Err(ClientError::Host(ProtocolError::new(
                        ErrorCode::ResourceUnavailable,
                        "the host cannot take the answer now",
                    ))),
                    Reply::Refuses => Err(ClientError::Host(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "the host refuses the answer",
                    ))),
                }
            })
        }
    }

    struct Asked(Mutex<Vec<String>>);

    impl Ceremony for Asked {
        fn kind(&self) -> CeremonyKind {
            CeremonyKind::TouchId
        }

        fn verify<'a>(
            &'a self,
            reason: &'a str,
            _within: Duration,
        ) -> BoxFuture<'a, CeremonyOutcome> {
            self.0.lock().expect("the record").push(reason.to_owned());
            Box::pin(async { CeremonyOutcome::Confirmed })
        }
    }

    struct Fixed(u64);

    impl PairingClock for Fixed {
        fn monotonic_ms(&self) -> u64 {
            0
        }

        fn boot_identity(&self) -> kr_pairing::platform::BootIdentity {
            kr_pairing::platform::BootIdentity([0; 32])
        }

        fn wall_clock_ms(&self) -> u64 {
            self.0
        }
    }

    /// A device confirmation for `shown` with `proposed`, as a host this device owns lists it, and
    /// the service that reviews it.
    fn listed_device(
        shown: PairCandidateView,
        proposed: ProposedGrant,
    ) -> (OwnerConfirmations, Arc<Listing>) {
        let host_keys = DeviceKeys::generate().expect("keys").public_keys();
        let host = PairedHost {
            host_device_id: DeviceId::new(Uuid::from_bytes([1; 16])),
            host_key_revision: DeviceKeyRevision::new(1),
            host_endpoint_id: host_keys.transport,
            host_keys,
            network_config: NetworkConfig::empty(),
            device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
            grant_id: GrantId::new(Uuid::from_bytes([3; 16])),
            proposed_grant: grant(&[ActionRight::HostManage], GrantExpiry::Never),
            name: Some("studio".to_owned()),
            paired_at_ms: NOW,
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        };
        let request = OwnerConfirmationRequest {
            confirmation_id: ConfirmationId::new(Uuid::from_bytes([4; 16])),
            action: SensitiveAction::ConfirmDevice,
            action_digest: Digest256::from_bytes([5; 32]),
            destination_keys: Nullable::some(shown.keys),
            destination_rights: proposed.actions.clone(),
            host_device_id: host.host_device_id,
            host_endpoint_id: host.host_endpoint_id,
            nonce: Nonce256::from_bytes([6; 32]),
            expires_at_ms: TimestampMs::new(NOW + 60_000),
        };
        let listing = Arc::new(Listing {
            pending: Mutex::new(vec![PendingConfirmation {
                request,
                display: ConfirmationDisplay::ConfirmDevice {
                    invitation_id: InvitationId::new(Uuid::from_bytes([7; 16])),
                    candidate: shown,
                    proposed_grant: proposed,
                },
                answered: false,
            }]),
            completions: AtomicUsize::new(0),
            takes: std::sync::atomic::AtomicBool::new(true),
            reply: Mutex::new(Reply::Took),
        });
        let confirmations = OwnerConfirmations::new(
            host,
            DeviceKeys::generate().expect("keys").authorisation,
            listing.clone(),
            Arc::new(Fixed(NOW)),
        );
        (confirmations, listing)
    }

    /// KR-REQ-10.06: a challenge whose authority no line of the prompt can show is never offered
    /// to the ceremony, and nothing is signed or sent.
    #[tokio::test]
    async fn authority_no_line_can_show_is_not_offered_to_the_ceremony() {
        let everything_but_the_host: Vec<ActionRight> = ActionRight::ALL
            .iter()
            .copied()
            .filter(|right| *right != ActionRight::HostManage)
            .collect();
        let (confirmations, listing) = listed_device(
            candidate("Pixel 8"),
            grant(&everything_but_the_host, an_hour()),
        );
        let listed = confirmations.pending().await.expect("the listing");
        assert!(listed[0].subject.is_ok(), "the challenge itself checks");
        let asked = Asked(Mutex::new(Vec::new()));
        assert_eq!(
            confirmations.review(&listed[0], &asked).await,
            ReviewOutcome::CannotCheck
        );
        assert!(asked.0.lock().expect("the record").is_empty());
        assert_eq!(listing.completions.load(Ordering::SeqCst), 0);
    }

    /// KR-REQ-10.06, KR-REQ-18.15: a device confirmation whose rights are exactly an owner's has a
    /// line to show where its list would not fit, and it is offered to the ceremony: the person is
    /// asked about the role, and what the confirmation covers is every right the role holds.
    #[tokio::test]
    async fn rights_that_are_exactly_a_roles_are_offered_to_the_ceremony_by_the_role() {
        let owner = rights_of(SessionRole::Owner);
        let (confirmations, listing) =
            listed_device(candidate("Pixel 8"), grant(&owner, an_hour()));
        let listed = confirmations.pending().await.expect("the listing");
        let asked = Asked(Mutex::new(Vec::new()));
        assert_eq!(
            confirmations.review(&listed[0], &asked).await,
            ReviewOutcome::Confirmed
        );
        let lines = asked.0.lock().expect("the record").clone();
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("which may act as a session owner for 60 minutes"),
            "{lines:?}"
        );
        assert_eq!(listing.completions.load(Ordering::SeqCst), 1);
    }

    /// KR-REQ-10.06: a device confirmation whose value is not a verification value as a host
    /// computes it, eight lower-case hexadecimal characters, cannot be checked: it never reaches the
    /// ceremony's dialog, and nothing is signed or sent.
    #[tokio::test]
    async fn a_value_that_is_not_a_verification_value_is_not_offered_to_the_ceremony() {
        for value in [
            "f3c1\n46f",
            "f3c146f\u{202E}",
            "f3c1 46fd",
            "F3C146FD",
            "f3c146fd0",
            "",
        ] {
            let mut shown = candidate("Pixel 8");
            shown.verification_value = value.to_owned();
            let (confirmations, listing) =
                listed_device(shown, grant(&[ActionRight::SessionView], an_hour()));
            let listed = confirmations.pending().await.expect("the listing");
            assert_eq!(
                listed[0].subject.clone().err(),
                Some(CannotCheck::Value),
                "{value:?}"
            );
            let asked = Asked(Mutex::new(Vec::new()));
            assert_eq!(
                confirmations.review(&listed[0], &asked).await,
                ReviewOutcome::CannotCheck,
                "{value:?}"
            );
            assert!(asked.0.lock().expect("the record").is_empty(), "{value:?}");
            assert_eq!(listing.completions.load(Ordering::SeqCst), 0, "{value:?}");
        }
    }

    #[tokio::test]
    async fn an_answer_that_expires_at_dispatch_never_reaches_the_host() {
        let (mut owner, channel) = listed_device(
            candidate("Pixel 8"),
            grant(&[ActionRight::SessionView], an_hour()),
        );
        let clock = Arc::new(kr_pairing::platform::TestClock::new());
        owner.clock = clock.clone();
        let shown = owner.pending().await.expect("pending").remove(0);
        let asked = Asked(Mutex::new(Vec::new()));
        let current = || {
            if !asked.0.lock().expect("prompt").is_empty() && clock.wall_clock_ms() == NOW {
                clock.advance(shown.request.expires_at_ms.get() - NOW);
            }
            true
        };
        let outcome = owner.review_while(&shown, &asked, current).await;
        assert_eq!(asked.0.lock().expect("prompt").len(), 1);
        assert_eq!(channel.completions.load(Ordering::SeqCst), 0);
        assert_ne!(outcome, ReviewOutcome::Confirmed);
    }

    #[tokio::test]
    async fn a_completion_requires_a_timely_matching_presence_result_or_exact_recovery() {
        for reply in [
            Reply::WrongChannel,
            Reply::WrongChallenge,
            Reply::TooLate,
            Reply::Receipt,
            Reply::Took,
        ] {
            let (owner, channel) = listed_device(
                candidate("Pixel 8"),
                grant(&[ActionRight::SessionView], an_hour()),
            );
            *channel.reply.lock().expect("reply") = reply;
            let shown = owner.pending().await.expect("pending").remove(0);
            let result = owner.review(&shown, &Asked(Mutex::new(Vec::new()))).await;
            assert_eq!(
                result,
                if matches!(reply, Reply::Took) {
                    ReviewOutcome::Confirmed
                } else {
                    ReviewOutcome::Unknown
                }
            );
        }
        for change in 0..=4 {
            let (owner, channel) = listed_device(
                candidate("Pixel 8"),
                grant(&[ActionRight::SessionView], an_hour()),
            );
            *channel.reply.lock().expect("reply") = Reply::OutcomeUnknown;
            let mut shown = owner.pending().await.expect("pending").remove(0);
            {
                let mut list = channel.pending.lock().expect("pending");
                match change {
                    0 => list[0].request.nonce = Nonce256::from_bytes([22; 32]),
                    1 => list[0].display = ConfirmationDisplay::EstablishClock,
                    2 => channel.takes.store(false, Ordering::SeqCst),
                    3 => shown.host_states_placement_reading = true,
                    _ => {}
                }
            }
            let result = owner.review(&shown, &Asked(Mutex::new(Vec::new()))).await;
            assert_eq!(
                result,
                if change == 4 {
                    ReviewOutcome::Confirmed
                } else {
                    ReviewOutcome::Unknown
                }
            );
        }
    }

    /// KR-REQ-10.06: a host that takes an answer and says nothing holds the review for
    /// [`ANSWER_WITHIN`] and no longer. The answer was sent once. The host may have taken it, and
    /// what it lists afterwards does not show that it did, so the review ends as unknown, never as
    /// not confirmed, rather than holding its connection, and the page that asked, for as long as
    /// the host keeps the connection open.
    #[tokio::test(start_paused = true)]
    async fn a_host_that_never_answers_a_completion_holds_the_review_for_a_bound() {
        let (confirmations, listing) = listed_device(
            candidate("Pixel 8"),
            grant(&[ActionRight::SessionView], an_hour()),
        );
        listing.takes.store(false, Ordering::SeqCst);
        *listing.reply.lock().expect("the reply") = Reply::Nothing;
        let listed = confirmations.pending().await.expect("the listing");
        let asked = Asked(Mutex::new(Vec::new()));
        let started = tokio::time::Instant::now();
        let outcome =
            tokio::time::timeout(ANSWER_WITHIN * 3, confirmations.review(&listed[0], &asked))
                .await
                .expect("the review ends");
        assert_eq!(outcome, ReviewOutcome::Unknown);
        let took = started.elapsed();
        assert!(
            took >= ANSWER_WITHIN && took < ANSWER_WITHIN + Duration::from_secs(1),
            "{took:?}"
        );
        assert_eq!(listing.completions.load(Ordering::SeqCst), 1);
    }

    /// KR-REQ-10.06: a host that takes the proof and withholds its reply has still taken it. The
    /// review asks the host what it holds once the reply is overdue, finds the challenge answered,
    /// and says the confirmation went through.
    #[tokio::test(start_paused = true)]
    async fn a_proof_the_host_took_without_replying_is_confirmed_from_what_it_lists() {
        let (confirmations, listing) = listed_device(
            candidate("Pixel 8"),
            grant(&[ActionRight::SessionView], an_hour()),
        );
        *listing.reply.lock().expect("the reply") = Reply::Nothing;
        let listed = confirmations.pending().await.expect("the listing");
        let asked = Asked(Mutex::new(Vec::new()));
        let outcome =
            tokio::time::timeout(ANSWER_WITHIN * 3, confirmations.review(&listed[0], &asked))
                .await
                .expect("the review ends");
        assert_eq!(outcome, ReviewOutcome::Confirmed);
        assert_eq!(listing.completions.load(Ordering::SeqCst), 1);
    }

    /// KR-REQ-10.06: a host that replies that it cannot take an answer now has not refused it
    /// either: the answer may yet be taken. The review asks what the host lists, as it does for a
    /// reply that does not know, and only the host's definite refusal is "not confirmed".
    #[tokio::test]
    async fn an_answer_the_host_cannot_take_now_is_settled_from_what_it_lists() {
        for (takes, settled) in [
            (true, ReviewOutcome::Confirmed),
            (false, ReviewOutcome::Unknown),
        ] {
            let (confirmations, listing) = listed_device(
                candidate("Pixel 8"),
                grant(&[ActionRight::SessionView], an_hour()),
            );
            listing.takes.store(takes, Ordering::SeqCst);
            *listing.reply.lock().expect("the reply") = Reply::ForNow;
            let listed = confirmations.pending().await.expect("the listing");
            let asked = Asked(Mutex::new(Vec::new()));
            assert_eq!(
                confirmations.review(&listed[0], &asked).await,
                settled,
                "the host took it: {takes}"
            );
        }

        let (confirmations, listing) = listed_device(
            candidate("Pixel 8"),
            grant(&[ActionRight::SessionView], an_hour()),
        );
        *listing.reply.lock().expect("the reply") = Reply::Refuses;
        let listed = confirmations.pending().await.expect("the listing");
        let asked = Asked(Mutex::new(Vec::new()));
        assert_eq!(
            confirmations.review(&listed[0], &asked).await,
            ReviewOutcome::NotConfirmed,
            "a definite refusal is the host's word that it did not take it"
        );
    }

    /// KR-REQ-10.06: a host that replies that it does not know what came of an answer has not
    /// refused it. The review asks what the host lists: a challenge listed as answered was taken,
    /// and one listed unanswered leaves the outcome unknown, never "not confirmed".
    #[tokio::test]
    async fn an_answer_whose_outcome_the_host_does_not_know_is_settled_from_what_it_lists() {
        for (takes, settled) in [
            (true, ReviewOutcome::Confirmed),
            (false, ReviewOutcome::Unknown),
        ] {
            let (confirmations, listing) = listed_device(
                candidate("Pixel 8"),
                grant(&[ActionRight::SessionView], an_hour()),
            );
            listing.takes.store(takes, Ordering::SeqCst);
            *listing.reply.lock().expect("the reply") = Reply::OutcomeUnknown;
            let listed = confirmations.pending().await.expect("the listing");
            let asked = Asked(Mutex::new(Vec::new()));
            assert_eq!(
                confirmations.review(&listed[0], &asked).await,
                settled,
                "the host took it: {takes}"
            );
        }
    }
}
